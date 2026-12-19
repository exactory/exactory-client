//! Parse both native precondition encodings and derive catalogue-backed openings.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::catalogue::{
    CatalogueStrategy, is_valid_strategy_name, load_bundled_catalogue, resolve_problem_dotted_path,
    validate_problem_document,
};
use super::{
    read_journal_lines, read_strict_json_file, require_obj, require_str, write_canonical_file,
};
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_sha256_hex, read_confined_regular_file, read_regular_file, write_atomic_bytes,
};
use crate::math_preflight::format_canonical_json;
use crate::store::compute_canonical_digest;
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreconditionsEncoding {
    StrategyMap,
    NamedStrategyArray,
}

#[derive(Debug)]
pub(crate) struct Preconditions {
    pub encoding: PreconditionsEncoding,
    pub records: BTreeMap<String, PreconditionRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Verdict {
    Yes,
    No,
    Unknown,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreconditionAnswer {
    pub question: u32,
    pub answer: Verdict,
    pub cites: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct PreconditionRecord {
    pub verdict: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<Vec<PreconditionAnswer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_after_move: Option<usize>,
    // Native arrays also carry the name and may declare custom opening metadata.
    #[serde(flatten)]
    metadata: Map<String, Value>,
    #[serde(skip)]
    position: usize,
}

fn parse_document(raw: &[u8], file: &str) -> CoreResult<Value> {
    let text = std::str::from_utf8(raw)
        .map_err(|e| CoreError::Validation(format!("{file} invalid UTF-8: {e}")))?;
    parse_strict_json(text, DEFAULT_JSON_MAX_DEPTH)
}

fn parse_record(name: &str, value: Value, position: usize) -> CoreResult<PreconditionRecord> {
    if !is_valid_strategy_name(name) || value.get("strategy").is_some_and(|v| v != name) {
        return Err(CoreError::Validation(
            "invalid preconditions strategy name".into(),
        ));
    }
    for key in ["answers", "note", "failed_after_move"] {
        if value.get(key).is_some_and(Value::is_null) {
            return Err(CoreError::Validation(format!("{name} has null {key}")));
        }
    }
    // Serde also accepts positional structs and externally tagged unit
    // variants. The on-disk schema requires named fields and text verdicts.
    if !value["verdict"].is_string() {
        return Err(CoreError::Validation(format!(
            "{name} requires a string verdict"
        )));
    }
    if let Some(answers) = value["answers"].as_array() {
        for answer in answers {
            let number = answer
                .get("question")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    CoreError::Validation(format!("{name} requires a numbered answer object"))
                })?;
            if !answer["answer"].is_string() || !answer["cites"].is_string() {
                return Err(CoreError::Validation(format!(
                    "{name} question {number} requires string answer and cites fields"
                )));
            }
        }
    }
    let mut record: PreconditionRecord = serde_json::from_value(value)
        .map_err(|e| CoreError::Validation(format!("invalid preconditions for {name}: {e}")))?;
    record.position = position;
    if record
        .note
        .as_ref()
        .is_some_and(|note| note.trim().is_empty())
    {
        return Err(CoreError::Validation(format!("{name} has an empty note")));
    }
    if record.failed_after_move.is_some() && record.verdict != Verdict::No {
        return Err(CoreError::Validation(format!(
            "{name} failed_after_move requires verdict no"
        )));
    }
    let mut seen = BTreeSet::new();
    for answer in record.answers.iter().flatten() {
        let number = answer.question;
        if number == 0 || answer.cites.trim().is_empty() {
            return Err(CoreError::Validation(format!(
                "{name} invalid question {number} or cites"
            )));
        }
        if !seen.insert(number) {
            return Err(CoreError::Validation(format!(
                "{name} duplicate question {number}"
            )));
        }
    }
    Ok(record)
}

pub(crate) fn parse_preconditions_bytes(raw: &[u8]) -> CoreResult<Preconditions> {
    parse_preconditions_value(parse_document(raw, "preconditions.json")?)
}

fn parse_preconditions_value(doc: Value) -> CoreResult<Preconditions> {
    let Value::Object(mut root) = doc else {
        return Err(CoreError::Validation(
            "preconditions.json must be an object".into(),
        ));
    };
    let mut records = BTreeMap::new();
    let encoding = if let Some(envelope) = root.remove("strategies") {
        if !root.is_empty() {
            return Err(CoreError::Validation(
                "ambiguous preconditions.json strategies envelope".into(),
            ));
        }
        let Value::Array(rows) = envelope else {
            return Err(CoreError::Validation(
                "preconditions.json strategies must be an array".into(),
            ));
        };
        for (position, row) in rows.into_iter().enumerate() {
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Validation(format!("missing strategy name at index {position}"))
                })?
                .to_owned();
            let record = parse_record(&name, row, position)?;
            if records.insert(name.clone(), record).is_some() {
                return Err(CoreError::Validation(format!(
                    "duplicate strategy '{name}'"
                )));
            }
        }
        PreconditionsEncoding::NamedStrategyArray
    } else {
        for (name, row) in root {
            let record = parse_record(&name, row, 0)?;
            if let Some(key) = record.metadata.keys().next() {
                return Err(CoreError::Validation(format!(
                    "{name} unknown precondition key '{key}'"
                )));
            }
            records.insert(name, record);
        }
        PreconditionsEncoding::StrategyMap
    };
    Ok(Preconditions { encoding, records })
}

impl Preconditions {
    fn encode_document(&self) -> CoreResult<Value> {
        let encoded = match self.encoding {
            PreconditionsEncoding::StrategyMap => serde_json::to_value(&self.records),
            PreconditionsEncoding::NamedStrategyArray => {
                let mut rows: Vec<_> = self.records.values().collect();
                rows.sort_by_key(|row| row.position);
                serde_json::to_value(rows).map(|rows| json!({"strategies": rows}))
            }
        };
        encoded.map_err(|e| CoreError::Json(e.to_string()))
    }
}

