//! Local move accounting and cash-out with byte-preserving journal and inventory updates.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::ops::Range;
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};

use super::{
    MOVE_HARD_CAP, MOVES_PER_PASS, PASS_COUNT, STALL_AFTER_CONSECUTIVE_FAILURES,
    enumerate_actual_unit_dirs_confined, read_validated_native_finish_receipt, require_obj,
    validate_slug,
};
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, read_confined_regular_file, write_atomic_bytes};
use crate::store::{FileLockGuard, encode_canonical_json};
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

const _: () = assert!(MOVE_HARD_CAP == MOVES_PER_PASS * PASS_COUNT);

const JOURNAL_PATH: &str = "journal.jsonl";
const INVENTORY_PATH: &str = "units/INVENTORY.md";
const MAX_DIAGNOSTICS: usize = 32;

#[derive(Debug, Clone)]
pub(crate) struct JournalSnapshot {
    pub raw: Vec<u8>,
    pub rows: Vec<Value>,
    // The original digest covers all bytes, including whitespace after the last row.
    pub sha256: String,
    pub raw_prefix_end_offset: usize,
    row_spans: Vec<Range<usize>>,
}

impl JournalSnapshot {
    // Blank lines belong to the preceding prefix. An append starts at the
    // next nonblank line, even for a journal containing only whitespace.
    pub(super) fn prefix(&self, count: usize) -> Option<&[u8]> {
        let end = if count == self.rows.len() {
            self.raw_prefix_end_offset
        } else {
            self.row_spans.get(count)?.start
        };
        self.raw.get(..end)
    }

    pub(super) fn matches_prefix(&self, count: usize, digest: &Value) -> bool {
        self.prefix(count).is_some_and(|bytes| {
            // Appending to a legacy unterminated line inserts a separator.
            digest == &compute_sha256_hex(bytes)
                || (count < self.rows.len()
                    && bytes
                        .strip_suffix(b"\n")
                        .filter(|before| !before.is_empty() && !before.ends_with(b"\n"))
                        .is_some_and(|before| digest == &compute_sha256_hex(before)))
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct JournalPrefixSpan {
    pub byte_end: usize,
    pub sha256: String,
    pub row_count: usize,
}

pub(crate) fn compute_journal_prefix_digest(
    raw: &[u8],
    row_count: usize,
) -> CoreResult<JournalPrefixSpan> {
    let mut count = 0;
    let mut byte_end = raw.len();
    for (_, span, _) in journal_lines(raw)? {
        if count == row_count {
            byte_end = span.start;
            break;
        }
        count += 1;
    }
    if count != row_count {
        return Err(CoreError::Validation(format!(
            "journal_integrity: requested {row_count} rows but found {count}"
        )));
    }
    Ok(JournalPrefixSpan {
        byte_end,
        sha256: compute_sha256_hex(&raw[..byte_end]),
        row_count,
    })
}

fn journal_lines(raw: &[u8]) -> CoreResult<impl Iterator<Item = (usize, Range<usize>, &str)>> {
    let text = std::str::from_utf8(raw)
        .map_err(|e| CoreError::Validation(format!("journal.jsonl invalid UTF-8: {e}")))?;
    let mut offset = 0;
    Ok(text
        .split_inclusive('\n')
        .enumerate()
        .filter_map(move |(index, line)| {
            let start = offset;
            offset += line.len();
            (!line.trim().is_empty()).then_some((index + 1, start..offset, line))
        }))
}

fn validate_move_number(row: &Value, expected: usize) -> CoreResult<()> {
    let obj = require_obj(row, "journal.jsonl row")?;
    if obj.get("move").and_then(Value::as_u64) != Some(expected as u64) {
        return Err(CoreError::Validation(format!(
            "journal_integrity: expected sequential move {expected} in journal.jsonl"
        )));
    }
    Ok(())
}

pub(crate) fn read_journal_snapshot(attack_dir: &Path) -> CoreResult<JournalSnapshot> {
    let raw = read_confined_regular_file(attack_dir, JOURNAL_PATH)?.unwrap_or_default();
    let mut rows = Vec::new();
    let mut row_spans = Vec::new();
    for (number, span, line) in journal_lines(&raw)? {
        let row = parse_strict_json(line, DEFAULT_JSON_MAX_DEPTH)
            .map_err(|e| CoreError::Validation(format!("journal.jsonl line {number}: {e}")))?;
        validate_move_number(&row, rows.len() + 1)?;
        rows.push(row);
        row_spans.push(span);
    }
    Ok(JournalSnapshot {
        sha256: compute_sha256_hex(&raw),
        raw_prefix_end_offset: raw.len(),
        row_spans,
        raw,
        rows,
    })
}

// Lock a stable inode across atomic replacements. On Unix the directory itself
// serves as the lock, so even a rejected stall leaves no lock file behind.
#[cfg(unix)]
pub(crate) fn lock_attack_directory(dir: &Path) -> CoreResult<FileLockGuard> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = fs::File::from(
        open(dir, flags, Mode::empty()).map_err(|e| CoreError::format_io(dir, e.into()))?,
    );
    file.lock().map_err(|e| CoreError::format_io(dir, e))?;
    Ok(FileLockGuard::from_locked_file(file))
}

#[cfg(not(unix))]
pub(crate) fn lock_attack_directory(dir: &Path) -> CoreResult<FileLockGuard> {
    super::ensure_confined_real_dir(dir, "attack directory")?;
    let path = dir.join(".attack.lock");
    let file = match fs::File::create_new(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            crate::fs_atomic::open_verified_regular_file(&path)?
        }
        Err(err) => return Err(CoreError::format_io(&path, err)),
    };
    file.lock().map_err(|e| CoreError::format_io(&path, e))?;
    Ok(FileLockGuard::from_locked_file(file))
}

pub(crate) fn append_journal_row_preserving_prefix(
    attack_dir: &Path,
    snapshot: &JournalSnapshot,
    new_row: &Value,
) -> CoreResult<String> {
    validate_move_number(new_row, snapshot.rows.len() + 1)?;
    for flag in ["failure_signal_fired", "closes"] {
        if !new_row[flag].is_boolean() {
            return Err(CoreError::Validation(format!("{flag} must be boolean")));
        }
    }
    let _lock = lock_attack_directory(attack_dir)?;
    let current = read_confined_regular_file(attack_dir, JOURNAL_PATH)?.unwrap_or_default();
    if current != snapshot.raw
        || compute_journal_prefix_digest(&current, snapshot.rows.len())?.sha256 != snapshot.sha256
    {
        return Err(CoreError::Validation(
            "journal_changed: refresh the snapshot before appending".into(),
        ));
    }
    let has_inventory = read_confined_regular_file(attack_dir, INVENTORY_PATH)?.is_some();
    let finished = read_confined_regular_file(attack_dir, "units/FINISHED.json")?.is_some();
    let (budget, _, _) = read_local_budget(attack_dir, &snapshot.rows, has_inventory, finished)?;
    budget.validate_append(new_row, finished)?;
    let mut bytes = current;
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(encode_canonical_json(new_row)?.as_bytes());
    bytes.push(b'\n');
    write_atomic_bytes(&attack_dir.join(JOURNAL_PATH), &bytes, false)?;
    Ok(compute_sha256_hex(&bytes))
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DerivedMoveBudget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub moves_used: usize,
    pub moves_remaining: usize,
    pub current_pass: usize,
    pub moves_in_pass: usize,
    pub next_move: Option<usize>,
    pub consecutive_failures: usize,
    pub cashout_due: bool,
    pub cashout_triggers: Vec<String>,
    pub diagnostics: Vec<Value>,
}

impl DerivedMoveBudget {
    pub(crate) fn with_slug(mut self, slug: &str) -> Self {
        self.slug = Some(slug.to_owned());
        self
    }

    pub(crate) fn to_public_json(&self, slug: &str) -> Value {
        let mut value = json!(self);
        value["slug"] = json!(slug);
        value
    }

    fn serialize_observed<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let slug = self
            .slug
            .as_deref()
            .ok_or_else(|| serde::ser::Error::custom("missing observed attack slug"))?;
        self.to_public_json(slug).serialize(serializer)
    }

    pub(super) fn validate_append(&self, new_row: &Value, finished: bool) -> CoreResult<()> {
        if self.next_move.is_none() {
            let code = if finished {
                "attack_finished"
            } else if self.moves_used >= MOVE_HARD_CAP {
                "move_hard_cap"
            } else {
                "cashout_due"
            };
            return Err(CoreError::Validation(format!(
                "{code}: no further moves are admissible"
            )));
        }
        if new_row["pass"].as_u64() != Some(self.current_pass as u64) {
            return Err(CoreError::Validation(format!(
                "move_pass_mismatch: move {} requires pass {}, got {}",
                self.moves_used + 1,
                self.current_pass,
                new_row["pass"]
            )));
        }
        Ok(())
    }
}

pub(crate) fn extract_latest_failure_reset_from_preconditions_value(val: &Value) -> usize {
    let records = val.get("strategies").unwrap_or(val);
    let stamp = |v: &Value| {
        if v.get("verdict").is_some_and(|verdict| verdict != "failed") {
            return None;
        }
        usize::try_from(v.get("failed_after_move")?.as_u64()?).ok()
    };
    match records {
        Value::Object(map) => map.values().filter_map(stamp).max(),
        Value::Array(list) => list.iter().filter_map(stamp).max(),
        _ => None,
    }
    .unwrap_or_default()
}

fn future_failure_diagnostic(stamp: u64, moves_used: usize) -> Value {
    json!({"code":"future_failed_after_move","failed_after_move":stamp,"moves_used":moves_used})
}

fn has_trigger_path(problem: &Value, feature: &str) -> bool {
    let mut value = problem;
    for key in feature.split('.') {
        let Some(child) = value.get(key) else {
            return false;
        };
        value = child;
    }
    !value.is_null()
}

fn collect_historical_diagnostics(
    rows: &[Value],
    problem: &Value,
    is_known: Option<&dyn Fn(&str) -> bool>,
    diagnostics: &mut Vec<Value>,
) {
    let mut entries = BTreeSet::new();
    let mut features = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        if diagnostics.len() >= MAX_DIAGNOSTICS {
            break;
        }
        if let Some(entry) = row["entry"].as_str()
            && is_known.is_some_and(|check| !check(entry))
            && entries.insert(entry)
        {
            diagnostics.push(
                json!({"code":"historical_entry_unknown","entry":entry,"first_move":index+1}),
            );
        }
        if let Some(items) = row["trigger_features"].as_array() {
            for feature in items.iter().filter_map(Value::as_str) {
                if diagnostics.len() >= MAX_DIAGNOSTICS {
                    return;
                }
                if !has_trigger_path(problem, feature) && features.insert(feature) {
                    diagnostics.push(json!({"code":"historical_trigger_missing","feature":feature,"first_move":index+1}));
                }
            }
        }
    }
}

pub(crate) fn derive_move_budget(
    rows: &[Value],
    problem: Option<&Value>,
    failed_after_move: usize,
    zero_openings: bool,
    has_inventory: bool,
    is_finished: bool,
) -> CoreResult<DerivedMoveBudget> {
    derive_move_budget_with_catalogue(
        rows,
        problem,
        failed_after_move,
        zero_openings,
        has_inventory,
        is_finished,
        Some(&super::catalogue::is_known_catalogue_entry),
    )
}

pub(crate) fn derive_move_budget_with_catalogue(
    rows: &[Value],
    problem: Option<&Value>,
    failed_after_move: usize,
    zero_openings: bool,
    has_inventory: bool,
    is_finished: bool,
    is_known: Option<&dyn Fn(&str) -> bool>,
) -> CoreResult<DerivedMoveBudget> {
    let (mut current_pass, mut moves_in_pass) = (1usize, 0usize);
    let mut first_mismatch = None;
    let mut consecutive_failures = 0;
    let mut closed = false;
    let moves_used = rows.len();
    let mut diagnostics = Vec::new();
    let failed_after_move = if failed_after_move > moves_used {
        diagnostics.push(future_failure_diagnostic(
            failed_after_move as u64,
            moves_used,
        ));
        0
    } else {
        failed_after_move
    };

    for (i, row) in rows.iter().enumerate() {
        validate_move_number(row, i + 1)?;
        let recorded = row["pass"].as_u64();
        // A divergence makes subsequent labels unreliable. Keep any earlier
        // forfeitures, then charge only effective slots, including on resumption.
        if first_mismatch.is_none() {
            if current_pass < PASS_COUNT && recorded == Some((current_pass + 1) as u64) {
                current_pass += 1;
                moves_in_pass = 0;
            } else if recorded != Some(current_pass as u64) {
                first_mismatch = Some((i + 1, &row["pass"]));
            }
        }
        if moves_in_pass < MOVES_PER_PASS {
            moves_in_pass += 1;
        }
        if moves_in_pass == MOVES_PER_PASS && current_pass < PASS_COUNT {
            current_pass += 1;
            moves_in_pass = 0;
        }
        if i >= failed_after_move && row["failure_signal_fired"] == true {
            consecutive_failures += 1;
        } else {
            consecutive_failures = 0;
        }
        closed |= row["closes"] == true;
    }

    if let Some((first_move, recorded_pass)) = first_mismatch {
        diagnostics.push(
            json!({"code":"legacy_pass_mismatch","first_move":first_move,
            "recorded_pass":recorded_pass,"effective_pass":current_pass}),
        );
    }
    if let Some(problem) = problem {
        collect_historical_diagnostics(rows, problem, is_known, &mut diagnostics);
    }

    let cashout_triggers: Vec<String> = [
        ("move_closed", closed),
        ("move_hard_cap", moves_used >= MOVE_HARD_CAP),
        (
            "pass_budget_exhausted",
            current_pass == PASS_COUNT && moves_in_pass == MOVES_PER_PASS,
        ),
        (
            "consecutive_failures",
            consecutive_failures >= STALL_AFTER_CONSECUTIVE_FAILURES,
        ),
        ("zero_openings", zero_openings),
    ]
    .into_iter()
    .filter(|(_, active)| *active)
    .map(|(code, _)| code.to_owned())
    .collect();
    let cashout_due = !cashout_triggers.is_empty();
    Ok(DerivedMoveBudget {
        slug: None,
        moves_used,
        moves_remaining: MOVE_HARD_CAP.saturating_sub(moves_used),
        current_pass,
        moves_in_pass,
        next_move: (!cashout_due && !has_inventory && !is_finished).then_some(moves_used + 1),
        consecutive_failures,
        cashout_due,
        cashout_triggers,
        diagnostics,
    })
}

fn read_optional_json(dir: &Path, rel: &str) -> CoreResult<Option<Value>> {
    let Some(raw) = read_confined_regular_file(dir, rel)? else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&raw)
        .map_err(|e| CoreError::Validation(format!("{rel} invalid UTF-8: {e}")))?;
    parse_strict_json(text, DEFAULT_JSON_MAX_DEPTH)
        .map(Some)
        .map_err(|e| CoreError::Validation(format!("{rel}: {e}")))
}