/// Return the last failure stamp, or zero before the first plan or failure.
pub fn extract_latest_failure_reset_move(attack_dir: &Path) -> CoreResult<usize> {
    let raw = match read_regular_file(&attack_dir.join("preconditions.json")) {
        Ok(raw) => raw,
        Err(CoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(0);
        }
        Err(err) => return Err(err),
    };
    Ok(parse_preconditions_bytes(&raw)?
        .records
        .values()
        .filter_map(|record| record.failed_after_move)
        .max()
        .unwrap_or(0))
}

const CONSTRUCTIVE_STRATEGY: &str = "make-the-proof-constructive";

// A required no dominates unknown, regardless of the order in the document.
fn derive_verdict(answers: impl Iterator<Item = Verdict>) -> Verdict {
    answers.fold(Verdict::Yes, |prior, answer| match (prior, answer) {
        (Verdict::No, _) | (_, Verdict::No) => Verdict::No,
        (Verdict::Unknown, _) | (_, Verdict::Unknown) => Verdict::Unknown,
        _ => Verdict::Yes,
    })
}

fn validate_record(
    strategy: &CatalogueStrategy,
    record: &PreconditionRecord,
    problem: &Value,
) -> CoreResult<()> {
    let name = strategy.name;
    if let Some(key) = record.metadata.keys().find(|k| *k != "name") {
        return Err(CoreError::Validation(format!(
            "{name} unknown precondition key '{key}'"
        )));
    }
    let answers = record
        .answers
        .as_ref()
        .ok_or_else(|| CoreError::Validation(format!("{name} missing answers")))?;
    let mut required = Vec::new();
    for answer in answers {
        let number = answer.question;
        let question = strategy
            .questions
            .iter()
            .find(|q| q.number == number)
            .ok_or_else(|| CoreError::Validation(format!("{name} unknown question {number}")))?;
        let cites = &answer.cites;
        if resolve_problem_dotted_path(problem, cites).is_none() {
            return Err(CoreError::Validation(format!(
                "{name} question {number} cites missing problem.json field '{cites}'"
            )));
        }
        if let Some(expected) = &question.from_field
            && cites != expected
        {
            return Err(CoreError::Validation(format!(
                "{name} question {number} must cite '{expected}', got '{cites}'"
            )));
        }
        if question.required {
            required.push(answer.answer);
        }
    }
    if let Some(q) = strategy
        .questions
        .iter()
        .find(|q| !answers.iter().any(|a| a.question == q.number))
    {
        return Err(CoreError::Validation(format!(
            "{name} missing question {} ({})",
            q.number, q.text
        )));
    }
    let override_no = record.verdict == Verdict::No
        && (record.note.is_some() || record.failed_after_move.is_some());
    if !override_no && derive_verdict(required.into_iter()) != record.verdict {
        return Err(CoreError::Validation(format!(
            "{name} verdict contradicts its required answers"
        )));
    }
    Ok(())
}

fn validate_scan(
    preconditions: &Preconditions,
    catalogue: &BTreeMap<String, CatalogueStrategy>,
    problem: &Value,
) -> CoreResult<()> {
    let full = preconditions.encoding == PreconditionsEncoding::StrategyMap
        || preconditions
            .records
            .iter()
            .any(|(name, record)| catalogue.contains_key(name) && record.answers.is_some());
    validate_problem_document(problem, full)?;
    if full {
        for (name, record) in &preconditions.records {
            let strategy = catalogue.get(name).ok_or_else(|| {
                CoreError::Validation(format!("unknown strategy '{name}' in preconditions.json"))
            })?;
            validate_record(strategy, record, problem)?;
        }
        if let Some(missing) = catalogue
            .keys()
            .find(|name| !preconditions.records.contains_key(*name))
        {
            return Err(CoreError::Validation(format!(
                "preconditions.json missing strategy '{missing}'"
            )));
        }
    }
    Ok(())
}

// Question 1 governs entry. Once the walk moves the mode to construction,
// its other required answers govern continuation under the original binding.
fn resolve_constructive_entry(
    dir: &Path,
    problem: &Value,
    strategy: &CatalogueStrategy,
    record: &PreconditionRecord,
) -> CoreResult<Option<(Verdict, Value)>> {
    const ENTRY_MODES: &[&str] = &["existence", "computation", "undecided"];
    if record.failed_after_move.is_some() {
        return Ok(None);
    }
    let mode = problem["quadruple"]["mode"].as_str().unwrap_or_default();
    let claim_digest = compute_canonical_digest(&json!({
        "claim": problem["claim"], "statement": problem["quadruple"]["statement"]
    }))?;
    if ENTRY_MODES.contains(&mode) && record.verdict != Verdict::No {
        return Ok(Some((
            record.verdict,
            json!({"schema_version":1,"claim_digest":claim_digest,"mode":mode}),
        )));
    }
    if mode != "construction" || record.answers.is_none() {
        return Ok(None);
    }
    let previous = match read_strict_json_file(&dir.join("openings.json")) {
        Ok(doc) => doc,
        Err(CoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    let entry = &previous["strategy_entries"][strategy.name];
    if !entry.as_object().is_some_and(|obj| obj.len() == 3)
        || entry["schema_version"].as_u64() != Some(1)
        || entry["claim_digest"] != claim_digest
        || !entry["mode"]
            .as_str()
            .is_some_and(|m| ENTRY_MODES.contains(&m))
        || !read_journal_lines(dir)?
            .last()
            .is_some_and(|row| row["strategy"] == strategy.name)
    {
        return Ok(None);
    }
    let remaining = record.answers.iter().flatten().filter(|a| {
        a.question != 1
            && strategy
                .questions
                .iter()
                .any(|q| q.number == a.question && q.required)
    });
    let verdict = derive_verdict(remaining.map(|a| a.answer));
    Ok((verdict != Verdict::No).then(|| (verdict, entry.clone())))
}

fn parse_string_list<'a>(value: &'a Value, field: &str) -> CoreResult<Vec<&'a str>> {
    let invalid = || CoreError::Validation(format!("{field} must be an array of nonempty strings"));
    value
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(invalid)
        })
        .collect()
}