pub(super) fn extract_validated_failure_reset(
    doc: &Value,
    moves_used: usize,
) -> CoreResult<(usize, Vec<Value>)> {
    let mut warnings = Vec::new();
    let mut doc = doc.clone();
    let invalid =
        || CoreError::Validation("preconditions.json requires a strategy map or array".into());
    // Discard future stamps before selecting the latest reset so that a
    // bad record cannot hide an earlier valid failure. Only the local copy changes.
    let mut check = |record: &mut Value| -> CoreResult<()> {
        let fields = record.as_object_mut().ok_or_else(invalid)?;
        let Some(stamp) = fields.get("failed_after_move").and_then(Value::as_u64) else {
            return Ok(());
        };
        if stamp > moves_used as u64 {
            if warnings.len() < MAX_DIAGNOSTICS {
                warnings.push(future_failure_diagnostic(stamp, moves_used));
            }
            fields.remove("failed_after_move");
        } else if fields.get("verdict").is_some_and(|v| v == "no")
            && fields
                .get("note")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        {
            // Native fail writes a noted negative verdict and a move stamp.
            fields.insert("verdict".into(), json!("failed"));
        }
        Ok(())
    };
    let records = if doc.get("strategies").is_some() {
        &mut doc["strategies"]
    } else {
        &mut doc
    };
    match records {
        Value::Array(list) => list.iter_mut().try_for_each(&mut check)?,
        Value::Object(map) => map.values_mut().try_for_each(&mut check)?,
        _ => return Err(invalid()),
    }
    Ok((
        extract_latest_failure_reset_from_preconditions_value(&doc),
        warnings,
    ))
}

fn read_failure_reset(dir: &Path, moves_used: usize) -> CoreResult<(usize, Vec<Value>)> {
    let Some(doc) = read_optional_json(dir, "preconditions.json")? else {
        return Ok((0, Vec::new()));
    };
    extract_validated_failure_reset(&doc, moves_used)
}

pub(super) fn read_local_budget(
    dir: &Path,
    rows: &[Value],
    has_inventory: bool,
    is_finished: bool,
) -> CoreResult<(DerivedMoveBudget, bool, bool)> {
    let problem = read_optional_json(dir, "problem.json")?;
    if let Some(doc) = &problem {
        require_obj(doc, "problem.json")?;
    }
    let claim_set = problem
        .as_ref()
        .and_then(|p| p["claim"].as_str())
        .is_some_and(|s| !s.trim().is_empty());
    let (reset, mut warnings) = read_failure_reset(dir, rows.len())?;
    let openings = read_optional_json(dir, "openings.json")?;
    let zero_openings = if let Some(doc) = &openings {
        doc.get("openings")
            .and_then(Value::as_array)
            .filter(|list| list.iter().all(Value::is_object))
            .ok_or_else(|| {
                CoreError::Validation("openings.json requires an openings array of objects".into())
            })?
            .is_empty()
    } else {
        false
    };
    let mut budget = derive_move_budget(
        rows,
        problem.as_ref(),
        reset,
        zero_openings,
        has_inventory,
        is_finished,
    )?
    .with_slug(super::planning::get_attack_slug(dir)?);
    if !warnings.is_empty() {
        warnings.append(&mut budget.diagnostics);
        warnings.truncate(MAX_DIAGNOSTICS);
        budget.diagnostics = warnings;
    }
    Ok((budget, openings.is_some(), claim_set))
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct InventoryMove {
    #[serde(rename = "move")]
    pub move_number: u64,
    pub pass: Value,
    pub strategy: String,
    pub entry: String,
    pub action: String,
    pub output: String,
    pub steps: Vec<String>,
    pub costs_paid: Vec<String>,
    pub failure_signal_fired: bool,
    pub closes: bool,
}

fn project_move(row: &Value) -> CoreResult<InventoryMove> {
    let text = |field: &str| match &row[field] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let strings = |field: &str| -> CoreResult<Vec<String>> {
        let Some(items) = row.get(field) else {
            return Ok(Vec::new());
        };
        let invalid =
            || CoreError::Validation(format!("journal.jsonl {field} must be a string array"));
        items
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(|item| item.as_str().map(str::to_owned).ok_or_else(invalid))
            .collect()
    };
    Ok(InventoryMove {
        move_number: row["move"]
            .as_u64()
            .ok_or_else(|| CoreError::Validation("missing move number".into()))?,
        pass: row["pass"].clone(),
        strategy: text("strategy"),
        entry: text("entry"),
        action: text("action"),
        output: text("output"),
        steps: strings("steps")?,
        costs_paid: strings("costs_paid")?,
        failure_signal_fired: row["failure_signal_fired"] == true,
        closes: row["closes"] == true,
    })
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct LocalAttackObservation {
    pub slug: String,
    pub stage: &'static str,
    #[serde(serialize_with = "DerivedMoveBudget::serialize_observed")]
    pub budget: DerivedMoveBudget,
    pub walk: Vec<String>,
    pub moves: Vec<InventoryMove>,
    pub failed_moves: Vec<u64>,
    pub closing_moves: Vec<u64>,
    pub costs: BTreeSet<String>,
    pub cost_counts: BTreeMap<String, u64>,
    pub raw_prefix_end_offset: usize,
    pub raw_sha256: String,
    // Existing controllers use this name when reserving a move.
    pub journal_sha256: String,
    pub cashout_action: Option<&'static str>,
    #[serde(skip)]
    pub is_finished: bool,
    #[serde(skip)]
    inventory: Option<Vec<u8>>,
}

fn has_content(dir: &Path, name: &str) -> CoreResult<bool> {
    Ok(read_confined_regular_file(dir, name)?.is_some_and(|bytes| !bytes.trim_ascii().is_empty()))
}

fn select_writing_action(dir: &Path, slug: &str) -> CoreResult<&'static str> {
    let units = enumerate_actual_unit_dirs_confined(dir, slug)?;
    if units.is_empty() {
        return Ok("unit_checks");
    }
    let mut needs_draft = false;
    let mut needs_evaluation = false;
    for number in units {
        let unit = dir.join("units").join(number.to_string());
        if super::unit_evidence::verify_unit_stamp_read_only(dir, number, false).is_err() {
            return Ok("unit_checks");
        }
        needs_draft |= !has_content(&unit, "draft.md")?;
        needs_evaluation |= !has_content(&unit, "evaluation.md")?;
    }
    Ok(if needs_draft {
        "draft"
    } else if needs_evaluation {
        "evaluation"
    } else {
        "finish"
    })
}

pub(crate) fn observe_local_attack(
    attack_root: &Path,
    slug: &str,
) -> CoreResult<LocalAttackObservation> {
    validate_slug(slug)?;
    super::ensure_confined_real_dir(attack_root, "attack root")?;
    let dir = attack_root.join(slug);
    let snapshot = read_journal_snapshot(&dir)?;
    // This confined read checks the units directory even if the inventory is absent.
    let inventory = read_confined_regular_file(&dir, INVENTORY_PATH)?;
    let finish = read_validated_native_finish_receipt(attack_root, slug, None)?;
    let (budget, has_plan, claim_set) =
        read_local_budget(&dir, &snapshot.rows, inventory.is_some(), finish.is_some())?;
    let mut moves = Vec::with_capacity(snapshot.rows.len());
    let mut walk = Vec::new();
    let mut failed_moves = Vec::new();
    let mut closing_moves = Vec::new();
    let mut cost_counts = BTreeMap::new();
    for row in &snapshot.rows {
        let mv = project_move(row)?;
        if walk.last() != Some(&mv.strategy) {
            walk.push(mv.strategy.clone());
        }
        if mv.failure_signal_fired {
            failed_moves.push(mv.move_number);
        }
        if mv.closes {
            closing_moves.push(mv.move_number);
        }
        for cost in mv.costs_paid.iter().collect::<BTreeSet<_>>() {
            *cost_counts.entry(cost.clone()).or_insert(0) += 1;
        }
        moves.push(mv);
    }
    let stage = if let Some((doc, _)) = &finish {
        if doc["outcome"] == "solved-in-literature" {
            "finished (solved-in-literature)"
        } else {
            "finished (cashed-out)"
        }
    } else if inventory.is_some() {
        "stage 8 (write)"
    } else if budget.cashout_due {
        "stage 7 (cash out)"
    } else if has_plan {
        "stage 5 (attack)"
    } else if has_content(&dir, "novelty.md")? {
        "stage 4 (precondition scan)"
    } else if claim_set {
        "stage 3 (study and novelty check)"
    } else {
        "stage 2 (set the problem)"
    };
    let cashout_action = if finish.is_some() {
        (!has_content(&dir, "HANDOFF.md")?).then_some("handoff")
    } else if !closing_moves.is_empty() && !has_content(&dir, "units/consolidation.md")? {
        Some("consolidation")
    } else if inventory.is_some() {
        Some(select_writing_action(&dir, slug)?)
    } else {
        budget.cashout_due.then_some("inventory")
    };
    Ok(LocalAttackObservation {
        slug: slug.to_owned(),
        stage,
        budget,
        walk,
        moves,
        failed_moves,
        closing_moves,
        costs: cost_counts.keys().cloned().collect(),
        cost_counts,
        raw_prefix_end_offset: snapshot.raw_prefix_end_offset,
        raw_sha256: snapshot.sha256.clone(),
        journal_sha256: snapshot.sha256,
        cashout_action,
        is_finished: finish.is_some(),
        inventory,
    })
}

const BEGIN_MARKER: &str = "<!-- exactory:inventory:v1 begin -->";
const END_MARKER: &str = "<!-- exactory:inventory:v1 end -->";
const CANDIDATES_HEADER: &str = "## Candidate units and evidence";
const PROBES_HEADER: &str = "## Used probes";

fn escape_markdown(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' | '\n' => {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("<br>");
            }
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\\' | '|' | '*' | '_' | '~' | '[' | ']' | '`' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn format_move_numbers(nums: &[u64]) -> String {
    if nums.is_empty() {
        return "None".into();
    }
    nums.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_generated_block(obs: &LocalAttackObservation) -> String {
    let b = &obs.budget;
    let walk = if obs.walk.is_empty() {
        "None".into()
    } else {
        obs.walk
            .iter()
            .map(|name| {
                // A code span cannot escape its own delimiter or hide a marker
                // from the byte-level scanner used when refreshing an inventory.
                if name.contains(['`', '<', '\r', '\n']) {
                    escape_markdown(name)
                } else {
                    format!("`{name}`")
                }
            })
            .collect::<Vec<_>>()
            .join(" → ")
    };
    let triggers = b
        .cashout_triggers
        .iter()
        .map(|s| format!("`{s}`"))
        .collect::<Vec<_>>()
        .join(", ");
    // The block records the stage that prompted cash-out, even on stage 8 refresh.
    let mut text = format!(
        "{BEGIN_MARKER}

## Cash-out

- Stage 7 (cash out)
- Triggers {triggers}
- Moves {}/{MOVE_HARD_CAP}
- Pass {}/{PASS_COUNT}, {}/{MOVES_PER_PASS} moves
- Walk {walk}
- Journal SHA-256 `{}`
- Fired failure signals — {}
- Closing moves — {}

## Cost ledger

| Cost | Moves paying cost |
|---|---:|
",
        b.moves_used,
        b.current_pass,
        b.moves_in_pass,
        obs.journal_sha256,
        format_move_numbers(&obs.failed_moves),
        format_move_numbers(&obs.closing_moves)
    );
    for (cost, count) in &obs.cost_counts {
        let _ = writeln!(text, "| {} | {count} |", escape_markdown(cost));
    }
    if obs.moves.is_empty() {
        text.push_str("\nNo journal moves\n");
    }
    for run in obs.moves.chunk_by(|a, b| a.strategy == b.strategy) {
        let _ = writeln!(
            text,
            "\n## Strategy — {}\n",
            escape_markdown(&run[0].strategy)
        );
        text.push_str("| Move | Pass | Entry | Action | Output | Steps | Costs paid | Failure fired | Closes |\n|---:|---:|---|---|---|---|---|---|---|\n");
        for mv in run {
            let _ = writeln!(
                text,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                mv.move_number,
                escape_markdown(&mv.pass.to_string()),
                escape_markdown(&mv.entry),
                escape_markdown(&mv.action),
                escape_markdown(&mv.output),
                escape_markdown(&mv.steps.join(", ")),
                escape_markdown(&mv.costs_paid.join(", ")),
                mv.failure_signal_fired,
                mv.closes
            );
        }
    }
    let _ = write!(text, "\n{END_MARKER}");
    text
}

fn render_inventory_with_sections(obs: &LocalAttackObservation, notes: &[u8]) -> String {
    let has_heading = |heading: &str| {
        notes
            .split(|&b| b == b'\n')
            .any(|line| line.trim_ascii() == heading.as_bytes())
    };
    let mut text = format!(
        "# Unit Inventory for {}\n\n{}\n",
        obs.slug,
        render_generated_block(obs)
    );
    if !has_heading(CANDIDATES_HEADER) {
        let _ = writeln!(text, "\n{CANDIDATES_HEADER}");
    }
    if !has_heading(PROBES_HEADER) {
        let _ = writeln!(
            text,
            "\n{PROBES_HEADER}\n\n| id | question | elapsed_seconds |\n|---|---|---:|"
        );
    }
    text
}

pub(crate) fn render_stall_inventory_markdown(obs: &LocalAttackObservation) -> String {
    render_inventory_with_sections(obs, &[])
}

fn build_inventory_bytes(obs: &LocalAttackObservation) -> CoreResult<Vec<u8>> {
    let Some(raw) = &obs.inventory else {
        return Ok(render_stall_inventory_markdown(obs).into_bytes());
    };
    let skeleton = format!(
        "# Unit Inventory for {}\n\nList each numbered unit under `units/<n>/`.\n",
        obs.slug
    );
    let marker_prefix = b"<!-- exactory:inventory:";
    let mut markers = raw
        .windows(marker_prefix.len())
        .enumerate()
        .filter_map(|(index, part)| (part == marker_prefix).then_some(index));
    let invalid = || {
        CoreError::Validation(
            "inventory_boundaries: expected a single unambiguous generated inventory block".into(),
        )
    };
    if let Some(notes) = raw.strip_prefix(skeleton.as_bytes()) {
        // The old skeleton had no generated region. Any markers belong to the author.
        if markers.next().is_some() {
            return Err(invalid());
        }
        let mut bytes = render_inventory_with_sections(obs, notes).into_bytes();
        bytes.extend_from_slice(notes);
        return Ok(bytes);
    }

    let is_marker = |index: usize, marker: &str| {
        let rest = &raw[index..];
        (index == 0 || raw[index - 1] == b'\n')
            && rest.strip_prefix(marker.as_bytes()).is_some_and(|tail| {
                tail.is_empty() || tail.starts_with(b"\n") || tail.starts_with(b"\r\n")
            })
    };
    let begin = markers.next().ok_or_else(invalid)?;
    let end = markers.next().ok_or_else(invalid)?;
    if markers.next().is_some() || !is_marker(begin, BEGIN_MARKER) || !is_marker(end, END_MARKER) {
        return Err(invalid());
    }
    // Author data outside the delimiters is opaque, including line endings.
    let mut bytes = raw[..begin].to_vec();
    bytes.extend_from_slice(render_generated_block(obs).as_bytes());
    bytes.extend_from_slice(&raw[end + END_MARKER.len()..]);
    Ok(bytes)
}

fn require_stall_due(obs: &LocalAttackObservation) -> CoreResult<()> {
    if obs.is_finished {
        return Err(CoreError::Validation(format!(
            "attack_finished: {}",
            obs.slug
        )));
    }
    if !obs.budget.cashout_due {
        return Err(CoreError::Validation(format!(
            "cashout_not_due: {}",
            obs.slug
        )));
    }
    Ok(())
}