pub(super) fn canonical_problem_digest(problem: &Value) -> CoreResult<String> {
    let ascii = format_canonical_json(problem)?.replace('\u{7f}', "\\u007f");
    Ok(compute_sha256_hex(ascii.as_bytes()))
}

fn build_openings(dir: &Path, preconditions: &Preconditions) -> CoreResult<Value> {
    let raw = read_regular_file(&dir.join("problem.json"))?;
    let problem = parse_document(&raw, "problem.json")?;
    let catalogue = load_bundled_catalogue()?;
    validate_scan(preconditions, catalogue, &problem)?;

    // Python bound problem documents as sorted compact ASCII JSON. Native
    // array plans bind the bytes on disk, including the final newline.
    let digest = match preconditions.encoding {
        PreconditionsEncoding::StrategyMap => canonical_problem_digest(&problem)?,
        PreconditionsEncoding::NamedStrategyArray => compute_sha256_hex(&raw),
    };
    let mut doc = json!({"generated_from":"preconditions.json", "problem_digest":digest});
    let mut rows = Vec::new();
    for (name, record) in &preconditions.records {
        let builtin = catalogue.get(name);
        let verdict = if let Some(strategy) = builtin.filter(|s| s.name == CONSTRUCTIVE_STRATEGY) {
            let Some((eligible, entry)) =
                resolve_constructive_entry(dir, &problem, strategy, record)?
            else {
                continue;
            };
            doc["strategy_entries"][name] = entry;
            eligible
        } else {
            record.verdict
        };
        if verdict == Verdict::No {
            continue;
        }
        let mut row = if let Some(strategy) = builtin {
            json!({"component":strategy.component,"entries":strategy.entries,"costs":strategy.costs})
        } else {
            let meta = &record.metadata;
            let entries = meta
                .get("entries")
                .ok_or_else(|| CoreError::Validation(format!("{name} missing entries")))?;
            if parse_string_list(entries, "entries")?.is_empty() {
                return Err(CoreError::Validation(format!(
                    "{name} requires nonempty entries"
                )));
            }
            let costs = meta
                .get("costs")
                .map(|v| parse_string_list(v, "costs"))
                .transpose()?
                .unwrap_or_default();
            let component = if meta.contains_key("component") {
                require_str(meta, "component")?
            } else {
                "custom"
            };
            json!({"entries":entries,"costs":costs,"component":component})
        };
        row["name"] = json!(name);
        row["strategy"] = json!(name);
        row["verdict"] = json!(verdict);
        rows.push((verdict == Verdict::Unknown, name, row));
    }
    rows.sort_by_key(|&(unknown, name, _)| (unknown, name));
    doc["openings"] = Value::Array(
        rows.into_iter()
            .enumerate()
            .map(|(index, (_, _, mut row))| {
                row["rank"] = json!(index + 1);
                row
            })
            .collect(),
    );
    Ok(doc)
}

/// Validate the current problem and scan before replacing openings.json.
pub fn plan_openings_for_attack(attack_dir: &Path) -> CoreResult<Value> {
    let raw = read_regular_file(&attack_dir.join("preconditions.json"))?;
    let plan = build_openings(attack_dir, &parse_preconditions_bytes(&raw)?)?;
    write_canonical_file(&attack_dir.join("openings.json"), &plan, false)?;
    Ok(plan)
}

fn read_opening_costs(doc: &Value) -> CoreResult<BTreeMap<&str, Vec<&str>>> {
    let rows = doc["openings"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("openings.json missing 'openings' array".into()))?;
    let catalogue = load_bundled_catalogue()?;
    let mut costs = BTreeMap::new();
    for row in rows {
        let meta = require_obj(row, "openings.json row")?;
        let key = if meta.contains_key("strategy") {
            "strategy"
        } else {
            "name"
        };
        let name = require_str(meta, key)?;
        if !is_valid_strategy_name(name)
            || meta.get("name").is_some_and(|v| v != name)
            || row[key] != name
        {
            return Err(CoreError::Validation(
                "inconsistent opening name and strategy".into(),
            ));
        }
        let builtin = catalogue.get(name);
        let mut declared = if let Some(list) = meta.get("costs") {
            parse_string_list(list, "costs")?
        } else {
            builtin
                .into_iter()
                .flat_map(|s| &s.costs)
                .map(String::as_str)
                .collect()
        };
        if let Some(strategy) = builtin {
            declared.retain(|cost| strategy.costs.iter().any(|v| v == cost));
        }
        if costs.insert(name, declared).is_some() {
            return Err(CoreError::Validation(format!(
                "duplicate strategy '{name}' in openings.json"
            )));
        }
    }
    Ok(costs)
}

/// Check the ranking against the admitted openings and return the ordered names.
pub fn validate_ranking_for_attack(attack_dir: &Path) -> CoreResult<Value> {
    let problem = read_strict_json_file(&attack_dir.join("problem.json"))?;
    let openings = read_strict_json_file(&attack_dir.join("openings.json"))?;
    let ranking = read_strict_json_file(&attack_dir.join("ranking.json"))?;
    let mut remaining = read_opening_costs(&openings)?;
    let order = ranking["order"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("ranking.json missing 'order' array".into()))?;
    let catalogue = load_bundled_catalogue()?;
    let mut names = Vec::with_capacity(order.len());
    for row in order {
        let record = require_obj(row, "ranking.order[]")?;
        let name = row["strategy"]
            .as_str()
            .ok_or_else(|| CoreError::Validation("missing ranking strategy".into()))?;
        let costs = remaining.remove(name).ok_or_else(|| {
            CoreError::Validation(format!(
                "ranking.json has duplicate or unadmitted strategy '{name}'"
            ))
        })?;
        if catalogue.contains_key(name) || record.contains_key("reason") {
            require_str(record, "reason").map_err(|_| {
                CoreError::Validation(format!("ranking entry '{name}' requires a nonempty reason"))
            })?;
        }
        let cites = parse_string_list(&row["cites"], "ranking cites")?;
        if cites.is_empty() {
            return Err(CoreError::Validation(format!(
                "ranking entry '{name}' requires citations"
            )));
        }
        for cite in cites {
            let valid = match cite.strip_prefix("cost:") {
                Some(cost) => costs.contains(&cost),
                // Legacy synthetic strategies cite the old skeleton size field.
                None if cite == "shape.size"
                    && !catalogue.contains_key(name)
                    && problem["quadruple"]["stage"] == "" =>
                {
                    true
                }
                None => resolve_problem_dotted_path(&problem, cite).is_some(),
            };
            if !valid {
                return Err(CoreError::Validation(format!(
                    "ranking entry '{name}' has invalid citation '{cite}'"
                )));
            }
        }
        names.push(name);
    }
    if let Some(missing) = remaining.keys().next() {
        return Err(CoreError::Validation(format!(
            "ranking.json missing opening '{missing}'"
        )));
    }
    Ok(json!({"slug":get_attack_slug(attack_dir)?, "valid":true, "order":names}))
}

pub(super) fn get_attack_slug(dir: &Path) -> CoreResult<&str> {
    dir.file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| CoreError::Validation("missing attack slug".into()))
}