pub(crate) fn write_or_upgrade_stall_inventory(
    attack_root: &Path,
    slug: &str,
) -> CoreResult<Value> {
    validate_slug(slug)?;
    super::ensure_confined_real_dir(attack_root, "attack root")?;
    let dir = attack_root.join(slug);
    if fs::symlink_metadata(&dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Err(CoreError::Validation(format!("cashout_not_due: {slug}")));
    }
    // A platform that needs a persistent lock file must check eligibility before creating it.
    #[cfg(not(unix))]
    require_stall_due(&observe_local_attack(attack_root, slug)?)?;
    let _lock = lock_attack_directory(&dir)?;
    let obs = observe_local_attack(attack_root, slug)?;
    require_stall_due(&obs)?;
    let bytes = build_inventory_bytes(&obs)?;
    let path = dir.join(INVENTORY_PATH);
    if obs.inventory.as_deref() != Some(bytes.as_slice()) {
        if read_confined_regular_file(&dir, INVENTORY_PATH)? != obs.inventory {
            return Err(CoreError::Validation(
                "inventory_changed: refresh the inventory before retrying".into(),
            ));
        }
        if obs.inventory.is_none() {
            let units = dir.join("units");
            match fs::create_dir(&units) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    super::ensure_confined_real_dir(&units, "units directory")?
                }
                Err(e) => return Err(CoreError::format_io(&units, e)),
            }
        }
        write_atomic_bytes(&path, &bytes, true)?;
    }
    Ok(
        json!({"slug":slug,"inventory":path.display().to_string(),"cashout_triggers":obs.budget.cashout_triggers}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{fs, path::Path};
    use tempfile::TempDir;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn renders_cap_ledger_and_identifies_pending_unit_work() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let mut rows = make_rows(24);
        for (i, row) in rows.iter_mut().enumerate() {
            row["strategy"] = json!("prove-the-barrier-first");
            row["costs_paid"] = if i % 2 == 0 {
                json!(["constructivity", "object", "obligations"])
            } else {
                json!(["object", "obligations"])
            };
        }
        write_journal(&dir, &rows)?;
        let observe = || observe_local_attack(root.path(), "sample");
        let obs = observe()?;
        assert_eq!(obs.stage, "stage 7 (cash out)");
        assert_eq!(obs.cashout_action, Some("inventory"));
        let rendered = render_stall_inventory_markdown(&obs);
        assert!(rendered.starts_with("# Unit Inventory for sample\n\n<!-- exactory:inventory:v1 begin -->\n\n## Cash-out\n\n- Stage 7 (cash out)\n- Triggers `move_hard_cap`, `pass_budget_exhausted`\n- Moves 24/24\n- Pass 3/3, 8/8 moves\n- Walk `prove-the-barrier-first`\n- Journal SHA-256 `"));
        assert!(rendered.contains("| constructivity | 12 |\n| object | 24 |\n| obligations | 24 |\n\n## Strategy — prove-the-barrier-first\n"));
        assert_eq!(
            rendered
                .matches("| export-the-lemma-to-sibling-problems |")
                .count(),
            24
        );
        assert!(rendered.ends_with("<!-- exactory:inventory:v1 end -->\n\n## Candidate units and evidence\n\n## Used probes\n\n| id | question | elapsed_seconds |\n|---|---|---:|\n"));
        write_or_upgrade_stall_inventory(root.path(), "sample")?;
        assert_eq!(fs::read_to_string(dir.join(INVENTORY_PATH))?, rendered);
        assert_eq!(observe()?.stage, "stage 8 (write)");
        assert_eq!(observe()?.cashout_action, Some("unit_checks"));
        let unit = dir.join("units/1");
        fs::create_dir(&unit)?;
        fs::write(unit.join("unit.json"), "{}")?;
        let stamp = json!({"unit_sha256":compute_sha256_hex(b"{}")});
        fs::write(unit.join("check-unit.json"), stamp.to_string())?;
        assert_eq!(observe()?.cashout_action, Some("draft"));
        fs::write(unit.join("draft.md"), "draft")?;
        assert_eq!(observe()?.cashout_action, Some("evaluation"));
        fs::write(unit.join("evaluation.md"), "evaluation")?;
        assert_eq!(observe()?.cashout_action, Some("finish"));
        fs::write(unit.join("unit.json"), "{} ")?;
        assert_eq!(observe()?.cashout_action, Some("unit_checks"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_linked_inputs_and_destinations_without_following_them() -> TestResult {
        use std::os::unix::fs::symlink;
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let outside = tempfile::tempdir()?;
        let target = outside.path().join("file");
        fs::write(&target, "do not change")?;
        fs::write(dir.join("openings.json"), r#"{"openings":[]}"#)?;
        symlink(outside.path(), dir.join("units"))?;
        assert!(write_or_upgrade_stall_inventory(root.path(), "sample").is_err());
        assert!(!outside.path().join("INVENTORY.md").exists());
        fs::remove_file(dir.join("units"))?;
        fs::create_dir(dir.join("units"))?;
        for rel in [
            INVENTORY_PATH,
            "units/FINISHED.json",
            JOURNAL_PATH,
            "problem.json",
            "preconditions.json",
            "openings.json",
        ] {
            let path = dir.join(rel);
            if rel == "openings.json" {
                fs::remove_file(&path)?;
            }
            symlink(&target, &path)?;
            assert!(
                observe_local_attack(root.path(), "sample").is_err(),
                "{rel}"
            );
            assert!(
                write_or_upgrade_stall_inventory(root.path(), "sample").is_err(),
                "{rel}"
            );
            assert!(path.is_symlink());
            fs::remove_file(&path)?;
        }
        symlink(&dir, root.path().join("link"))?;
        assert!(observe_local_attack(root.path(), "link").is_err());
        assert!(write_or_upgrade_stall_inventory(root.path(), "../sample").is_err());
        assert_eq!(fs::read_to_string(target)?, "do not change");
        Ok(())
    }

    #[test]
    fn enforces_next_pass_and_boolean_flags_on_walsh_resumption() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let mut rows = make_rows(22);
        for row in &mut rows[..21] {
            row["pass"] = json!(1);
        }
        write_journal(&dir, &rows[..21])?;
        let snapshot = read_journal_snapshot(&dir)?;
        for pass in [0, 1, 2, 4] {
            rows[21]["pass"] = json!(pass);
            assert!(append_journal_row_preserving_prefix(&dir, &snapshot, &rows[21]).is_err());
        }
        rows[21]["pass"] = json!(3);
        for flag in ["failure_signal_fired", "closes"] {
            rows[21][flag] = json!("false");
            assert!(append_journal_row_preserving_prefix(&dir, &snapshot, &rows[21]).is_err());
            rows[21][flag] = json!(false);
        }
        assert_eq!(fs::read(dir.join(JOURNAL_PATH))?, snapshot.raw);
        append_journal_row_preserving_prefix(&dir, &snapshot, &rows[21])?;
        let after = read_journal_snapshot(&dir)?;
        assert!(after.raw.starts_with(&snapshot.raw));
        assert_eq!(after.rows, rows);
        let b = observe_local_attack(root.path(), "sample")?.budget;
        assert_eq!(
            (b.current_pass, b.moves_in_pass, b.next_move),
            (3, 6, Some(23))
        );
        Ok(())
    }

    #[test]
    fn bounds_diagnostics_and_accepts_a_caller_catalogue() -> TestResult {
        let mut rows = make_rows(1);
        rows[0]["entry"] = json!("custom");
        rows[0]["trigger_features"] = json!(["shape.size", "shape.size", "shape.missing"]);
        let problem = json!({"shape":{"size":"small"}});
        let b = derive_move_budget_with_catalogue(
            &rows,
            Some(&problem),
            0,
            false,
            false,
            false,
            Some(&|e| e == "custom"),
        )?;
        assert_eq!(
            b.diagnostics,
            [json!({"code":"historical_trigger_missing","feature":"shape.missing","first_move":1})]
        );
        rows[0]["trigger_features"] =
            json!((0..100).map(|i| format!("shape.{i}")).collect::<Vec<_>>());
        assert_eq!(
            derive_move_budget(&rows, Some(&problem), 0, false, false, false)?
                .diagnostics
                .len(),
            32
        );
        Ok(())
    }

    #[test]
    fn strategy_cannot_add_inventory_markers_through_walk() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let mut rows = make_rows(1);
        rows[0]["strategy"] = json!("A\n<!-- exactory:inventory:v1 begin -->");
        rows[0]["closes"] = json!(true);
        write_journal(&dir, &rows)?;
        write_or_upgrade_stall_inventory(root.path(), "sample")?;
        let first = fs::read_to_string(dir.join(INVENTORY_PATH))?;
        assert_eq!(first.matches(BEGIN_MARKER).count(), 1);
        write_or_upgrade_stall_inventory(root.path(), "sample")?;
        assert_eq!(fs::read_to_string(dir.join(INVENTORY_PATH))?, first);
        Ok(())
    }

    fn create_attack() -> std::io::Result<TempDir> {
        let root = tempfile::tempdir()?;
        fs::create_dir(root.path().join("sample"))?;
        Ok(root)
    }

    fn make_rows(count: usize) -> Vec<Value> {
        (1..=count).map(|n| json!({
            "move": n, "pass": (n-1)/8+1, "strategy": "A",
            "entry": "export-the-lemma-to-sibling-problems", "action": "try", "output": "result",
            "costs_paid": [], "steps": [], "failure_signal_fired": false, "closes": false
        })).collect()
    }

    fn write_journal(dir: &Path, rows: &[Value]) -> std::io::Result<()> {
        let lines = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join("journal.jsonl"), lines)
    }

    #[test]
    fn local_budget_carries_the_attack_slug_in_every_projection() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let (budget, _, _) = read_local_budget(&dir, &[], false, false)?;
        assert_eq!(json!(budget)["slug"], "sample");
        let obs = observe_local_attack(root.path(), "sample")?;
        assert_eq!(json!(obs)["budget"]["slug"], "sample");
        let unbound = derive_move_budget(&[], None, 0, false, false, false)?;
        assert!(json!(unbound).get("slug").is_none());
        assert_eq!(unbound.to_public_json("sample"), json!(budget));
        Ok(())
    }

    #[test]
    fn projects_next_slot_and_both_caps() -> TestResult {
        for (n, pass, slot, next, left) in [
            (0, 1, 0, Some(1), 24),
            (7, 1, 7, Some(8), 17),
            (8, 2, 0, Some(9), 16),
            (9, 2, 1, Some(10), 15),
            (16, 3, 0, Some(17), 8),
            (17, 3, 1, Some(18), 7),
            (21, 3, 5, Some(22), 3),
            (22, 3, 6, Some(23), 2),
            (23, 3, 7, Some(24), 1),
            (24, 3, 8, None, 0),
            (25, 3, 8, None, 0),
        ] {
            let b = json!(derive_move_budget(
                &make_rows(n),
                None,
                0,
                false,
                false,
                false
            )?);
            assert_eq!(b["current_pass"], pass, "after move {n}");
            assert_eq!(b["moves_in_pass"], slot);
            assert_eq!(b["moves_used"], n);
            assert_eq!(b["next_move"], json!(next));
            assert_eq!(b["moves_remaining"], left);
            assert_eq!(b["cashout_due"], n >= 24);
            assert_eq!(
                b["cashout_triggers"],
                if n >= 24 {
                    json!(["move_hard_cap", "pass_budget_exhausted"])
                } else {
                    json!([])
                }
            );
        }
        Ok(())
    }

    #[test]
    fn reports_walsh_history_without_renumbering() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        fs::write(dir.join("problem.json"), r#"{"shape":{"size":"large"}}"#)?;
        for n in 21..=23 {
            let mut rows = make_rows(n);
            for row in &mut rows {
                row["pass"] = json!(1);
            }
            for row in &mut rows[6..21] {
                row["entry"] = json!("replace-concrete-object-with-family");
                row["trigger_features"] = json!(["shape.scale", "shape.size"]);
            }
            write_journal(&dir, &rows)?;
            let b = json!(observe_local_attack(root.path(), "sample")?.budget);
            assert_eq!(b["current_pass"], 3);
            assert_eq!(b["moves_in_pass"], n - 16);
            assert_eq!(b["next_move"], n + 1);
            assert_eq!(
                b["diagnostics"],
                json!([
                    {"code":"legacy_pass_mismatch","first_move":9,"recorded_pass":1,"effective_pass":3},
                    {"code":"historical_entry_unknown","first_move":7,"entry":"replace-concrete-object-with-family"},
                    {"code":"historical_trigger_missing","first_move":7,"feature":"shape.scale"}
                ])
            );
        }
        Ok(())
    }

    #[test]
    fn journal_prefix_includes_blank_lines_before_and_after_append() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        for raw in [
            b"{\"move\":1,\"pass\":1}\n\n\n".as_slice(),
            b" \r\n{\"move\":1,\"pass\":1}\r\n\t\r\n  ",
            b"\n\n\t",
        ] {
            let path = dir.join(JOURNAL_PATH);
            fs::write(&path, raw)?;
            let snapshot = read_journal_snapshot(&dir)?;
            let count = snapshot.rows.len();
            let digest = json!(compute_sha256_hex(raw));
            let span = compute_journal_prefix_digest(raw, count)?;
            assert_eq!((span.byte_end, span.row_count), (raw.len(), count));
            assert_eq!(span.sha256, digest);
            assert!(compute_journal_prefix_digest(raw, count + 1).is_err());
            assert_eq!(snapshot.prefix(count), Some(raw));
            assert!(snapshot.matches_prefix(count, &digest));
            let row = json!({"pass":1,"move":count+1,"failure_signal_fired":false,"closes":false});
            append_journal_row_preserving_prefix(&dir, &snapshot, &row)?;
            let after = read_journal_snapshot(&dir)?;
            assert!(after.raw.starts_with(raw));
            if raw.ends_with(b"\n") {
                assert_eq!(compute_journal_prefix_digest(&after.raw, count)?, span);
                let truncated = compute_sha256_hex(&raw[..raw.len() - 1]);
                assert!(!after.matches_prefix(count, &json!(truncated)));
            }
            assert!(after.matches_prefix(count, &digest));
            assert!(!after.matches_prefix(count, &json!(compute_sha256_hex(b"changed"))));
            fs::remove_file(path)?;
        }
        Ok(())
    }

    #[test]
    fn observation_records_raw_journal_boundaries_and_digest() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let first = b"{\"move\":1,\"pass\":1}\r\n";
        let second = b"  {\"move\":2,\"pass\":1}\n";
        let raw = [first.as_slice(), b" \n", second, b"\t\n\n"].concat();
        fs::write(dir.join(JOURNAL_PATH), &raw)?;
        let snapshot = read_journal_snapshot(&dir)?;
        assert_eq!(snapshot.row_spans[0], 0..first.len());
        let start = first.len() + 2;
        assert_eq!(snapshot.row_spans[1], start..start + second.len());
        assert_eq!(snapshot.prefix(1), Some(&raw[..start]));
        assert_eq!(compute_journal_prefix_digest(&raw, 1)?.byte_end, start);
        let obs = json!(observe_local_attack(root.path(), "sample")?);
        assert_eq!(obs["raw_prefix_end_offset"], raw.len());
        assert_eq!(obs["raw_sha256"], compute_sha256_hex(&raw));
        assert_eq!(obs["journal_sha256"], obs["raw_sha256"]);
        Ok(())
    }

    #[test]
    fn append_keeps_noncanonical_prefix() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let path = dir.join("journal.jsonl");
        let raw = b" \r\n { \"walk\":\"A\", \"strategy\":\"A\", \"move\": 1, \"pass\":1, \"extra\":{} }  \r\n\r\n\t";
        for prefix in [raw.as_slice(), &raw[..raw.len() - 1], &raw[..raw.len() - 5]] {
            fs::write(&path, prefix)?;
            let snapshot = read_journal_snapshot(&dir)?;
            assert_eq!(snapshot.raw, prefix);
            assert_eq!(snapshot.rows[0]["extra"], json!({}));
            assert_eq!(snapshot.sha256, compute_sha256_hex(prefix));
            let row = json!({"pass":1,"move":2,"failure_signal_fired":false,"closes":false});
            let hash = append_journal_row_preserving_prefix(&dir, &snapshot, &row)?;
            let mut expected = prefix.to_vec();
            if !prefix.ends_with(b"\n") {
                expected.push(b'\n');
            }
            expected.extend_from_slice(
                b"{\"closes\":false,\"failure_signal_fired\":false,\"move\":2,\"pass\":1}\n",
            );
            assert_eq!(fs::read(&path)?, expected);
            assert_eq!(hash, compute_sha256_hex(&expected));
            fs::remove_file(&path)?;
        }
        Ok(())
    }

    #[test]
    fn refuses_premature_stall_without_creating_units() -> TestResult {
        let root = create_attack()?;
        let result = write_or_upgrade_stall_inventory(root.path(), "sample");
        assert!(matches!(result, Err(e) if e.to_string().contains("cashout_not_due")));
        assert_eq!(fs::read_dir(root.path().join("sample"))?.count(), 0);
        let missing = write_or_upgrade_stall_inventory(root.path(), "missing");
        assert!(matches!(missing, Err(e) if e.to_string().contains("cashout_not_due")));
        assert!(!root.path().join("missing").exists());
        Ok(())
    }

    #[test]
    fn zero_openings_produce_idempotent_empty_inventory() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        fs::write(dir.join("openings.json"), r#"{"openings":[]}"#)?;
        write_or_upgrade_stall_inventory(root.path(), "sample")?;
        let path = dir.join("units/INVENTORY.md");
        let text = fs::read_to_string(&path)?;
        assert!(text.contains("No journal moves"));
        assert!(text.contains("- Stage 7 (cash out)\n- Triggers `zero_openings`\n- Moves 0/24"));
        assert!(text.contains("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));
        write_or_upgrade_stall_inventory(root.path(), "sample")?;
        assert_eq!(fs::read_to_string(path)?, text);
        Ok(())
    }

    #[test]
    fn keeps_forfeited_pass_slots_and_stops_trusting_inconsistent_labels() -> TestResult {
        let mut rows = make_rows(10);
        rows[1]["pass"] = json!(2);
        for row in &mut rows[2..] {
            row["pass"] = json!(3);
        }
        let b = derive_move_budget(&rows, None, 0, false, false, false)?;
        assert_eq!(
            (
                b.current_pass,
                b.moves_in_pass,
                b.moves_remaining,
                b.next_move
            ),
            (3, 8, 14, None)
        );
        assert_eq!(b.cashout_triggers, ["pass_budget_exhausted"]);
        assert!(b.diagnostics.is_empty());

        rows[2]["pass"] = Value::Null;
        let b = derive_move_budget(&rows[..4], None, 0, false, false, false)?;
        assert_eq!(
            (b.current_pass, b.moves_in_pass, b.next_move),
            (2, 3, Some(5))
        );
        assert_eq!(
            b.diagnostics,
            [
                json!({"code":"legacy_pass_mismatch","first_move":3,"recorded_pass":null,"effective_pass":2})
            ]
        );
        Ok(())
    }

    #[test]
    fn carries_failures_across_passes_and_resets_only_the_window() -> TestResult {
        for n in [9, 17] {
            let mut rows = make_rows(n);
            for row in &mut rows[n - 3..] {
                row["failure_signal_fired"] = json!(true);
            }
            let b = derive_move_budget(&rows[..n - 1], None, 0, false, false, false)?;
            assert_eq!((b.consecutive_failures, b.next_move), (2, Some(n)));
            let b = derive_move_budget(&rows, None, 0, false, false, false)?;
            assert_eq!((b.consecutive_failures, b.next_move), (3, None));
            assert_eq!(b.cashout_triggers, ["consecutive_failures"]);
            let b = derive_move_budget(&rows, None, n, false, false, false)?;
            assert_eq!(
                (b.consecutive_failures, b.moves_used, b.next_move),
                (0, n, Some(n + 1))
            );
            rows[n - 2]["failure_signal_fired"] = json!(false);
            assert_eq!(
                derive_move_budget(&rows, None, 0, false, false, false)?.consecutive_failures,
                1
            );
        }
        Ok(())
    }

    #[test]
    fn emits_every_trigger_in_wire_order_and_blocks_terminal_states() -> TestResult {
        let mut rows = make_rows(24);
        for row in &mut rows[21..] {
            row["failure_signal_fired"] = json!(true);
        }
        rows[23]["closes"] = json!(true);
        let b = derive_move_budget(&rows, None, 0, true, false, false)?;
        assert_eq!(
            b.cashout_triggers,
            [
                "move_closed",
                "move_hard_cap",
                "pass_budget_exhausted",
                "consecutive_failures",
                "zero_openings"
            ]
        );
        for (inventory, finished) in [(true, false), (false, true)] {
            let b = derive_move_budget(&[], None, 0, false, inventory, finished)?;
            assert!(!b.cashout_due);
            assert_eq!(b.next_move, None);
        }
        rows[0]["closes"] = json!(true);
        let b = derive_move_budget(&rows[..2], None, 2, false, false, false)?;
        assert_eq!(b.cashout_triggers, ["move_closed"]);
        Ok(())
    }

    #[test]
    fn future_reset_warns_without_clearing_failures_or_hiding_a_valid_stamp() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let mut rows = make_rows(4);
        for row in &mut rows {
            row["failure_signal_fired"] = json!(true);
        }
        let direct = derive_move_budget(&rows, None, 99, false, false, false)?;
        assert_eq!(direct.consecutive_failures, 4);
        assert!(direct.cashout_due);
        assert!(
            direct
                .diagnostics
                .iter()
                .any(|d| d["failed_after_move"] == 99 && d["moves_used"] == 4)
        );
        write_journal(&dir, &rows)?;
        let doc = json!({"strategies":[
            {"name":"A","verdict":"failed","failed_after_move":1},
            {"name":"B","verdict":"failed","failed_after_move":99}
        ]});
        fs::write(dir.join("preconditions.json"), doc.to_string())?;
        let budget = observe_local_attack(root.path(), "sample")?.budget;
        assert_eq!(budget.consecutive_failures, 3);
        assert!(budget.cashout_due);
        assert!(
            budget
                .diagnostics
                .iter()
                .any(|d| d["failed_after_move"] == 99 && d["moves_used"] == 4)
        );
        Ok(())
    }

    #[test]
    fn only_failure_records_reset_the_window() {
        for verdict in ["open", "active", "succeeded", "yes", "unknown"] {
            let doc = json!({
                "A":{"verdict":"failed","failed_after_move":1},
                "B":{"verdict":verdict,"failed_after_move":4}
            });
            assert_eq!(
                extract_latest_failure_reset_from_preconditions_value(&doc),
                1
            );
        }
    }

    #[test]
    fn reads_latest_reset_from_each_preconditions_encoding() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let mut rows = make_rows(4);
        for row in &mut rows {
            row["failure_signal_fired"] = json!(true);
        }
        write_journal(&dir, &rows)?;
        for doc in [
            json!({"A":{"failed_after_move":3},"B":{"failed_after_move":1}}),
            json!({"strategies":[{"name":"A","failed_after_move":3},{"name":"B","failed_after_move":1}]}),
        ] {
            fs::write(dir.join("preconditions.json"), doc.to_string())?;
            let obs = observe_local_attack(root.path(), "sample")?;
            assert_eq!(obs.budget.consecutive_failures, 1);
            assert_eq!(obs.failed_moves, [1, 2, 3, 4]);
            assert_eq!(obs.budget.next_move, Some(5));
        }
        Ok(())
    }

    #[test]
    fn rejects_damaged_journals_without_mutation() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let path = dir.join("journal.jsonl");
        for raw in [
            b"\xff".as_slice(),
            b"{",
            b"[]",
            b"{}",
            b"{\"move\":1,\"move\":1}",
            b"{\"move\":1}\n{\"move\":1}",
            b"{\"move\":2}",
        ] {
            fs::write(&path, raw)?;
            assert!(read_journal_snapshot(&dir).is_err());
            assert_eq!(fs::read(&path)?, raw);
        }
        Ok(())
    }

    #[test]
    fn rejects_stale_appends_and_new_move_after_exhaustion() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let missing = read_journal_snapshot(&dir)?;
        assert!(missing.raw.is_empty() && missing.rows.is_empty());
        let rows = make_rows(25);
        write_journal(&dir, &rows[..24])?;
        let full = read_journal_snapshot(&dir)?;
        assert!(append_journal_row_preserving_prefix(&dir, &missing, &rows[0]).is_err());
        assert!(append_journal_row_preserving_prefix(&dir, &full, &rows[24]).is_err());
        assert_eq!(fs::read(dir.join("journal.jsonl"))?, full.raw);
        Ok(())
    }

    #[test]
    fn serializes_appends_from_the_same_snapshot() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let snapshot = read_journal_snapshot(&dir)?;
        let barrier = std::sync::Barrier::new(2);
        let append = |strategy: &str| {
            let row = json!({"move":1,"pass":1,"strategy":strategy,"failure_signal_fired":false,"closes":false});
            barrier.wait();
            append_journal_row_preserving_prefix(&dir, &snapshot, &row)
        };
        let results = std::thread::scope(|scope| {
            let a = scope.spawn(|| append("A"));
            let b = append("B");
            a.join().map(|a| [a, b])
        })
        .map_err(|_| "journal writer failed")?;
        let current = read_journal_snapshot(&dir)?;
        assert_eq!(current.rows.len(), 1);
        assert_eq!(
            results.into_iter().flatten().collect::<Vec<_>>(),
            [current.sha256]
        );
        Ok(())
    }

    #[test]
    fn preserves_walk_runs_counts_costs_once_and_escapes_markdown() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let mut rows = make_rows(4);
        rows[2]["strategy"] = json!("B");
        rows[1]["costs_paid"] = json!(["object", "object", "constructivity"]);
        rows[2]["costs_paid"] = json!(["object"]);
        rows[2]["output"] = json!("x|y\r\n**proof** <!-- note -->");
        rows[2]["steps"] = json!(["s|1", "s2"]);
        rows[0]["failure_signal_fired"] = json!(true);
        rows[3]["closes"] = json!(true);
        write_journal(&dir, &rows)?;
        let obs = observe_local_attack(root.path(), "sample")?;
        assert_eq!(obs.walk, ["A", "B", "A"]);
        assert_eq!(obs.failed_moves, [1]);
        assert_eq!(obs.closing_moves, [4]);
        assert_eq!(obs.cashout_action, Some("consolidation"));
        assert_eq!(
            obs.cost_counts,
            BTreeMap::from([("constructivity".into(), 1), ("object".into(), 2)])
        );
        let text = render_stall_inventory_markdown(&obs);
        let headings = text
            .lines()
            .filter_map(|s| s.strip_prefix("## Strategy — "))
            .collect::<Vec<_>>();
        assert_eq!(headings, ["A", "B", "A"]);
        assert!(text.contains("| constructivity | 1 |\n| object | 2 |"));
        assert!(text.contains(r"x\|y<br>\*\*proof\*\* &lt;!-- note --&gt; | s\|1, s2 |"));
        assert!(text.contains("| true | false |"));
        assert!(text.contains("| false | true |"));
        assert!(text.contains(&compute_sha256_hex(&fs::read(dir.join("journal.jsonl"))?)));
        Ok(())
    }

    #[test]
    fn upgrades_skeleton_and_replaces_only_one_generated_block() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        fs::create_dir(dir.join("units"))?;
        fs::write(dir.join("openings.json"), r#"{"openings":[]}"#)?;
        let path = dir.join("units/INVENTORY.md");
        let notes = "\r\n## Notes\r\nAlice | test  \r\n## Used probes\r\n| x | y | 2 |";
        fs::write(
            &path,
            format!(
                "# Unit Inventory for sample\n\nList each numbered unit under `units/<n>/`.\n{notes}"
            ),
        )?;
        write_or_upgrade_stall_inventory(root.path(), "sample")?;
        let first = fs::read_to_string(&path)?;
        assert!(first.ends_with(notes));
        assert!(!first.contains("List each numbered unit"));
        assert_eq!(first.matches("## Used probes").count(), 1);
        let edited = format!("preface\r\n{first}\nlast line");
        fs::write(&path, &edited)?;
        write_journal(&dir, &make_rows(1))?;
        write_or_upgrade_stall_inventory(root.path(), "sample")?;
        let second = fs::read_to_string(&path)?;
        assert!(second.contains("- Moves 1/24"));
        assert_eq!(
            edited.split_once(BEGIN_MARKER).ok_or("missing begin")?.0,
            second.split_once(BEGIN_MARKER).ok_or("missing begin")?.0
        );
        assert_eq!(
            edited.split_once(END_MARKER).ok_or("missing end")?.1,
            second.split_once(END_MARKER).ok_or("missing end")?.1
        );
        write_or_upgrade_stall_inventory(root.path(), "sample")?;
        assert_eq!(fs::read_to_string(path)?, second);
        Ok(())
    }

    #[test]
    fn refuses_ambiguous_markers_and_unrecognized_author_files() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        fs::create_dir(dir.join("units"))?;
        fs::write(dir.join("openings.json"), r#"{"openings":[]}"#)?;
        let path = dir.join("units/INVENTORY.md");
        for bad in [
            "author notes only".to_string(),
            format!(
                "# Unit Inventory for sample\n\nList each numbered unit under `units/<n>/`.\n{BEGIN_MARKER}\nauthor notes\n{END_MARKER}"
            ),
            BEGIN_MARKER.into(),
            END_MARKER.into(),
            format!("{END_MARKER}\n{BEGIN_MARKER}"),
            format!("{BEGIN_MARKER}\n{BEGIN_MARKER}\n{END_MARKER}"),
            format!("prefix{BEGIN_MARKER}\n{END_MARKER}"),
            format!("{BEGIN_MARKER}\n{END_MARKER}suffix"),
        ] {
            fs::write(&path, &bad)?;
            assert!(write_or_upgrade_stall_inventory(root.path(), "sample").is_err());
            assert_eq!(fs::read_to_string(&path)?, bad);
        }
        Ok(())
    }

    #[test]
    fn distinguishes_preplan_missing_and_invalid_files_and_validates_receipts() -> TestResult {
        let root = create_attack()?;
        let dir = root.path().join("sample");
        let observe = || observe_local_attack(root.path(), "sample");
        assert_eq!(observe()?.stage, "stage 2 (set the problem)");
        fs::write(dir.join("problem.json"), r#"{"claim":"Claim"}"#)?;
        assert_eq!(observe()?.stage, "stage 3 (study and novelty check)");
        fs::write(dir.join("novelty.md"), "record")?;
        assert_eq!(observe()?.stage, "stage 4 (precondition scan)");
        for bad in ["{", "{}", "null", r#"{"openings":false}"#] {
            fs::write(dir.join("openings.json"), bad)?;
            assert!(observe().is_err());
        }
        fs::write(dir.join("openings.json"), r#"{"openings":[{"name":"A"}]}"#)?;
        assert_eq!(observe()?.stage, "stage 5 (attack)");
        fs::write(dir.join("openings.json"), r#"{"openings":[]}"#)?;
        assert_eq!(observe()?.cashout_action, Some("inventory"));
        fs::create_dir(dir.join("units"))?;
        fs::write(
            dir.join("units/FINISHED.json"),
            r#"{"outcome":"solved-in-literature","units":[]}"#,
        )?;
        assert!(observe().is_err());
        fs::create_dir(dir.join("study"))?;
        fs::write(dir.join("study/problem.md"), "study")?;
        assert_eq!(observe()?.stage, "finished (solved-in-literature)");
        assert!(
            matches!(write_or_upgrade_stall_inventory(root.path(),"sample"), Err(e) if e.to_string().contains("attack_finished"))
        );
        assert_eq!(fs::read_dir(dir.join("units"))?.count(), 1);
        Ok(())
    }
}