/// Stamp a failed strategy in its original encoding and regenerate the plan.
pub fn record_strategy_failure(
    attack_dir: &Path,
    strategy: &str,
    note: &str,
    journal_len: usize,
) -> CoreResult<Value> {
    if note.trim().is_empty() {
        return Err(CoreError::Validation(
            "strategy failure requires a nonempty note".into(),
        ));
    }
    let slug = get_attack_slug(attack_dir)?;
    let terminal = || {
        CoreError::Validation(format!(
            "attack_finished_or_inventoried: cannot mark a strategy failed for '{slug}'"
        ))
    };
    for marker in [
        "units/INVENTORY.md",
        "STALL_INVENTORY.md",
        "units/FINISHED.json",
    ] {
        if read_confined_regular_file(attack_dir, marker)?.is_some() {
            return Err(terminal());
        }
    }
    let path = attack_dir.join("preconditions.json");
    let raw = read_regular_file(&path)?;
    let doc = parse_document(&raw, "preconditions.json")?;
    if doc["finished"] == true
        || doc["terminal"] == true
        || ["status", "state"].iter().any(|key| {
            matches!(
                doc[*key].as_str(),
                Some(
                    "finished" | "terminal" | "inventoried" | "cashed-out" | "solved-in-literature"
                )
            )
        })
    {
        return Err(terminal());
    }
    // Historical failure records can lack the verdict required by the current schema.
    let records = doc.get("strategies").unwrap_or(&doc);
    let target = match records {
        Value::Array(rows) => rows.iter().find(|row| row["name"] == strategy),
        _ => records.get(strategy),
    };
    if target
        .is_some_and(|row| row["verdict"] == "failed" || row.get("failed_after_move").is_some())
    {
        return Err(CoreError::Validation(format!(
            "strategy_already_failed: '{strategy}' already has a failure record"
        )));
    }
    let mut preconditions = parse_preconditions_value(doc)?;
    let record = preconditions.records.get_mut(strategy).ok_or_else(|| {
        CoreError::Validation(format!(
            "strategy '{strategy}' not found in preconditions.json"
        ))
    })?;
    record.verdict = Verdict::No;
    record.note = Some(note.to_owned());
    record.failed_after_move = Some(journal_len);

    // Validate both documents before replacing either. Restore the exact old
    // bytes if publication of the derived file fails.
    let plan = build_openings(attack_dir, &preconditions)?;
    write_canonical_file(&path, &preconditions.encode_document()?, true)?;
    if let Err(err) = write_canonical_file(&attack_dir.join("openings.json"), &plan, false) {
        write_atomic_bytes(&path, &raw, true)?;
        return Err(err);
    }
    Ok(json!({"slug":slug,"strategy":strategy,"failed_after_move":journal_len}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_atomic::write_atomic_bytes;
    use std::fs;
    use tempfile::tempdir;

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    const BARRIER: &str = "prove-the-barrier-first";
    const CONSTRUCTIVE: &str = "make-the-proof-constructive";

    fn build_problem() -> Value {
        let mut problem = json!({
            "claim": "∀ n", "quadruple": {"statement":"P(n)", "stage":"attack", "direction":"true", "mode":"existence"},
            "known": [], "shape": {}
        });
        for &key in super::super::catalogue::CANONICAL_SHAPE_KEYS {
            problem["shape"][key] = json!("unknown");
        }
        problem
    }

    fn build_scan() -> CoreResult<Value> {
        let mut scan = json!({});
        for strategy in load_bundled_catalogue()?.values() {
            let answers: Vec<_> = strategy.questions.iter().map(|question| json!({
                "question": question.number, "answer": if question.required {"yes"} else {"no"},
                "cites": question.from_field,
            })).collect();
            scan[strategy.name] = json!({"answers": answers, "verdict": "yes"});
        }
        Ok(scan)
    }

    fn build_array(scan: &Value) -> Value {
        let mut rows = Vec::new();
        for (name, record) in scan.as_object().into_iter().flatten().rev() {
            let mut row = record.clone();
            row["name"] = json!(name);
            rows.push(row);
        }
        json!({"strategies": rows})
    }

    fn write_fixture(dir: &Path, file: &str, value: &Value) -> CoreResult<()> {
        write_atomic_bytes(&dir.join(file), value.to_string().as_bytes(), true)
    }

    #[test]
    fn reject_non_object_answers_and_non_string_verdicts() {
        for raw in [
            r#"{"a":{"verdict":"yes","answers":[[1,"yes","claim"]]}}"#,
            r#"{"a":{"verdict":{"yes":null}}}"#,
            r#"{"a":{"verdict":"yes","answers":[{"question":1,"answer":{"yes":null},"cites":"claim"}]}}"#,
        ] {
            assert!(parse_preconditions_bytes(raw.as_bytes()).is_err(), "{raw}");
        }
    }

    #[test]
    fn reject_ambiguous_or_malformed_preconditions() {
        for raw in [
            r#"{"a":{"verdict":"yes"},"a":{"verdict":"no"}}"#,
            r#"{"a":{"verdict":"yes","verdict":"no"}}"#,
            r#"{"strategies":[{"name":"a","verdict":"yes"},{"name":"a","verdict":"no"}]}"#,
            r#"{"strategies":[],"a":{"verdict":"yes"}}"#,
            r#"{"strategies":{"verdict":"yes"}}"#,
            r#"{"strategies":[{"name":" ", "verdict":"no"}]}"#,
            r#"{"strategies":[{"name":"../outside","verdict":"yes","entries":["e"]}]}"#,
            r#"{"strategies":[{"name":"a","strategy":"b","verdict":"yes","entries":["e"]}]}"#,
            r#"{"a":{"name":"b","verdict":"yes"}}"#,
            r#"{"a":{"verdict":"maybe"}}"#,
            r#"{"a":{"verdict":"no","note":" "}}"#,
            r#"{"a":{"verdict":"no","failed_after_move":-1}}"#,
            r#"{"a":{"verdict":"yes","failed_after_move":1}}"#,
            r#"{"a":{"verdict":"yes","answers":null}}"#,
            r#"{"a":{"verdict":"yes","answers":[{"question":0,"answer":"yes","cites":"claim"}]}}"#,
            r#"{"a":{"verdict":"yes","answers":[{"question":1,"answer":"maybe","cites":"claim"}]}}"#,
            r#"{"a":{"verdict":"yes","answers":[{"question":1,"answer":"yes","cites":[]}]}}"#,
            r#"{"a":{"verdict":"yes","answers":[{"question":1,"answer":"yes"}]}}"#,
            r#"{"a":{"verdict":"yes","answers":[{"question":1,"answer":"yes","cites":"claim","cites":"known"}]}}"#,
        ] {
            assert!(parse_preconditions_bytes(raw.as_bytes()).is_err(), "{raw}");
        }
    }

    #[test]
    fn map_and_array_produce_equivalent_openings_without_study() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        let problem = build_problem();
        write_fixture(dir, "problem.json", &problem)?;
        let mut scan = build_scan()?;
        let negative = "attack-the-negative-side";
        scan[negative]["answers"][0]["answer"] = json!("unknown");
        scan[negative]["verdict"] = json!("unknown");
        scan[BARRIER]["answers"][0]["answer"] = json!("unknown");
        scan[BARRIER]["answers"][1]["answer"] = json!("no");
        scan[BARRIER]["verdict"] = json!("no");
        scan["ladder-the-parameter"]["verdict"] = json!("no");
        scan["ladder-the-parameter"]["note"] = json!("retired by review");
        write_fixture(dir, "preconditions.json", &scan)?;
        let plan = plan_openings_for_attack(dir)?;
        assert_eq!(plan["generated_from"], "preconditions.json");
        assert_eq!(
            plan["problem_digest"],
            "096d3dbfc6b5d54cb3e6117bdf27122d73435a3ccfa8eef5e545b217b1cf0cf2"
        );
        let rows = plan["openings"].as_array().ok_or("missing openings")?;
        assert_eq!(rows.len(), 13);
        assert_eq!(rows[0]["name"], "decompose-and-parallelise");
        assert_eq!(rows[0]["verdict"], "yes");
        assert_eq!(rows[0]["component"], "organisation");
        assert_eq!(
            rows[0]["entries"][0],
            "split-into-components-with-explicit-interfaces"
        );
        assert_eq!(rows[0]["costs"][0], "bound_quality");
        assert_eq!(rows[12]["strategy"], negative);
        assert_eq!(rows[12]["verdict"], "unknown");
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row["name"], row["strategy"]);
            assert_eq!(row["rank"], index + 1);
            assert_ne!(row["strategy"], BARRIER);
            assert_ne!(row["strategy"], "ladder-the-parameter");
        }
        fs::create_dir(dir.join("study"))?;
        fs::write(dir.join("study/problem.md"), "")?;
        write_fixture(dir, "preconditions.json", &build_array(&scan))?;
        let array_plan = plan_openings_for_attack(dir)?;
        assert_eq!(array_plan["openings"], plan["openings"]);
        assert_eq!(
            array_plan["problem_digest"],
            compute_sha256_hex(problem.to_string().as_bytes())
        );
        assert_eq!(
            read_strict_json_file(&dir.join("openings.json"))?,
            array_plan
        );
        Ok(())
    }

    #[test]
    fn reject_incomplete_or_inconsistent_scans_before_writing() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        let scan = build_scan()?;
        let problem = build_problem();
        write_fixture(dir, "problem.json", &problem)?;
        write_fixture(dir, "preconditions.json", &scan)?;
        plan_openings_for_attack(dir)?;
        let original = fs::read(dir.join("openings.json"))?;
        let check = |bad: &Value, detail: &str| -> TestResult {
            for doc in [bad.clone(), build_array(bad)] {
                write_fixture(dir, "preconditions.json", &doc)?;
                let error = plan_openings_for_attack(dir)
                    .err()
                    .ok_or("plan accepted invalid preconditions")?
                    .to_string();
                assert!(error.contains(detail), "{detail} missing from {error}");
                assert_eq!(fs::read(dir.join("openings.json"))?, original);
            }
            Ok(())
        };
        let mut missing = scan.clone();
        missing
            .as_object_mut()
            .ok_or("invalid scan")?
            .remove(BARRIER);
        check(&missing, BARRIER)?;
        let mut extra = scan.clone();
        extra["invented"] = json!({"verdict":"yes"});
        check(&extra, "invented")?;
        let mut missing_answers = scan.clone();
        missing_answers[BARRIER]
            .as_object_mut()
            .ok_or("record")?
            .remove("answers");
        check(&missing_answers, BARRIER)?;
        for index in [0, 4] {
            let mut bad = scan.clone();
            bad[BARRIER]["answers"]
                .as_array_mut()
                .ok_or("answers")?
                .remove(index);
            check(&bad, &format!("question {}", index + 1))?;
        }
        for (field, value, detail) in [
            ("question", json!(2), "question 2"),
            ("question", json!(11), "question 11"),
            ("cites", json!("shape.scale"), "shape.scale"),
            ("cites", json!("shape.objects"), "shape.known_bounds"),
            ("answer", json!("unknown"), BARRIER),
        ] {
            let mut bad = scan.clone();
            bad[BARRIER]["answers"][0][field] = value;
            check(&bad, detail)?;
        }
        // Optional answers are all no, and cannot justify a recorded no.
        let mut bad = scan.clone();
        bad[BARRIER]["verdict"] = json!("no");
        check(&bad, BARRIER)?;
        let mut incomplete = problem;
        incomplete["quadruple"]["stage"] = json!("");
        write_fixture(dir, "problem.json", &incomplete)?;
        check(&scan, "stage")?;
        Ok(())
    }

    #[test]
    fn repeat_failure_cannot_reopen_a_mandatory_stall() -> TestResult {
        let root = tempdir()?;
        let dir = root.path().join("demo");
        fs::create_dir(&dir)?;
        write_fixture(&dir, "problem.json", &build_problem())?;
        write_fixture(&dir, "preconditions.json", &build_scan()?)?;
        let path = dir.join("journal.jsonl");
        let mut journal = String::new();
        for n in 1..=4 {
            journal.push_str(&json!({"move":n, "pass":1, "failure_signal_fired":true}).to_string());
            journal.push('\n');
            fs::write(&path, &journal)?;
            if n == 1 {
                super::super::fail_strategy(root.path(), "demo", BARRIER, "first failure")?;
            }
        }
        let budget = || super::super::compute_attack_budget(root.path(), "demo");
        let before = budget()?;
        assert_eq!(before["consecutive_failures"], 3);
        assert_eq!(before["cashout_due"], true);
        let old_scan = fs::read(dir.join("preconditions.json"))?;
        let old_plan = fs::read(dir.join("openings.json"))?;
        let result = super::super::fail_strategy(root.path(), "demo", BARRIER, "again");
        assert!(
            matches!(result, Err(CoreError::Validation(s)) if s.starts_with("strategy_already_failed:"))
        );
        assert_eq!(budget()?, before);
        assert_eq!(extract_latest_failure_reset_move(&dir)?, 1);
        assert_eq!(fs::read(dir.join("preconditions.json"))?, old_scan);
        assert_eq!(fs::read(dir.join("openings.json"))?, old_plan);
        Ok(())
    }

    #[test]
    fn reject_failed_verdict_and_historical_stamp_before_replanning() -> TestResult {
        let temp = tempdir()?;
        for doc in [
            json!({"a":{"verdict":"failed"}}),
            json!({"strategies":[{"name":"a","failed_after_move":1}]}),
        ] {
            write_fixture(temp.path(), "preconditions.json", &doc)?;
            let result = record_strategy_failure(temp.path(), "a", "again", 4);
            assert!(
                matches!(result, Err(CoreError::Validation(s)) if s.starts_with("strategy_already_failed:"))
            );
            assert_eq!(
                read_strict_json_file(&temp.path().join("preconditions.json"))?,
                doc
            );
        }
        Ok(())
    }

    #[test]
    fn reject_failure_after_inventory_or_finish_without_writes() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        fs::create_dir(dir.join("units"))?;
        write_fixture(dir, "problem.json", &build_problem())?;
        write_fixture(dir, "preconditions.json", &build_scan()?)?;
        let original = fs::read(dir.join("preconditions.json"))?;
        for marker in [
            "STALL_INVENTORY.md",
            "units/INVENTORY.md",
            "units/FINISHED.json",
        ] {
            fs::write(dir.join(marker), b"{}")?;
            let result = record_strategy_failure(dir, BARRIER, "too late", 4);
            assert!(
                matches!(result, Err(CoreError::Validation(s)) if s.starts_with("attack_finished_or_inventoried:")),
                "{marker}"
            );
            assert_eq!(fs::read(dir.join("preconditions.json"))?, original);
            assert!(!dir.join("openings.json").exists());
            fs::remove_file(dir.join(marker))?;
        }
        let doc = json!({"status":"finished","strategies":[{"name":"a","verdict":"yes"}]});
        write_fixture(dir, "preconditions.json", &doc)?;
        let result = record_strategy_failure(dir, "a", "too late", 4);
        assert!(
            matches!(result, Err(CoreError::Validation(s)) if s.starts_with("attack_finished_or_inventoried:"))
        );
        Ok(())
    }

    #[test]
    fn preserve_encoding_answers_order_and_failure_window_on_replan() -> TestResult {
        let scan = build_scan()?;
        for original in [scan.clone(), build_array(&scan)] {
            let temp = tempdir()?;
            let dir = temp.path();
            assert_eq!(extract_latest_failure_reset_move(dir)?, 0);
            write_fixture(dir, "problem.json", &build_problem())?;
            write_fixture(dir, "preconditions.json", &original)?;
            plan_openings_for_attack(dir)?;
            let result = record_strategy_failure(dir, BARRIER, "no obstruction", 4)?;
            assert_eq!(result["strategy"], BARRIER);
            assert_eq!(result["failed_after_move"], 4);
            let mut failed = scan.clone();
            failed[BARRIER]["verdict"] = json!("no");
            failed[BARRIER]["note"] = json!("no obstruction");
            failed[BARRIER]["failed_after_move"] = json!(4);
            let stored = read_strict_json_file(&dir.join("preconditions.json"))?;
            assert_eq!(
                stored,
                if original.get("strategies").is_some() {
                    build_array(&failed)
                } else {
                    failed
                }
            );
            let replanned = read_strict_json_file(&dir.join("openings.json"))?;
            assert_eq!(replanned, plan_openings_for_attack(dir)?);
            let rows = replanned["openings"].as_array().ok_or("openings")?;
            assert_eq!(rows.len(), 14);
            assert!(!rows.iter().any(|row| row["name"] == BARRIER));
            record_strategy_failure(dir, "ladder-the-parameter", "no gap", 7)?;
            assert_eq!(extract_latest_failure_reset_move(dir)?, 7);
            assert!(record_strategy_failure(dir, "missing", "no", 9).is_err());
            assert!(record_strategy_failure(dir, CONSTRUCTIVE, "  ", 9).is_err());
            assert_eq!(extract_latest_failure_reset_move(dir)?, 7);
        }
        Ok(())
    }

    #[test]
    fn restore_original_preconditions_if_openings_publication_fails() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        let original =
            r#"{ "strategies": [ {"name":"alpha-yes", "entries":["e1"], "verdict":"yes"} ] }"#;
        write_fixture(dir, "problem.json", &build_problem())?;
        fs::write(dir.join("preconditions.json"), original)?;
        fs::create_dir(dir.join("openings.json"))?;
        assert!(record_strategy_failure(dir, "alpha-yes", "failed", 2).is_err());
        assert_eq!(
            fs::read_to_string(dir.join("preconditions.json"))?,
            original
        );
        assert!(dir.join("openings.json").is_dir());
        Ok(())
    }

    #[test]
    fn keep_native_failures_without_notes_even_if_all_required_answers_are_yes() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        let mut scan = build_scan()?;
        scan[BARRIER]["verdict"] = json!("no");
        scan[BARRIER]["failed_after_move"] = json!(0);
        write_fixture(dir, "problem.json", &build_problem())?;
        write_fixture(dir, "preconditions.json", &build_array(&scan))?;
        let plan = plan_openings_for_attack(dir)?;
        let rows = plan["openings"].as_array().ok_or("openings")?;
        assert_eq!(rows.len(), 14);
        assert!(!rows.iter().any(|r| r["name"] == BARRIER));
        Ok(())
    }

    #[test]
    fn reject_failure_without_mutating_either_file_if_replan_is_invalid() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        let mut scan = build_scan()?;
        scan[CONSTRUCTIVE]["answers"][0]["cites"] = json!("shape.scale");
        write_fixture(dir, "problem.json", &build_problem())?;
        write_fixture(dir, "preconditions.json", &scan)?;
        write_fixture(dir, "openings.json", &json!({"openings":[]}))?;
        assert!(record_strategy_failure(dir, BARRIER, "failed", 8).is_err());
        assert_eq!(
            fs::read_to_string(dir.join("preconditions.json"))?,
            scan.to_string()
        );
        assert_eq!(
            fs::read_to_string(dir.join("openings.json"))?,
            r#"{"openings":[]}"#
        );
        Ok(())
    }

    #[test]
    fn preserve_constructive_entry_only_during_the_same_active_walk() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        let mut problem = build_problem();
        let mut scan = build_scan()?;
        write_fixture(dir, "problem.json", &problem)?;
        write_fixture(dir, "preconditions.json", &scan)?;
        let first = plan_openings_for_attack(dir)?;
        let entry = &first["strategy_entries"][CONSTRUCTIVE];
        assert_eq!(
            entry,
            &json!({"schema_version":1,"mode":"existence",
            "claim_digest":"9515c4585890c536d76856d8a979b56ac85d13adbe38d1ca3a9d442aa1005605"})
        );
        problem["quadruple"]["mode"] = json!("construction");
        scan[CONSTRUCTIVE]["answers"][0]["answer"] = json!("no");
        scan[CONSTRUCTIVE]["answers"][6]["answer"] = json!("unknown");
        scan[CONSTRUCTIVE]["verdict"] = json!("no");
        write_fixture(dir, "problem.json", &problem)?;
        write_fixture(dir, "preconditions.json", &scan)?;
        let journal = "{\"move\":1,\"strategy\":\"make-the-proof-constructive\",\"failure_signal_fired\":true}\r\n";
        fs::write(dir.join("journal.jsonl"), journal)?;
        let continued = plan_openings_for_attack(dir)?;
        assert_eq!(&continued["strategy_entries"][CONSTRUCTIVE], entry);
        let rows = continued["openings"].as_array().ok_or("openings")?;
        assert!(
            rows.iter()
                .any(|r| r["strategy"] == CONSTRUCTIVE && r["verdict"] == "unknown")
        );
        assert_eq!(fs::read_to_string(dir.join("journal.jsonl"))?, journal);
        let check_closed = || -> TestResult {
            let plan = plan_openings_for_attack(dir)?;
            assert!(plan.get("strategy_entries").is_none());
            assert!(
                !plan["openings"]
                    .as_array()
                    .ok_or("openings")?
                    .iter()
                    .any(|r| r["strategy"] == CONSTRUCTIVE)
            );
            Ok(())
        };
        for pointer in ["/claim", "/quadruple/statement", "/quadruple/mode"] {
            let mut changed = problem.clone();
            *changed.pointer_mut(pointer).ok_or("problem field")? = json!("certificate");
            write_fixture(dir, "problem.json", &changed)?;
            write_fixture(dir, "openings.json", &first)?;
            check_closed()?;
        }
        write_fixture(dir, "problem.json", &problem)?;
        check_closed()?;
        write_fixture(dir, "openings.json", &first)?;
        fs::write(
            dir.join("journal.jsonl"),
            format!("{journal}{{\"move\":2,\"strategy\":\"other\"}}"),
        )?;
        check_closed()?;
        fs::write(dir.join("journal.jsonl"), journal)?;
        write_fixture(dir, "openings.json", &first)?;
        record_strategy_failure(dir, CONSTRUCTIVE, "no seed", 1)?;
        check_closed()?;
        Ok(())
    }

    #[test]
    fn validate_rank_against_builtins_and_both_opening_name_formats() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        write_fixture(dir, "problem.json", &build_problem())?;
        let builtin = json!({"strategy": BARRIER, "costs":["axioms","invented"]});
        let custom = json!({"name":"alpha-yes", "costs":["custom"]});
        let row = json!({"strategy":BARRIER,"cites":["shape.known_bounds","cost:axioms"],"reason":"test ceiling"});
        let legacy = json!({"strategy":"alpha-yes","cites":["cost:custom"]});
        let rank = |order: Value| -> CoreResult<Value> {
            write_fixture(dir, "ranking.json", &json!({"order":order}))?;
            validate_ranking_for_attack(dir)
        };
        write_fixture(dir, "openings.json", &json!({"openings":[builtin, custom]}))?;
        assert_eq!(
            rank(json!([legacy, row]))?["order"],
            json!(["alpha-yes", BARRIER])
        );
        for order in [
            json!([legacy]),
            json!([row, row]),
            json!([legacy, row, legacy]),
            json!([legacy,{"strategy":"extra","cites":["claim"]}]),
            json!([legacy,{"strategy":BARRIER,"cites":["claim"]}]),
        ] {
            assert!(rank(order).is_err());
        }
        for reason in [json!(null), json!(3), json!(" ")] {
            for index in 0..2 {
                let mut bad = json!([legacy, row]);
                bad[index]["reason"] = reason.clone();
                assert!(rank(bad).is_err());
            }
        }
        for cites in [
            json!([]),
            json!(["shape.scale"]),
            json!(["claim", 1]),
            json!(["cost:invented"]),
            json!(["cost:"]),
            json!([" "]),
        ] {
            let mut bad = row.clone();
            bad["cites"] = cites;
            assert!(rank(json!([legacy, bad])).is_err());
        }
        for openings in [
            json!([builtin, custom, custom]),
            json!([builtin, {"name":"alpha-yes","strategy":"other","costs":["custom"]}]),
        ] {
            write_fixture(dir, "openings.json", &json!({"openings":openings}))?;
            assert!(rank(json!([legacy, row])).is_err());
        }
        Ok(())
    }

    #[test]
    fn plan_rank_and_fail_legacy_custom_strategies() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        let mut problem = build_problem();
        problem["shape"] = json!({"size":"finite"});
        write_fixture(dir, "problem.json", &problem)?;
        let scan = json!({"strategies":[
            {"name":"zeta-unknown","verdict":"unknown","entries":["e1"]},
            {"name":"alpha-yes","verdict":"yes","entries":["e1"],"costs":["bound_quality"]},
            {"name":"skip-no","verdict":"no","entries":["e1"],"failed_after_move":2}
        ]});
        write_fixture(dir, "preconditions.json", &scan)?;
        let plan = plan_openings_for_attack(dir)?;
        assert_eq!(plan["openings"][0]["strategy"], "alpha-yes");
        assert_eq!(plan["openings"][0]["entries"], json!(["e1"]));
        assert_eq!(plan["openings"][1]["name"], "zeta-unknown");
        assert_eq!(plan["openings"][1]["rank"], 2);
        write_fixture(
            dir,
            "ranking.json",
            &json!({"order":[
                {"strategy":"alpha-yes","cites":["shape.size","cost:bound_quality"]},
                {"strategy":"zeta-unknown","cites":["shape.size"]}
            ]}),
        )?;
        assert_eq!(validate_ranking_for_attack(dir)?["valid"], true);
        record_strategy_failure(dir, "alpha-yes", "counterexample", 5)?;
        assert_eq!(extract_latest_failure_reset_move(dir)?, 5);
        let replanned = read_strict_json_file(&dir.join("openings.json"))?;
        assert_eq!(replanned["openings"][0]["name"], "zeta-unknown");
        assert_eq!(replanned["openings"].as_array().map(Vec::len), Some(1));
        assert!(validate_ranking_for_attack(dir).is_err());
        Ok(())
    }

    #[test]
    fn allow_custom_strategy_on_a_legacy_native_skeleton() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        let mut problem = build_problem();
        problem["quadruple"] = json!({
            "statement": "∀ n", "stage": "", "mode": "undecided", "direction": "undecided"
        });
        problem["shape"] = json!({"size":"unknown"});
        write_fixture(dir, "problem.json", &problem)?;
        write_fixture(
            dir,
            "preconditions.json",
            &json!({
                "strategies":[{"name":"algebraic","verdict":"yes","entries":["e1"]}]
            }),
        )?;
        assert_eq!(
            plan_openings_for_attack(dir)?["openings"][0]["name"],
            "algebraic"
        );
        Ok(())
    }

    #[test]
    fn use_catalogue_metadata_for_legacy_builtin_without_answers() -> TestResult {
        let temp = tempdir()?;
        let dir = temp.path();
        write_fixture(dir, "problem.json", &build_problem())?;
        write_fixture(
            dir,
            "preconditions.json",
            &json!({"strategies":[
                {"name":BARRIER, "verdict":"yes", "component":"forged", "entries":["invented"], "costs":["unknown"]}
            ]}),
        )?;
        let plan = plan_openings_for_attack(dir)?;
        let row = &plan["openings"][0];
        assert_eq!(row["component"], "direction");
        assert_eq!(row["costs"][1], "axioms");
        assert_eq!(
            row["entries"][0],
            "axiomatise-the-method-and-build-a-near-miss"
        );
        Ok(())
    }
}
