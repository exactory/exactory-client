//! Policy v3 observations, scheduling and replayable controller operations.
//! Live reads produce event inputs. Reducers consume those inputs so later
//! changes to native files cannot rewrite a historical decision.
use super::*;
use reassessment::{read_list, read_text, require, validate_fields};

#[derive(Clone, Debug, Default)]
pub(super) struct PolicyState {
    pub intent: Option<Value>,
    pub pending: BTreeSet<String>,
    pub receipts: BTreeMap<String, Value>,
    pub stops: BTreeMap<String, bool>,
    pub diagnostics: Vec<Value>,
    pub priorities: Value,
    pub failures: BTreeMap<String, reassessment::FailureObservation>,
    pub ordinals: BTreeMap<String, u64>,
    pub studies: BTreeMap<String, Value>,
    pub history: Option<Value>,
    pub proofs: BTreeSet<String>,
    pub refresh: BTreeMap<String, Value>,
    pub checkpoint_policy: BTreeMap<String, u64>,
    pub valid_historical_dispositions: BTreeSet<usize>,
    pub ended_dispositions: BTreeMap<usize, String>,
    pub moves: BTreeMap<String, Value>,
    pub messages: BTreeSet<String>,
    pub assessments: Vec<reassessment::StoredAssessment>,
    pub runs: BTreeMap<String, Value>,
    pub interpretations: BTreeMap<String, Value>,
    pub imports: BTreeMap<String, Value>,
    pub proposals: BTreeMap<String, Value>,
    pub computations: BTreeMap<String, Value>,
    pub foundations: BTreeMap<String, Value>,
    pub selection: BTreeMap<String, String>,
}

pub(super) fn standalone_owner<'a>(state: &'a ControllerState, cp: &Value) -> Option<&'a Value> {
    state
        .nodes
        .get(cp["node_id"].as_str()?)
        .filter(|n| n["category"] == "standalone")
}

pub(super) fn standalone_acceptance(state: &ControllerState, acc: &Value) -> bool {
    acc["checkpoint_id"]
        .as_str()
        .and_then(|id| state.checkpoints.get(id))
        .and_then(|cp| standalone_owner(state, cp))
        .is_some()
}

pub(super) fn check_slug(state: &ControllerState, slug: &str) -> CoreResult<()> {
    require(
        !state.v3.imports.contains_key(slug),
        "adopted slug is reserved",
    )
}

pub(super) fn study_pins(p: &Value) -> CoreResult<Value> {
    let studies = &p["studies"];
    let mut pins = BTreeMap::new();
    for key in ["problem", "novelty"] {
        pins.insert(key, reassessment::read_digest(&studies[key])?);
    }
    for row in read_list(&studies["strategies"])? {
        let name = read_text(&row["method"])?;
        require(
            catalogue::is_valid_strategy_name(name)
                && pins
                    .insert(name, reassessment::read_digest(&row["digest"])?)
                    .is_none(),
            "duplicate or invalid strategy study",
        )?;
    }
    require(
        pins.len() > 2 && pins.contains_key(read_text(&p["method"])?),
        "missing method study",
    )?;
    Ok(json!(pins))
}

pub(super) fn verify_studies(root: &Path, p: &Value, capture: bool) -> CoreResult<Value> {
    let pins = study_pins(p)?;
    let slug = read_text(&p["slug"])?;
    validate_slug(slug)?;
    let mut supplied = BTreeMap::new();
    if let Some(inputs) = p.get("inputs") {
        for input in read_list(inputs)? {
            let path = read_text(&input["path"])?;
            let digest = reassessment::read_digest(&input["digest"])?;
            supplied.insert(digest, path);
        }
    }
    let blobs = root.join(".search/blobs");
    if capture {
        ensure_private_dir(&blobs)?;
    }
    for (name, pin) in require_obj(&pins, "study pins")? {
        let digest = read_text(pin)?;
        let mut paths = vec![format!("{slug}/study/{name}.md")];
        if name == "novelty" {
            paths.push(format!("{slug}/novelty.md"));
        }
        if let Some(path) = supplied.get(digest) {
            paths.push((*path).into());
        }
        let mut source = None;
        for path in paths {
            if let Some(raw) = analytical::read_optional_review_bytes(
                root,
                &path,
                digest,
                MAX_REVIEW_ARTIFACT_BYTES,
            )? {
                require(
                    !raw.iter().all(u8::is_ascii_whitespace),
                    "study content cannot be whitespace only",
                )?;
                source = Some(raw);
                break;
            }
        }
        let blob_path = blobs.join(digest);
        if blob_path
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_file() && meta.len() <= MAX_REVIEW_ARTIFACT_BYTES)
        {
            let raw = crate::fs_atomic::read_confined_regular_file(
                root,
                &format!(".search/blobs/{digest}"),
            )?
            .ok_or_else(|| CoreError::Validation("immutable study blob missing".into()))?;
            require(
                raw.len() as u64 <= MAX_REVIEW_ARTIFACT_BYTES
                    && !raw.iter().all(u8::is_ascii_whitespace)
                    && compute_sha256_hex(&raw) == digest,
                "immutable study blob mismatch",
            )?;
        } else if blob_path.symlink_metadata().is_ok() {
            return Err(CoreError::Validation(
                "immutable study blob exceeds size cap or is unsafe".into(),
            ));
        } else if capture && let Some(raw) = source {
            write_atomic_bytes(&blob_path, &raw, false)?;
        } else {
            return Err(CoreError::Validation(format!(
                "missing immutable {name} study for {slug}"
            )));
        }
    }
    Ok(pins)
}

fn count(v: &Value) -> u64 {
    v.as_u64().unwrap_or_default()
}

pub(super) fn admit_account(
    state: &mut ControllerState,
    p: &Value,
    mode: &str,
    approvals: &[String],
) -> CoreResult<String> {
    let binding = &p["account"];
    let explicit = binding["account_id"].as_str();
    let mut candidates = BTreeSet::new();
    let cid = compute_claim_identity(&p["claim"])?;
    for (id, node) in &state.nodes {
        let predecessor = p["equivalent_node_ids"]
            .as_array()
            .is_some_and(|a| a.contains(&json!(id)))
            || p["logical_parent"] == *id
            || p["equivalent_node_id"] == *id
            || p["logical_predecessors"]
                .as_array()
                .is_some_and(|rows| rows.contains(&json!(id)));
        if predecessor && p["relationship"] == "continuation" {
            require(
                explicit == node["account_id"].as_str(),
                "continuation requires predecessor account",
            )?;
        }
        if (p["category"] == "standalone") == (node["category"] == "standalone")
            && (compute_claim_identity(&node["claim"])? == cid
                || predecessor
                    && (p["relationship"] == "continuation"
                        || p["equivalent_node_id"] == *id
                        || p["equivalent_node_ids"]
                            .as_array()
                            .is_some_and(|a| a.contains(&json!(id)))))
        {
            let mut current = read_text(&node["account_id"])?;
            while let Some(next) = state.accounts[current]["successor_account_id"].as_str() {
                current = next;
            }
            candidates.insert(current.to_owned());
        }
    }
    if let Some(id) = explicit {
        let account = state
            .accounts
            .get(id)
            .ok_or_else(|| CoreError::Validation("unknown account".into()))?;
        require(
            account["successor_account_id"].is_null(),
            "account_superseded",
        )?;
        require(
            candidates.contains(id)
                || p["logical_parent"]
                    .as_str()
                    .and_then(|n| state.nodes.get(n))
                    .is_some_and(|n| {
                        n["account_id"] == id
                            && (n["category"] == "standalone") == (p["category"] == "standalone")
                    }),
            "unrelated account",
        )?;
        candidates.insert(id.into());
    }
    require(candidates.len() <= 1, "ambiguous account lineage")?;
    require(
        matches!(mode, "new" | "inherit" | "renew")
            && (mode == "new") == explicit.is_none()
            && (p["relationship"] != "continuation" || mode == "inherit"),
        "invalid account mode",
    )?;
    let current = candidates.pop_first();
    if mode == "renew" {
        require(
            p["equivalent_node_id"].is_null()
                && p["equivalent_node_ids"]
                    .as_array()
                    .is_none_or(Vec::is_empty),
            "equivalent copies cannot renew an account",
        )?;
    }
    if mode != "renew" {
        require(
            binding["basis_checkpoint_id"].is_null()
                && binding["basis_checkpoint_digest"].is_null()
                && binding["checkpoint_id"].is_null()
                && binding["checkpoint_digest"].is_null(),
            "unexpected renewal basis",
        )?;
        if let Some(id) = current {
            let old = &state.accounts[&id];
            require(
                ["max_moves", "max_runs"]
                    .iter()
                    .all(|k| count(&p["limits"][*k]) <= count(&old["limits"][*k])),
                "account limits cannot increase",
            )?;
            return Ok(id);
        }
    }
    let mut account = json!({"mode":mode,"limits":p["limits"],"used_moves":0,"used_runs":0,"reserved_runs":0,"reserved_moves":0,
        "historical_moves":0,"historical_runs":0,"historical_usage":"known","owner_claim_digest":cid});
    if let Some(previous) = current {
        let old = &state.accounts[&previous];
        let lineage = old["lineage_owner"].as_str().unwrap_or(&previous);
        let cp_id = read_text(
            binding
                .get("basis_checkpoint_id")
                .unwrap_or(&binding["checkpoint_id"]),
        )?;
        let cp = state
            .checkpoints
            .get(cp_id)
            .ok_or_else(|| CoreError::Validation("missing renewal checkpoint".into()))?;
        let digest = compute_checkpoint_canonical_digest(cp)?;
        require(
            binding
                .get("basis_checkpoint_digest")
                .unwrap_or(&binding["checkpoint_digest"])
                == &digest
                && standalone_owner(state, cp).is_none()
                && cp["node_id"]
                    .as_str()
                    .and_then(|key| state.nodes.get(key))
                    .is_some_and(|n| n["account_id"] == previous)
                && matches!(
                    cp["kind"].as_str(),
                    Some("proof" | "reduction" | "obstruction")
                )
                && state
                    .acceptances
                    .values()
                    .any(|a| a["checkpoint_id"] == cp_id && a["status"] == "accepted")
                && approvals
                    .iter()
                    .any(|id| read_text(&state.reviews[id]["findings"]["renewal_basis"]).is_ok()),
            "reviewed renewal evidence required",
        )?;
        let identity =
            compute_canonical_digest(&json!([cp["claim"], cp["kind"], cp["evidence_digests"]]))?;
        require(
            count(&old["reserved_moves"]) == 0
                && count(&old["reserved_runs"]) == 0
                && !state
                    .accounts
                    .values()
                    .any(|a| a["lineage_owner"] == lineage && a["renewal_identity"] == identity)
                && !state.nodes.values().any(|n| {
                    n["method"] == p["method"]
                        && n["account_id"]
                            .as_str()
                            .and_then(|id| state.accounts.get(id))
                            .is_some_and(|a| a["id"] == lineage || a["lineage_owner"] == lineage)
                }),
            "renewal requires distinct progress and method with no pending charges",
        )?;
        account["predecessor_account_id"] = json!(previous);
        account["lineage_owner"] = json!(lineage);
        account["renewal_basis"] = json!(cp_id);
        account["renewal_basis_digest"] = json!(digest);
        account["renewal_identity"] = json!(identity);
        for key in ["moves", "runs"] {
            let field = format!("historical_{key}");
            let total = count(&old[&field])
                .checked_add(count(&old[format!("used_{key}")]))
                .ok_or_else(|| CoreError::Validation("account total overflow".into()))?;
            require(
                binding.get(&field).is_none_or(|v| v == total),
                "predecessor total mismatch",
            )?;
            account[field] = json!(total);
        }
    }
    let id = alloc_id(state, "account");
    if let Some(prev) = explicit
        && let Some(old) = state.accounts.get_mut(prev)
    {
        old["successor_account_id"] = json!(id);
    }
    if account["lineage_owner"].is_null() {
        account["lineage_owner"] = json!(id);
    }
    account["id"] = json!(id);
    state.accounts.insert(id.clone(), account);
    Ok(id)
}

pub(super) fn verify_origin(
    state: &ControllerState,
    target: Option<&str>,
    origin: &Value,
) -> CoreResult<()> {
    let id = target.ok_or_else(|| {
        CoreError::Validation("checkpoint_node_required: journal_move requires node".into())
    })?;
    let key = format!("move-{id}-{}", origin["move"]);
    let receipt =
        state.v3.receipts.get(&key).ok_or_else(|| {
            CoreError::Validation("journal_move requires acknowledged move".into())
        })?;
    require(
        origin["node_id"] == id
            && origin["journal_prefix_digest"] == receipt["after"]
            && origin["move"] == receipt["row"]["move"],
        "journal move origin mismatch",
    )
}

fn settle_move(state: &mut ControllerState, key: &str, receipt: Option<&Value>) -> CoreResult<()> {
    require(
        state.v3.pending.remove(key),
        "missing outstanding reservation",
    )?;
    let mv = &state.v3.moves[key];
    let a = state
        .accounts
        .get_mut(read_text(&mv["account_id"])?)
        .ok_or_else(|| CoreError::Validation("missing account".into()))?;
    require(
        count(&a["reserved_moves"]) == 1,
        "move reservation mismatch",
    )?;
    a["reserved_moves"] = json!(0);
    a["used_moves"] = json!(count(&a["used_moves"]) + 1);
    state.used_moves += 1;
    if let Some(r) = receipt {
        state.v3.receipts.insert(key.into(), r.clone());
        state
            .v3
            .ordinals
            .insert(format!("journal:{key}"), state.revision + 1);
    }
    Ok(())
}

fn matches_move(mv: &Value, row: &Value) -> bool {
    [
        "move",
        "pass",
        "strategy",
        "entry",
        "walk",
        "step_cites",
        "trigger_features",
    ]
    .iter()
    .all(|key| mv[*key].is_null() || mv[*key] == row[*key])
}

pub(super) fn apply_move_recovery(
    state: &mut ControllerState,
    a: &Value,
    result: &mut Value,
) -> CoreResult<()> {
    if let Some(intent) = a.get("move_intent") {
        let key = read_text(&intent["move_id"])?;
        require(
            state.v3.intent.is_none() && state.v3.pending.contains(key),
            "move intent unavailable",
        )?;
        let mv = &state.v3.moves[key];
        require(
            intent["before"] == mv["journal_prefix_digest"] && matches_move(mv, &intent["row"]),
            "move intent does not match reservation",
        )?;
        reassessment::read_digest(&intent["after"])?;
        state.v3.intent = Some(intent.clone());
        result["move_intent"] = intent.clone();
    }
    if let Some(receipt) = a.get("move_receipt") {
        require(
            state.v3.intent.as_ref() == Some(receipt),
            "move receipt mismatch",
        )?;
        settle_move(state, read_text(&receipt["move_id"])?, Some(receipt))?;
        state.v3.intent = None;
        result["move_receipt"] = receipt.clone();
    }
    Ok(())
}

fn appended(mut bytes: Vec<u8>, row: &Value) -> CoreResult<Vec<u8>> {
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(encode_canonical_json(row)?.as_bytes());
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) fn recover_move(
    root: &Path,
    state: &ControllerState,
    intent: &Value,
    check: bool,
) -> CoreResult<()> {
    let mv = &state.v3.moves[read_text(&intent["move_id"])?];
    let node = &state.nodes[read_text(&mv["node_id"])?];
    let dir = root.join(read_text(&node["slug"])?);
    let _lock = budget::lock_attack_directory(&dir)?;
    let snapshot = budget::read_journal_snapshot(&dir)?;
    require(
        compute_sha256_hex(&read_regular_file(&dir.join("problem.json"))?)
            == intent["row"]["problem_digest"],
        "recovery_conflict: problem changed",
    )?;
    if intent["after"] == snapshot.sha256 {
        return Ok(());
    }
    require(
        intent["before"] == snapshot.sha256,
        "recovery_conflict: journal changed",
    )?;
    let bytes = appended(snapshot.raw, &intent["row"])?;
    require(
        compute_sha256_hex(&bytes) == intent["after"],
        "journal intent digest mismatch",
    )?;
    if !check {
        write_atomic_bytes(&dir.join("journal.jsonl"), &bytes, false)?;
    }
    Ok(())
}

pub(super) fn commit_reconciliation(
    root: &Path,
    doc: &mut TreeDocument,
    state: &mut ControllerState,
    admission: Value,
) -> CoreResult<Value> {
    let spec = json!({});
    let result = apply_operation(state, "reconcile", None, &spec, Some(&admission), 3)?;
    state.revision += 1;
    doc.events.push(TreeEvent{sequence:state.revision,kind:"service_operation".into(),request_id:format!("__exactory_run_receipt_{}",state.revision),
        payload:json!({"policy_version":3,"command":"reconcile","target":null,"spec":spec,"spec_digest":compute_canonical_digest(&spec)?,"admission":admission,"result":result})});
    write_canonical_file(&root.join(".search/tree.json"), &json!(doc), false)?;
    Ok(result)
}

pub(super) fn managed_append(
    root: &Path,
    slug: &str,
    row: &Value,
    snapshot: &budget::JournalSnapshot,
    before: Option<&Path>,
) -> CoreResult<Value> {
    let mut doc: TreeDocument =
        serde_json::from_value(read_strict_json_file(&root.join(".search/tree.json"))?)
            .map_err(|e| CoreError::Json(e.to_string()))?;
    let mut state = replay_existing_tree(&doc)?;
    require(
        state.execution_status == "running"
            && state.v3.intent.is_none()
            && !unresolved_runs(&state),
        "managed journal requires active execution and no pending recovery",
    )?;
    let (id, node) = state
        .nodes
        .iter()
        .find(|(_, n)| n["slug"] == slug && n["status"] == "active")
        .ok_or_else(|| CoreError::Validation("missing active journal owner".into()))?;
    let key = format!("move-{id}-{}", row["move"]);
    require(
        state.v3.pending.contains(&key),
        "managed journal requires a reserved move",
    )?;
    let mv = &state.v3.moves[&key];
    require(
        mv["account_id"] == node["account_id"]
            && matches_move(mv, row)
            && snapshot.sha256 == mv["journal_prefix_digest"],
        "managed move reservation mismatch",
    )?;
    let dir = root.join(slug);
    let problem = read_strict_json_file(&dir.join("problem.json"))?;
    require(
        problem["claim"] == node["claim"]["statement"],
        "managed claim changed",
    )?;
    if let Some(path) = before {
        let raw = read_regular_file(path)?;
        let prior = parse_strict_json(
            std::str::from_utf8(&raw).map_err(|e| CoreError::Json(e.to_string()))?,
            DEFAULT_JSON_MAX_DEPTH,
        )?;
        require(
            mv["problem_digest"] == compute_sha256_hex(&raw) && prior["claim"] == problem["claim"],
            "problem-before does not match reserved problem",
        )?;
    } else {
        require(
            mv["problem_digest"] == row["problem_digest"],
            "changed problem requires --problem-before",
        )?;
    }
    // Terminal evidence created by this very move belongs to its result.
    // It may require a new assessment before the next move can be reserved.
    let mut baseline = state.clone();
    baseline
        .v3
        .runs
        .retain(|_, run| run["reservation"]["reservation_id"] != key);
    let obs = observe_scheduler(root, &baseline)?;
    let transition = before.is_some() && mv["problem_digest"] != row["problem_digest"];
    if transition {
        let pid = read_text(&node["proposal_id"])?;
        if state.v3.studies.contains_key(pid) {
            verify_studies(root, &state.v3.proposals[pid], false)?;
        }
    }
    validate_reservation(&state, id, mv, &obs, transition)?;
    require(
        budget::read_journal_snapshot(&dir)?.raw == snapshot.raw
            && row["problem_digest"]
                == compute_sha256_hex(&read_regular_file(&dir.join("problem.json"))?),
        "journal or problem changed",
    )?;
    let bytes = appended(snapshot.raw.clone(), row)?;
    let receipt = json!({"schema_version":1,"move_id":key,"row":row,"before":snapshot.sha256,"after":compute_sha256_hex(&bytes)});
    commit_reconciliation(root, &mut doc, &mut state, json!({"move_intent":receipt}))?;
    write_atomic_bytes(&dir.join("journal.jsonl"), &bytes, false)?;
    commit_reconciliation(root, &mut doc, &mut state, json!({"move_receipt":receipt}))?;
    Ok(receipt)
}

pub(super) fn guard_transition(state: &ControllerState, command: &str) -> CoreResult<()> {
    require(
        state.v3.history.is_none() || !state.nodes.is_empty() || command == "adopt",
        "recovery_required: reviewed historical migration required",
    )?;
    require(
        state.v3.intent.is_none()
            || matches!(
                command,
                "reconcile" | "hook-stop" | "pause" | "end-objective"
            ),
        "recovery_required: reconcile_move required",
    )?;
    if matches!(
        command,
        "reconcile" | "render" | "deliver-closure" | "deliver-attempt" | "hook-stop"
    ) {
        return Ok(());
    }
    require(state.execution_status != "ended", "control_objective_ended")?;
    require(
        state.execution_status != "paused"
            || matches!(
                command,
                "resume" | "end-objective" | "focus" | "pause" | "set-aside" | "invalidate"
            ),
        "control_objective_paused: resume required",
    )
}

pub(super) fn stop_key(spec: &Value) -> CoreResult<Option<String>> {
    closed(spec, "session_id delivery_id turn_id stop_hook_active")?;
    require(
        spec.get("stop_hook_active").is_none_or(Value::is_boolean),
        "invalid stop_hook_active",
    )?;
    for field in ["session_id", "turn_id", "delivery_id"] {
        if let Some(v) = spec.get(field).filter(|v| !v.is_null()) {
            read_text(v)?;
        }
    }
    Ok(if spec["delivery_id"].is_string() {
        Some(json!(["delivery", spec["session_id"], spec["delivery_id"]]).to_string())
    } else if spec["turn_id"].is_string() {
        Some(json!(["turn", spec["session_id"], spec["turn_id"]]).to_string())
    } else {
        None
    })
}

pub(super) fn stop_observations(root: &Path, state: &ControllerState) -> CoreResult<Value> {
    if matches!(
        state.execution_status.as_str(),
        "paused" | "resolved" | "ended" | "blocked" | "handoff"
    ) {
        return Ok(json!({"eligibility":[]}));
    }
    observe_scheduler(root, state)
}

pub(super) fn retry_stop(
    root: &Path,
    state: &ControllerState,
    id: &str,
    continued: bool,
) -> CoreResult<Value> {
    let result = if continued {
        stop_decision(&mut state.clone(), &stop_observations(root, state)?, false)?
    } else {
        json!({"decision":{"kind":"allow","reason":""},"stop_allowed":true,"stop_count":state.stop_count})
    };
    Ok(json!({"revision":state.revision,"request_id":id,"result":result}))
}

pub(super) fn stop_decision(
    state: &mut ControllerState,
    obs: &Value,
    charge: bool,
) -> CoreResult<Value> {
    let next = select_next_action(state, obs, 3)?;
    let action = read_text(&next["action"])?;
    if matches!(
        action,
        "paused" | "ended" | "resolved" | "blocked" | "handoff" | "execution_pending"
    ) {
        return Ok(
            json!({"decision":{"kind":"allow","reason":""},"stop_allowed":true,"stop_count":state.stop_count,"next":next}),
        );
    }
    if charge {
        state.stop_count += 1;
    }
    if state.stop_count >= MAX_STOP_COUNT {
        state.execution_status = "paused".into();
        return Ok(
            json!({"decision":{"kind":"summary_then_stop","reason":format!("Summarize progress once and stop at the {MAX_STOP_COUNT}-stop limit.")},"stop_count":state.stop_count}),
        );
    }
    Ok(
        json!({"decision":{"kind":"continue","reason":format!("Objective '{}' stop {}/{MAX_STOP_COUNT}: next action is '{action}'. Continue the math-solver search or pause explicitly via `exactory math search pause`.",state.objective_id,state.stop_count)},"stop_count":state.stop_count,"next":next}),
    )
}

fn closed(spec: &Value, keys: &str) -> CoreResult<()> {
    require(
        require_obj(spec, "spec")?
            .keys()
            .all(|k| keys.split_whitespace().any(|x| x == k)),
        "unexpected field in specification",
    )
}

pub(super) fn replan(state: &mut ControllerState, spec: &Value) -> CoreResult<()> {
    closed(
        spec,
        "route_orders accepted_progress_ids reason obligation_orders deferred_node_ids literature_pivot_check made_progress",
    )?;
    if let Some(reason) = spec.get("reason") {
        read_text(reason)?;
    }
    require(
        spec.get("made_progress").is_none_or(Value::is_boolean),
        "invalid progress flag",
    )?;
    for key in ["accepted_progress_ids", "deferred_node_ids"] {
        if let Some(ids) = spec.get(key) {
            for id in reassessment::read_strings(ids)? {
                require(
                    if key == "accepted_progress_ids" {
                        state
                            .acceptances
                            .get(id)
                            .is_some_and(|a| a["status"] == "accepted")
                    } else {
                        state.nodes.contains_key(id)
                    },
                    "invalid planning reference",
                )?;
            }
        }
    }
    for key in ["route_orders", "obligation_orders"] {
        if let Some(rows) = spec.get(key) {
            let mut seen = BTreeSet::new();
            for row in read_list(rows)? {
                let route = key == "route_orders";
                validate_fields(
                    row,
                    if route && row.get("selected").is_some() {
                        "route_id alternative_order selected"
                    } else if route {
                        "route_id alternative_order"
                    } else {
                        "obligation_id alternative_order"
                    },
                )?;
                let id = read_text(&row[if route { "route_id" } else { "obligation_id" }])?;
                require(seen.insert(id), "duplicate order")?;
                let obligation = if route {
                    state.routes.get(id).and_then(|r| r["conclusion"].as_str())
                } else {
                    Some(id)
                }
                .ok_or_else(|| CoreError::Validation("unknown route".into()))?;
                require(
                    state.obligations.contains_key(obligation),
                    "unknown obligation",
                )?;
                for nid in reassessment::read_strings(&row["alternative_order"])? {
                    require(
                        state.nodes.get(nid).is_some_and(|n| {
                            n["obligation_id"] == obligation && n["category"] != "standalone"
                        }),
                        "invalid alternative",
                    )?;
                }
                if let Some(selected) = row.get("selected") {
                    require(route && selected.is_boolean(), "invalid route selection")?;
                    if selected == true {
                        state.v3.priorities["selected_routes"][obligation] = json!(id);
                    } else if state.v3.priorities["selected_routes"][obligation] == id
                        && let Some(rows) = state.v3.priorities["selected_routes"].as_object_mut()
                    {
                        rows.remove(obligation);
                    }
                }
                if row["alternative_order"] == json!([]) {
                    if let Some(rows) = state.v3.priorities[key].as_object_mut() {
                        rows.remove(id);
                    }
                } else {
                    state.v3.priorities[key][id] = row["alternative_order"].clone();
                }
            }
        }
    }
    for key in [
        "accepted_progress_ids",
        "reason",
        "deferred_node_ids",
        "literature_pivot_check",
        "made_progress",
    ] {
        if let Some(value) = spec.get(key) {
            state.v3.priorities[key] = value.clone();
        }
    }
    Ok(())
}

pub(super) fn retreat(state: &mut ControllerState, id: &str, spec: &Value) -> CoreResult<()> {
    closed(spec, "reason criterion_id criterion")?;
    let node = state
        .nodes
        .get(id)
        .ok_or_else(|| CoreError::Validation("unknown node".into()))?;
    require(
        matches!(
            node["status"].as_str(),
            Some("active" | "admitted" | "waiting" | "result_ready")
        ),
        "node cannot retreat",
    )?;
    let prop = &state.proposals[read_text(&node["proposal_id"])?];
    let account = &state.accounts[read_text(&node["account_id"])?];
    let mut fired = account["used_moves"] == account["limits"]["max_moves"]
        || account["used_runs"] == account["limits"]["max_runs"]
        || state.acceptances.values().any(|a| {
            a["status"] == "accepted"
                && a["outcome"] == "obstruction"
                && a["checkpoint_id"]
                    .as_str()
                    .and_then(|k| state.checkpoints.get(k))
                    .is_some_and(|cp| cp["node_id"] == id)
        });
    for key in ["criterion_id", "criterion", "reason"] {
        if let Some(v) = spec.get(key) {
            if key != "criterion" || !v.is_object() {
                read_text(v)?;
            }
            let matches = prop["retreat_criteria"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    if r != v
                        && ![
                            "id",
                            "criterion_id",
                            "criterion",
                            "reason",
                            "explanation",
                            "kind",
                        ]
                        .iter()
                        .any(|k| r[*k] == *v)
                    {
                        return false;
                    }
                    let minimum = |observed: &Value| {
                        r["threshold"]
                            .as_u64()
                            .is_some_and(|min| min > 0 && count(observed) >= min)
                    };
                    match r["kind"].as_str() {
                        Some("move_limit") => minimum(&account["used_moves"]),
                        Some("run_limit") => minimum(&account["used_runs"]),
                        Some("stagnation_window") => minimum(&node["stagnation_moves"]),
                        Some("strategy_failure") => r["strategy_id"].as_str().is_some_and(|name| {
                            state
                                .v3
                                .failures
                                .contains_key(&format!("strategy-failure:{id}:{name}"))
                        }),
                        Some("method_prerequisite_failed") => state.acceptances.values().any(|a| {
                            a["status"] == "accepted"
                                && a["outcome"] == "counterexample"
                                && a["obligation_id"] == r["obligation_id"]
                                && !standalone_acceptance(state, a)
                        }),
                        Some(_) => false,
                        None => true,
                    }
                })
            });
            require(matches || key == "reason", "unknown retreat criterion")?;
            fired |= matches;
        }
    }
    require(fired, "retreat criterion has not fired")?;
    require(
        !unresolved_runs(state),
        "pending workload requires recovery before retreat",
    )?;
    // A deliberate retreat consumes any unfinished reservation on this node.
    let keys: Vec<_> = state
        .v3
        .pending
        .iter()
        .filter(|k| state.v3.moves[*k]["node_id"] == id)
        .cloned()
        .collect();
    for key in keys {
        settle_move(state, &key, None)?;
    }
    Ok(())
}

fn unresolved_runs(state: &ControllerState) -> bool {
    state.v3.runs.iter().any(|(key, r)| {
        r["status"] != "terminal"
            || (!r["computation_digest"].is_null() && !state.v3.interpretations.contains_key(key))
    })
}

pub(super) fn require_completion(state: &ControllerState) -> CoreResult<()> {
    require(state.v3.intent.is_none(), "unresolved move intent")?;
    require(
        pending_results(state).is_empty(),
        "mandatory pending result",
    )?;
    require(!unresolved_runs(state), "unresolved or uninterpreted run")
}

pub(super) fn is_control(command: &str) -> bool {
    matches!(
        command,
        "side-interval" | "resume" | "end-objective" | "set-aside"
    )
}

fn is_disposed(state: &ControllerState, id: &str) -> bool {
    state.dispositions.iter().enumerate().any(|(idx, d)| {
        d["kind"] == "result_set_aside"
            && d["target"] == id
            && d["ended_by_acceptance_id"].is_null()
            && !state.v3.ended_dispositions.contains_key(&idx)
            && (d.get("provenance").is_some()
                || state.v3.valid_historical_dispositions.contains(&idx))
    })
}

fn is_accepted(state: &ControllerState, id: &str) -> bool {
    state
        .acceptances
        .values()
        .any(|a| a["status"] == "accepted" && a["checkpoint_id"] == id)
}

pub(super) fn pending_results(state: &ControllerState) -> Vec<&str> {
    let superseded: BTreeSet<_> = state
        .checkpoints
        .values()
        .filter_map(|c| c["supersedes_checkpoint_id"].as_str())
        .collect();
    let mut pending: Vec<_> = state
        .checkpoints
        .iter()
        .rev()
        .filter(|(id, c)| {
            c["kind"] != "hypothesis" && !is_disposed(state, id) && !is_accepted(state, id)
        })
        .map(|(id, _)| id.as_str())
        .collect();
    pending.sort_by_key(|id| {
        let latest = state
            .reviews
            .values()
            .rev()
            .find(|r| r["kind"] == "result" && r["target_id"] == *id);
        (
            superseded.contains(id),
            latest.is_some_and(|r| r["decision"] != "approve"),
        )
    });
    pending
}

pub(super) fn apply_control(
    state: &mut ControllerState,
    command: &str,
    target: Option<&str>,
    spec: &Value,
) -> CoreResult<Value> {
    require(state.execution_status != "ended", "control_objective_ended")?;
    require(
        state.execution_status != "resolved" && resolve_active_closure(state).is_none(),
        "control_objective_resolved",
    )?;
    let side = command == "side-interval";
    require(
        spec.get("provenance").is_some(),
        "control_provenance_required",
    )?;
    let invalid = || CoreError::Validation("control_invalid".into());
    validate_fields(
        spec,
        if side {
            "max_moves message_id instruction provenance"
        } else {
            "objective_id message_id session_id instruction provenance"
        },
    )
    .map_err(|_| invalid())?;
    if !side {
        require(
            spec["objective_id"] == state.objective_id,
            "control_objective_mismatch",
        )?;
        read_text(&spec["session_id"]).map_err(|_| invalid())?;
    }
    let provenance = &spec["provenance"];
    let valid = match provenance["source"].as_str() {
        Some("reported_by_agent") => validate_fields(provenance, "source").is_ok(),
        Some("operator" | "host") => {
            validate_fields(provenance, "source actor_id attestation_id").is_ok()
                && read_text(&provenance["actor_id"]).is_ok()
                && read_text(&provenance["attestation_id"]).is_ok()
        }
        _ => false,
    };
    require(valid, "control_provenance_required")?;
    let message = read_text(&spec["message_id"])
        .map_err(|_| invalid())?
        .trim()
        .to_owned();
    let instruction = read_text(&spec["instruction"]).map_err(|_| invalid())?;
    require(
        instruction.len() <= MAX_INSTRUCTION_BYTES
            && target.is_some() == matches!(command, "set-aside" | "side-interval"),
        "control_invalid",
    )?;
    require(
        !state.v3.messages.contains(&message),
        "control_instruction_consumed",
    )?;
    let mut record = spec.clone();
    record["target"] = json!(target);
    record["objective_id"] = json!(state.objective_id);
    let result = match command {
        "set-aside" => {
            let id = target.ok_or_else(invalid)?;
            require(
                state
                    .checkpoints
                    .get(id)
                    .is_some_and(|c| c["kind"] != "hypothesis")
                    && !is_disposed(state, id),
                "control_checkpoint_unavailable",
            )?;
            require(!is_accepted(state, id), "control_result_accepted")?;
            record["kind"] = json!("result_set_aside");
            state.dispositions.push(record.clone());
            record
        }
        "side-interval" => {
            let node = target
                .and_then(|id| state.nodes.get(id))
                .ok_or_else(invalid)?;
            require(
                node["category"] == "standalone"
                    && matches!(node["status"].as_str(), Some("admitted" | "active")),
                "control_invalid: expected nonterminal standalone node",
            )?;
            let account = state
                .accounts
                .get(read_text(&node["account_id"])?)
                .ok_or_else(invalid)?;
            require(
                count(&account["reserved_moves"]) == 0 && account["successor_account_id"].is_null(),
                "control_invalid: pending or superseded account",
            )?;
            let start = account["used_moves"].as_u64().ok_or_else(invalid)?;
            let moves = spec["max_moves"]
                .as_u64()
                .filter(|n| (1..=24).contains(n))
                .ok_or_else(invalid)?;
            let end = start.checked_add(moves).ok_or_else(invalid)?;
            require(
                end <= account["limits"]["max_moves"].as_u64().unwrap_or_default()
                    && moves <= remaining_moves(state),
                "control_invalid: insufficient remaining moves",
            )?;
            record["account_id"] = node["account_id"].clone();
            record["start_used_moves"] = json!(start);
            record["end_used_moves"] = json!(end);
            record["remaining_moves"] = json!(moves);
            state.side_interval = Some(record.clone());
            record
        }
        "resume" => {
            state.stop_count = 0;
            state.nonprogress_replans = 0;
            state.execution_status = if state.v3.pending.is_empty() {
                "needs_replan"
            } else {
                "running"
            }
            .into();
            json!({"execution_status":state.execution_status})
        }
        "end-objective" => {
            record["kind"] = json!("objective_ended");
            state.dispositions.push(record);
            state.execution_status = "ended".into();
            json!({"execution_status":"ended"})
        }
        _ => return Err(invalid()),
    };
    state.v3.messages.insert(message);
    Ok(result)
}

fn remaining_moves(state: &ControllerState) -> u64 {
    state.contract["resource_policy"]["max_total_moves"]
        .as_u64()
        .unwrap_or(u64::MAX)
        .saturating_sub(state.used_moves)
        .saturating_sub(state.v3.pending.len() as u64)
}

fn interval_allows(state: &ControllerState, node: &Value) -> bool {
    if node["category"] != "standalone" {
        return true;
    }
    state.side_interval.as_ref().is_some_and(|side| {
        side["target"] == node["id"]
            && side["account_id"] == node["account_id"]
            && count(&side["remaining_moves"]) > 0
    })
}

pub(super) fn is_planned_begin(spec: &Value) -> bool {
    ["strategy", "entry", "trigger_features", "step_cites"]
        .iter()
        .any(|key| spec.get(key).is_some())
}

pub(super) fn prepare_begin(
    root: &Path,
    state: &ControllerState,
    node: &Value,
    spec: &Value,
    observations: &Value,
    next: &Value,
) -> CoreResult<Option<Value>> {
    let id = read_text(&node["id"])?;
    let local = &observations["local"][id];
    let budget = &local["budget"];
    if let Some(pass) = spec.get("pass") {
        require(*pass == budget["current_pass"], "move_pass_mismatch")?;
    }
    let dir = root.join(read_text(&node["slug"])?);
    let pid = read_text(&node["proposal_id"])?;
    if state.v3.studies.contains_key(pid) {
        verify_studies(root, &state.v3.proposals[pid], false)?;
    }
    require(
        state.v3.pending.is_empty() && remaining_moves(state) > 0,
        "move already reserved or exhausted",
    )?;
    require(
        spec.get("move").is_none_or(|m| m == &budget["next_move"]),
        "move number mismatch",
    )?;
    let strategy = if next["node_id"] == id {
        &next["strategy"]
    } else {
        &node["method"]
    };
    require(
        eligible(observations, id, strategy),
        "strategy is not eligible",
    )?;
    let planned = is_planned_begin(spec);
    let snapshot = budget::read_journal_snapshot(&dir)?;
    require(
        snapshot.sha256 == local["journal_sha256"],
        "journal changed before reservation",
    )?;
    let prefix = budget::compute_journal_prefix_digest(&snapshot.raw, snapshot.rows.len())?;
    let mut base = json!({"node_id":id,"account_id":node["account_id"],"move":budget["next_move"],"pass":budget["current_pass"],
        "journal_prefix_digest":prefix.sha256,"context_digest":observations["context_digest"],"assessment_id":observations["assessment_id"],
        "plan":observations["plan_bindings"][id],"purpose":spec.get("purpose").unwrap_or(&state.v3.proposals[pid]["task"]),
        "problem_digest":compute_sha256_hex(&read_regular_file(&dir.join("problem.json"))?),"strategy":strategy});
    if !planned {
        return Ok(Some(base));
    }
    let strategy = read_text(&spec["strategy"])?;
    require(
        next["node_id"] == id && next["strategy"] == strategy,
        "strategy does not match scheduled work",
    )?;
    let proposal = &state.v3.proposals[read_text(&node["proposal_id"])?];
    let study = read_list(&proposal["studies"]["strategies"])?
        .iter()
        .find(|s| s["method"] == strategy)
        .ok_or_else(|| CoreError::Validation("strategy not admitted".into()))?;
    let ranking = planning::validate_ranking_for_attack(&dir)?;
    require(
        read_list(&ranking["order"])?.contains(&spec["strategy"]),
        "strategy not ranked",
    )?;
    let mut walk = read_list(&local["walk"])?
        .iter()
        .map(read_text)
        .collect::<CoreResult<Vec<_>>>()?;
    if walk.last() != Some(&strategy) {
        walk.push(strategy);
    }
    for key in ["entry", "step_cites", "trigger_features"] {
        base[key] = spec[key].clone();
    }
    base["walk"] = json!(walk.join("+"));
    let mut reservation = base;
    let problem = read_regular_file(&dir.join("problem.json"))?;
    reservation["problem_digest"] = json!(compute_sha256_hex(&problem));
    let doc = parse_strict_json(
        std::str::from_utf8(&problem).map_err(|e| CoreError::Json(e.to_string()))?,
        DEFAULT_JSON_MAX_DEPTH,
    )?;
    validate_move_plan(
        &dir,
        &doc,
        &snapshot.rows,
        snapshot.rows.len() as u64 + 1,
        require_obj(&reservation, "move reservation")?,
    )?;
    let study_bytes =
        crate::fs_atomic::read_confined_regular_file(&dir, &format!("study/{strategy}.md"))?
            .ok_or_else(|| CoreError::Validation("missing strategy study".into()))?;
    require(
        study["digest"] == compute_sha256_hex(&study_bytes),
        "strategy study digest changed",
    )?;
    Ok(Some(reservation))
}

pub(super) fn reserve_move(
    state: &mut ControllerState,
    id: &str,
    number: u64,
    spec: &Value,
    reservation: &Value,
) -> CoreResult<()> {
    let key = format!("move-{id}-{number}");
    let node = &state.nodes[id];
    require(
        reservation["node_id"] == id
            && reservation["account_id"] == node["account_id"]
            && reservation["move"] == number
            && (1..=MOVE_HARD_CAP as u64).contains(&number)
            && ["strategy", "entry", "step_cites", "trigger_features"]
                .iter()
                .all(|k| spec.get(k).is_none_or(|v| reservation[*k] == *v))
            && spec
                .get("pass")
                .is_none_or(|pass| reservation["pass"] == *pass),
        "move reservation binding mismatch",
    )?;
    for key in ["journal_prefix_digest", "problem_digest", "context_digest"] {
        reassessment::read_digest(&reservation[key])?;
    }
    require(!state.v3.moves.contains_key(&key), "move already reserved")?;
    state.v3.pending.insert(key.clone());
    state.v3.moves.insert(key, reservation.clone());
    Ok(())
}

pub(super) fn charge_begin(
    state: &mut ControllerState,
    id: &str,
    runs: u64,
    policy: u64,
) -> CoreResult<()> {
    let node = state
        .nodes
        .get(id)
        .ok_or_else(|| CoreError::Validation(format!("unknown node '{id}'")))?;
    let fresh = policy >= SEARCH_EVENT_POLICY_VERSION_V3;
    if fresh {
        require(
            node["status"] != "retreated",
            "node_retreated: cannot reactivate a retreated node",
        )?;
        require(interval_allows(state, node), "side_interval_exhausted")?;
        require(state.historical_usage != "unknown", "usage_unknown")?;
    }
    let account = state
        .accounts
        .get_mut(read_text(&node["account_id"])?)
        .ok_or_else(|| CoreError::Validation("missing account".into()))?;
    let moves = account["used_moves"]
        .as_u64()
        .unwrap_or_default()
        .saturating_add(1);
    let total_runs = account["used_runs"]
        .as_u64()
        .unwrap_or_default()
        .saturating_add(runs);
    if fresh {
        require(
            moves <= account["limits"]["max_moves"].as_u64().unwrap_or_default(),
            "max_moves account budget exhausted",
        )?;
        require(
            total_runs <= account["limits"]["max_runs"].as_u64().unwrap_or_default(),
            "max_runs account budget exhausted",
        )?;
        if let Some(interval) = &mut state.side_interval
            && interval["target"] == id
        {
            let remaining = interval["remaining_moves"]
                .as_u64()
                .or_else(|| interval["max_moves"].as_u64())
                .unwrap_or_default();
            require(remaining > 0, "side_interval_exhausted")?;
            interval["remaining_moves"] = json!(remaining - 1);
        }
    }
    if fresh {
        require(
            account["successor_account_id"].is_null(),
            "account_superseded",
        )?;
        account["reserved_moves"] = json!(count(&account["reserved_moves"]) + 1);
    } else {
        account["used_moves"] = json!(moves);
        if let Some(side) = &mut state.side_interval
            && side["account_id"] == node["account_id"]
        {
            side["remaining_moves"] = json!(count(&side["end_used_moves"]).saturating_sub(moves));
        }
    }
    account["used_runs"] = json!(total_runs);
    Ok(())
}

pub(super) fn remaining_obligations(state: &ControllerState) -> BTreeSet<String> {
    state
        .obligations
        .iter()
        .filter(|(_, o)| o["status"] == "open")
        .map(|(id, _)| id.clone())
        .collect()
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct PlanningFacts {
    bindings: BTreeMap<String, reassessment::PlanBinding>,
    eligibility: Vec<Value>,
    failures: BTreeMap<String, reassessment::StrategyFailure>,
    journal_receipts: BTreeMap<String, Value>,
    journal_observations: BTreeMap<String, Value>,
}

fn observe_reserved_moves(
    dir: &Path,
    id: &str,
    state: &ControllerState,
    facts: &mut PlanningFacts,
) -> CoreResult<()> {
    for (key, r) in &state.v3.receipts {
        if state.v3.moves[key]["node_id"] != id {
            continue;
        }
        let snapshot = budget::read_journal_snapshot(dir)?;
        let n = count(&r["row"]["move"]) as usize;
        require(
            snapshot.matches_prefix(n, &r["after"])
                && snapshot.rows.get(n.saturating_sub(1)) == Some(&r["row"]),
            "acknowledged journal changed",
        )?;
        facts.journal_receipts.insert(
            key.clone(),
            json!({"problem_digest":r["row"]["problem_digest"],"journal_prefix_digest":r["after"]}),
        );
        facts
            .journal_observations
            .insert(key.clone(), r["row"].clone());
    }
    Ok(())
}

// Regenerate with the native planner in a private directory. Scheduler reads
// must never rewrite the supplied openings or repair stale plans.
fn validated_order(dir: &Path, historical: bool) -> CoreResult<Value> {
    let tmp = create_exclusive_private_temp_dir("plan")?;
    for file in ["problem.json", "preconditions.json", "openings.json"] {
        let bytes = read_regular_file(&dir.join(file))?;
        write_atomic_bytes(&tmp.path().join(file), &bytes, true)?;
    }
    if let Some(raw) = crate::fs_atomic::read_confined_regular_file(dir, "journal.jsonl")? {
        write_atomic_bytes(&tmp.path().join("journal.jsonl"), &raw, true)?;
    }
    let expected = planning::plan_openings_for_attack(tmp.path())?;
    let actual = read_strict_json_file(&dir.join("openings.json"))?;
    if historical && actual.get("generated_from").is_none() {
        // A v2 array stored the scan answers without the catalogue metadata.
        let scan = read_strict_json_file(&dir.join("preconditions.json"))?;
        let mut rows = Vec::new();
        for row in read_list(&expected["openings"])? {
            let source = read_list(&scan["strategies"])?
                .iter()
                .find(|s| s["name"] == row["name"])
                .ok_or_else(|| CoreError::Validation("missing historical scan".into()))?;
            rows.push(
                json!({"name":row["name"],"verdict":row["verdict"],"answers":source["answers"]}),
            );
        }
        require(
            actual == json!({"problem_digest":expected["problem_digest"],"openings":rows}),
            "stale historical openings",
        )?;
    } else {
        require(expected == actual, "stale openings")?;
    }
    let ranking = planning::validate_ranking_for_attack(dir)?;
    let journal = budget::read_journal_snapshot(dir)?;
    let mut eligible = Vec::new();
    for name in read_list(&ranking["order"])? {
        let strategy = read_text(name)?;
        let mut walk = BTreeSet::from([strategy]);
        if let Some(last) = journal.rows.last() {
            walk.extend(read_text(&last["walk"])?.split('+'));
        } else if !eligible.is_empty() {
            break;
        }
        let unknown = read_list(&expected["openings"])?
            .iter()
            .filter(|row| {
                row["verdict"] == "unknown"
                    && row["strategy"].as_str().is_some_and(|s| walk.contains(s))
            })
            .count();
        if unknown <= 1 {
            eligible.push(name);
        }
    }
    Ok(json!({"order":eligible}))
}

fn eligible(obs: &Value, id: &str, strategy: &Value) -> bool {
    obs["eligibility"].as_array().is_some_and(|a| {
        a.iter()
            .any(|r| r["node_id"] == id && r["strategy"] == *strategy && r["eligible"] == true)
    })
}

fn validate_reservation(
    state: &ControllerState,
    id: &str,
    mv: &Value,
    obs: &Value,
    prior: bool,
) -> CoreResult<()> {
    let node = &state.nodes[id];
    let local = &obs["local"][id];
    let plan = &obs["plan_bindings"][id];
    let unchanged = mv["plan"] == *plan
        || prior
            && ["ranking_digest", "openings_digest", "preconditions_digest"]
                .iter()
                .all(|k| mv["plan"][*k] == plan[*k]);
    require(
        mv["node_id"] == id
            && mv["account_id"] == node["account_id"]
            && mv["assessment_id"] == obs["assessment_id"]
            && mv["context_digest"] == obs["context_digest"]
            && unchanged
            && (prior || eligible(obs, id, &mv["strategy"]))
            && mv["journal_prefix_digest"] == local["journal_sha256"]
            && mv["move"] == local["budget"]["next_move"]
            && mv["pass"] == local["budget"]["current_pass"],
        "stale move reservation",
    )
}

pub(super) fn observe_plans(root: &Path, state: &ControllerState) -> CoreResult<PlanningFacts> {
    let mut facts = PlanningFacts::default();
    for (id, node) in &state.nodes {
        let pid = read_text(&node["proposal_id"])?;
        let proposal = &state.proposals[pid];
        if study_pins(proposal).is_err() {
            facts.eligibility.push(json!({"node_id":id,"strategy":node["method"],"eligible":false,"defects":["incomplete_historical_studies"]}));
            continue;
        }
        let dir = root.join(read_text(&node["slug"])?);
        if !dir
            .try_exists()
            .map_err(|e| CoreError::format_io(&dir, e))?
        {
            continue;
        }
        ensure_confined_real_dir(&dir, "attack directory")?;
        observe_reserved_moves(&dir, id, state, &mut facts)?;
        let mut hashes = BTreeMap::new();
        for name in ["problem", "preconditions", "openings", "ranking"] {
            if let Some(raw) =
                crate::fs_atomic::read_confined_regular_file(&dir, &format!("{name}.json"))?
            {
                hashes.insert(name, compute_sha256_hex(&raw));
                if name == "preconditions" {
                    let pre = planning::parse_preconditions_bytes(&raw)
                        .map_err(|e| CoreError::Validation(format!("preconditions.json: {e}")))?;
                    for (strategy, row) in pre.records {
                        if let Some(mv) = row.failed_after_move {
                            facts.failures.insert(
                                format!("strategy-failure:{id}:{strategy}"),
                                reassessment::StrategyFailure {
                                    node_id: id.clone(),
                                    strategy,
                                    revision: state.revision + 1,
                                    observation: row
                                        .note
                                        .unwrap_or_else(|| "strategy failed".into()),
                                    problem_digest: hashes.get("problem").cloned(),
                                    source: json!({"failed_after_move":mv}),
                                },
                            );
                        }
                    }
                }
            }
        }
        if matches!(node["status"].as_str(), Some("retreated" | "finished")) {
            continue;
        }
        let ranking = if hashes.len() == 4 {
            facts.bindings.insert(
                id.clone(),
                reassessment::PlanBinding {
                    problem_digest: hashes["problem"].clone(),
                    preconditions_digest: hashes["preconditions"].clone(),
                    openings_digest: hashes["openings"].clone(),
                    ranking_digest: hashes["ranking"].clone(),
                },
            );
            validated_order(&dir, !state.v3.studies.contains_key(pid)).ok()
        } else {
            None
        };
        let pins_ok =
            !state.v3.studies.contains_key(pid) || verify_studies(root, proposal, false).is_ok();
        let claim_ok = read_strict_json_file(&dir.join("problem.json"))
            .is_ok_and(|v| v["claim"] == node["claim"]["statement"]);
        let minimal = hashes.len() == 1 && hashes.contains_key("problem");
        for study in read_list(&proposal["studies"]["strategies"])? {
            let strategy = read_text(&study["method"])?;
            let eligible = pins_ok
                && claim_ok
                && (minimal && node["method"] == strategy
                    || ranking
                        .as_ref()
                        .and_then(|r| r["order"].as_array())
                        .is_some_and(|order| order.contains(&study["method"])))
                && !state
                    .v3
                    .failures
                    .contains_key(&format!("strategy-failure:{id}:{strategy}"))
                && !facts
                    .failures
                    .contains_key(&format!("strategy-failure:{id}:{strategy}"));
            facts
                .eligibility
                .push(json!({"node_id":id,"strategy":strategy,"eligible":eligible,
                "rank":ranking.as_ref().and_then(|r|r["order"].as_array()?.iter().position(|item|item==strategy)),
                "defects":if eligible {vec![]} else if !pins_ok{vec!["study_digest_mismatch"]}else if !claim_ok{vec!["claim_mismatch"]}else {vec!["missing_or_invalid_opening"]}}));
        }
    }
    Ok(facts)
}

pub(super) fn new_failures(
    root: &Path,
    state: &ControllerState,
) -> CoreResult<BTreeMap<String, reassessment::FailureObservation>> {
    let mut result = BTreeMap::new();
    for (id, failure) in observe_plans(root, state)?.failures {
        if !state.v3.failures.contains_key(&id) {
            result.insert(
                id,
                reassessment::FailureObservation {
                    failure_seq: state.revision + 1,
                    failure,
                },
            );
        }
    }
    Ok(result)
}

fn strategy_summary(
    state: &ControllerState,
    facts: PlanningFacts,
) -> CoreResult<reassessment::StrategyContextSummary> {
    // Ordinary move usage does not invalidate a reviewed strategy order.
    // The immutable start and end of the interval still bind its scope.
    let mut side_interval = state.side_interval.clone();
    if let Some(obj) = side_interval.as_mut().and_then(Value::as_object_mut) {
        obj.remove("remaining_moves");
    }
    let mut nodes = state.nodes.clone();
    for node in nodes.values_mut() {
        if let Some(proposal) = state.v3.proposals.get(read_text(&node["proposal_id"])?) {
            node["proposal_digest"] = json!(compute_canonical_digest(proposal)?);
            node["admission"] = proposal.clone();
        }
    }
    for row in &facts.eligibility {
        if row["defects"][0] == "incomplete_historical_studies"
            && let Some(node) = nodes.get_mut(read_text(&row["node_id"])?)
        {
            node["proposal_id"] = Value::Null;
        }
    }
    let mut failures = state.v3.failures.clone();
    for (key, failure) in &facts.failures {
        failures
            .entry(key.clone())
            .or_insert_with(|| reassessment::FailureObservation {
                failure_seq: failure.revision,
                failure: failure.clone(),
            });
    }
    let priorities = &state.v3.priorities;
    let orders = |key: &str| {
        priorities[key]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    Ok(reassessment::StrategyContextSummary {
        deferred_node_ids: priorities["deferred_node_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        obligation_orders: orders("obligation_orders"),
        route_alternative_orders: orders("route_orders"),
        selected_routes: orders("selected_routes"),
        failure_observations: failures,
        evidence_ordinals: state.v3.ordinals.clone(),
        pending_moves: state.v3.pending.iter().cloned().collect(),
        objective_id: state.objective_id.clone(),
        contract_digest: state.contract_digest.clone(),
        revision: state.revision,
        original_claim_digest: Some(compute_canonical_digest(&state.contract["original_claim"])?),
        nodes,
        proposals: state.proposals.clone(),
        accounts: state.accounts.clone(),
        checkpoints: state.checkpoints.clone(),
        acceptances: state.acceptances.clone(),
        retreats: state.retreats.clone(),
        pivot_literature_checks: state.pivot_literature_checks.clone(),
        remaining_obligation_ids: remaining_obligations(state),
        policy_enabled: true,
        assessments: state.v3.assessments.clone(),
        side_interval,
        runs: state.v3.runs.clone(),
        run_interpretations: state.v3.interpretations.clone(),
        moves: state.v3.moves.clone(),
        journal_receipts: facts.journal_receipts,
        journal_observations: facts.journal_observations,
        plan_bindings: facts.bindings,
        native_eligibility: facts.eligibility,
        strategy_failures: facts.failures,
        ..Default::default()
    })
}

pub(super) fn strategy_context(root: &Path, state: &ControllerState) -> CoreResult<Value> {
    let summary = strategy_summary(state, observe_plans(root, state)?)?;
    let mut data = reassessment::build_strategy_context_data(&summary)?;
    data["planning_priorities"] = state.v3.priorities.clone();
    Ok(data)
}

// Isolation descriptors describe the returned artifact. They are deliberately
// outside the unsigned reviewer identity hashed into the blind packet.
pub(super) fn unsigned_spec(spec: &Value) -> Value {
    fn strip(v: &mut Value) {
        match v {
            Value::Array(rows) => rows.iter_mut().for_each(strip),
            Value::Object(obj) => {
                if let Some(r) = obj.get_mut("reviewer").and_then(Value::as_object_mut) {
                    r.remove("isolated_subagent");
                }
                obj.values_mut().for_each(strip);
            }
            _ => {}
        }
    }
    let mut v = spec.clone();
    strip(&mut v);
    v
}

pub(super) struct Authority<'a> {
    pub ctx: &'a LiveAdmissionContext<'a>,
    pub state: &'a ControllerState,
    pub spec: &'a Value,
}

fn find_isolation<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
    match value {
        Value::Array(rows) => rows.iter().find_map(|r| find_isolation(r, id)),
        Value::Object(obj) if value["attestation_id"] == id => obj.get("isolated_subagent"),
        Value::Object(obj) => obj.values().find_map(|r| find_isolation(r, id)),
        _ => None,
    }
}

impl reassessment::ProspectiveReviewVerifier for Authority<'_> {
    fn verify(
        &self,
        req: &reassessment::ProspectiveReviewAttestationRequest<'_>,
    ) -> CoreResult<reassessment::VerifiedProspectiveReviewStanding> {
        let review = req.review;
        let packet = req.packet;
        let reviewer_id = read_text(&review["reviewer"]["actor_id"])?;
        let attestation_id = read_text(&review["reviewer"]["attestation_id"])?;
        let target = read_text(&packet["target_id"])?;
        let sha = read_text(&packet["packet_sha256"])?;
        let role = read_text(&packet["packet"]["spec"]["kind"])?;
        let mut bound = review.clone();
        bound["reviewer"]["id"] = json!(reviewer_id);
        bound["blocking_objections"] = json!([]);
        bound["kind"] = json!(role);
        bound["target_id"] = json!(target);
        let (proof, assignment_id, subagent_id) = if attestation_id
            .starts_with(ISOLATED_SAME_FAMILY_ATTESTATION_PREFIX_STR)
        {
            let iso = find_isolation(self.spec, attestation_id)
                .ok_or_else(|| CoreError::Validation("isolated review evidence required".into()))?;
            bound["reviewer"]["isolated_subagent"] = iso.clone();
            let observed = verify_isolated_same_family_review_evidence_with_packet(
                self.ctx.workspace_root,
                self.state,
                &bound,
                target,
                Some(sha),
            )?;
            let path = read_text(&observed["artifact_path"])?;
            let raw = crate::fs_atomic::read_confined_regular_file(self.ctx.workspace_root, path)?
                .ok_or_else(|| CoreError::Validation("missing review artifact".into()))?;
            let envelope = parse_strict_json(
                std::str::from_utf8(&raw).map_err(|e| CoreError::Json(e.to_string()))?,
                DEFAULT_JSON_MAX_DEPTH,
            )?;
            require(
                observed["artifact_sha256"] == compute_sha256_hex(&raw)
                    && envelope["findings"] == review["findings"],
                "isolated review findings mismatch",
            )?;
            (
                read_text(&observed["artifact_sha256"])?.to_owned(),
                None,
                Some(read_text(&observed["subagent_id"])?.to_owned()),
            )
        } else {
            require(
                attestation_id.starts_with("review-assignment:"),
                "independent review attestation required",
            )?;
            let resolver = self
                .ctx
                .resolver
                .ok_or_else(|| CoreError::Validation("missing pinned review resolver".into()))?;
            let lookup = AttestationLookup {
                attestation_id,
                reviewer_id,
                role,
                target_id: target,
                objective_id: &self.state.objective_id,
                checkpoint_sha256: "",
                packet_sha256: sha,
                contract_digest: &self.state.contract_digest,
                require_strict_envelope: true,
            };
            let verified = resolver.resolve_review_attestation(&lookup)?;
            verify_review_against_attestation_output(
                &bound,
                &verified,
                &lookup,
                "prospective review",
            )?;
            require(
                verified.output_packet_sha256.as_deref() == Some(sha),
                "stale prospective review",
            )?;
            (
                verified.output_digest.ok_or_else(|| {
                    CoreError::Validation("missing verified review output".into())
                })?,
                Some(verified.assignment_id),
                None,
            )
        };
        require(
            !self.state.v3.proofs.contains(&proof)
                && !self.state.v3.proofs.contains(attestation_id)
                && !self.state.reviews.values().any(|r| {
                    r["reviewer"]["attestation_id"] == attestation_id
                        || r["reviewer"]["isolated_subagent"]["artifact_sha256"] == proof
                }),
            "reused review attestation",
        )?;
        Ok(reassessment::VerifiedProspectiveReviewStanding {
            packet_sha256: sha.into(),
            review_sha256: compute_canonical_digest(review)?,
            reviewer_id: reviewer_id.into(),
            attestation_id: attestation_id.into(),
            proof_digest: proof,
            assignment_id,
            subagent_id,
        })
    }

    fn verify_foundation_against_store(
        &self,
        f: &Value,
    ) -> CoreResult<computation::VerifiedFoundationSnapshot> {
        let snap = self
            .ctx
            .associated_store_snap
            .ok_or_else(|| CoreError::Validation("missing pinned foundation store".into()))?;
        let workspace = read_text(&f["workspace"])?;
        let root = fs::canonicalize(self.ctx.attack_root.join(workspace))
            .map_err(|e| CoreError::format_io(self.ctx.attack_root, e))?;
        let store = ResearchStore::open(&root, false)?;
        let digest = compute_canonical_digest(&json!(snap))?;
        require(
            compute_canonical_digest(&json!(store.load_snapshot()?))? == digest,
            "foundation workspace changed",
        )?;
        let preparation = snap
            .records
            .values()
            .flat_map(|rows| rows.values())
            .map(|row| &row.value)
            .find(|r| {
                r["profile"] == f["profile"]
                    && r["claim_binding"] == f["claim_binding"]
                    && compute_canonical_digest(r).is_ok_and(|d| f["preparation_digest"] == d)
            })
            .ok_or_else(|| CoreError::Validation("missing pinned preparation record".into()))?;
        Ok(computation::VerifiedFoundationSnapshot {
            workspace: workspace.into(),
            profile: read_text(&preparation["profile"])?.into(),
            revision: snap.revision,
            snapshot_digest: digest,
            preparation_digest: compute_canonical_digest(preparation)?,
            claim_binding: preparation["claim_binding"].clone(),
        })
    }
}

pub(super) fn record_standings(state: &mut ControllerState, v: &Value) -> CoreResult<()> {
    if let Some(rows) = v.as_array() {
        for row in rows {
            record_standings(state, row)?;
        }
    }
    if let Some(obj) = v.as_object() {
        for (key, row) in obj {
            if key.ends_with("_standing") && row["proof_digest"].is_string() {
                require(
                    state
                        .v3
                        .proofs
                        .insert(reassessment::read_digest(&row["proof_digest"])?.into())
                        && state
                            .v3
                            .proofs
                            .insert(read_text(&row["attestation_id"])?.into()),
                    "duplicate review attestation",
                )?;
            } else {
                record_standings(state, row)?;
            }
        }
    }
    Ok(())
}

pub(super) fn prepare_scientific(
    auth: &Authority<'_>,
    command: &str,
    target: Option<&str>,
) -> CoreResult<Value> {
    let root = auth.ctx.attack_root;
    let state = auth.state;
    let facts = observe_plans(root, state)?;
    let mut summary = strategy_summary(state, facts)?;
    let current = reassessment::build_strategy_context_data(&summary)?;
    let authority = reassessment::ProspectiveReviewContext {
        current: &current,
        base_root: root,
        verifier: auth,
    };
    let spec = unsigned_spec(auth.spec);
    if state.v3.history.is_some() && state.nodes.is_empty() {
        require(
            command == "adopt" && spec.get("historical_migration").is_some(),
            "historical migration required",
        )?;
    }
    let mut event = match command {
        "reassess" => {
            let authors = state
                .nodes
                .values()
                .filter_map(|n| {
                    state
                        .proposals
                        .get(n["proposal_id"].as_str()?)?
                        .get("author")
                })
                .cloned()
                .collect::<Vec<_>>();
            let mut result = reassessment::validate_and_apply_reassess_verified(
                &mut summary,
                &spec,
                &state.contract["original_claim"],
                &authors,
                root,
                auth,
            )?;
            result["record"] = json!(summary.assessments.last());
            result
        }
        "adopt" => computation::validate_and_apply_adopt_verified(
            &spec,
            root,
            &mut state.v3.imports.clone(),
            &authority,
        )?,
        _ => {
            let id = target.ok_or_else(|| CoreError::Usage("node required".into()))?;
            let mut node = execution_node(state, id)?;
            if command == "amend-computation" {
                audit_support(root, state, &mut node, auth.ctx.verifier_dir)?;
                computation::validate_and_apply_amend_computation_verified(
                    &node,
                    &spec,
                    &node["admission"],
                    &mut state.v3.computations.clone(),
                    &authority,
                )?
            } else {
                computation::validate_and_apply_amend_foundation_verified(
                    &node,
                    &spec,
                    &mut state.v3.foundations.clone(),
                    &mut state.v3.selection.clone(),
                    &authority,
                )?
            }
        }
    };
    event["spec_digest"] = json!(compute_canonical_digest(auth.spec)?);
    if let Some(inputs) = spec
        .get("inputs")
        .or_else(|| spec.pointer("/historical_migration/inputs"))
    {
        event["captured_inputs"] = json!(reassessment::verify_and_capture_prospective_inputs(
            root,
            read_list(inputs)?
        )?);
    }
    Ok(event)
}

pub(super) fn apply_scientific(
    state: &mut ControllerState,
    command: &str,
    target: Option<&str>,
    spec: &Value,
    admission: &Value,
) -> CoreResult<Value> {
    require(
        admission["spec_digest"] == compute_canonical_digest(spec)?,
        "scientific event binding mismatch",
    )?;
    let mut result = admission.clone();
    if command == "adopt" {
        if let Some(history) = &state.v3.history
            && state.nodes.is_empty()
        {
            require(
                admission["history"] == *history
                    && admission["subject"] == spec["historical_migration"]["subject"]
                    && admission["subject"]["snapshot_digest"] == history["document_digest"],
                "historical migration mismatch",
            )?;
            let mut node = admission["node"].clone();
            let pid = read_text(&node["proposal_id"])?.to_owned();
            let id = read_text(&node["id"])?.to_owned();
            let proposal = history["proposals"][&pid]["record"].clone();
            require(
                proposal == node["admission"]
                    && admission["review_standing"]["review_sha256"]
                        == compute_canonical_digest(&admission["review"])?,
                "historical admission changed",
            )?;
            node["method"] = proposal["method"].clone();
            node["category"] = proposal["category"].clone();
            node["authors"] = json!([]);
            state.accounts = BTreeMap::deserialize(&admission["accounts"])
                .map_err(|e| CoreError::Json(e.to_string()))?;
            state.v3.proposals.insert(pid.clone(), proposal.clone());
            let mut p = proposal;
            p["status"] = json!("admitted");
            p["slug"] = node["slug"].clone();
            state.proposals.insert(pid, p);
            for (kind, ids) in [
                ("run", &history["runs"]),
                ("proposal", &history["proposals"]),
                ("account", &admission["accounts"]),
            ] {
                let next = require_obj(ids, "historical records")?
                    .keys()
                    .filter_map(|s| s.split_once('-')?.1.parse::<u64>().ok())
                    .max()
                    .unwrap_or_default()
                    .saturating_add(1);
                state.next_ids.insert(kind.into(), next);
            }
            state.next_ids.insert(
                "node".into(),
                history["operations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|op| op["kind"] == "proposal_admitted")
                    .count() as u64
                    + 1,
            );
            state.nodes.insert(id, node);
            record_standings(
                state,
                &json!({"review_standing":admission["review_standing"]}),
            )?;
            return Ok(result);
        }
        record_standings(state, &admission["observations"])?;
        return apply_imports(state, &unsigned_spec(spec), admission);
    }
    let standing = &admission["review_standing"];
    require(
        standing["review_sha256"] == compute_canonical_digest(&unsigned_spec(spec)["review"])?
            && admission["review"] == unsigned_spec(spec)["review"],
        "review standing mismatch",
    )?;
    record_standings(state, &json!({"review_standing":standing}))?;
    if command == "reassess" {
        let record = reassessment::StoredAssessment::deserialize(&admission["record"])
            .map_err(|e| CoreError::Json(e.to_string()))?;
        require(
            record.assessment == spec["assessment"]
                && record.review_standing == *standing
                && record.review == admission["review"]
                && record.recorded_revision == state.revision + 1
                && record.predecessor_id == state.v3.assessments.last().map(|a| a.id.clone())
                && record.assessment["context_digest"]
                    == compute_canonical_digest(&record.context)?,
            "stale assessment binding",
        )?;
        result["assessment_id"] = json!(record.id);
        result["kind"] = json!("strategies_reassessed");
        state.v3.assessments.push(record);
    } else {
        let id = target.ok_or_else(|| CoreError::Usage("node required".into()))?;
        require(
            admission["subject"]["node_id"] == id
                && admission["digest"] == compute_canonical_digest(&admission["subject"])?,
            "amendment mismatch",
        )?;
        if command == "amend-computation" {
            state.v3.computations.insert(id.into(), result.clone());
        } else {
            let digest = read_text(&result["digest"])?;
            state.v3.selection.insert(id.into(), digest.into());
            state.v3.foundations.insert(digest.into(), result.clone());
        }
    }
    Ok(result)
}

// The event stores only facts needed by the selector. Replay never reads a
// native file, even if a later move, receipt or plan would change the action.
pub(super) fn observe_scheduler(root: &Path, state: &ControllerState) -> CoreResult<Value> {
    let mut locals = BTreeMap::new();
    for (id, node) in &state.nodes {
        if !matches!(node["status"].as_str(), Some("active" | "admitted")) {
            continue;
        }
        let slug = read_text(&node["slug"])?;
        let local = match budget::observe_local_attack(root, slug) {
            Ok(obs) => {
                let mut value = json!(obs);
                value["is_finished"] = json!(obs.is_finished);
                value
            }
            Err(err) => json!({"error":err.to_string()}),
        };
        locals.insert(id, local);
    }
    let mut owned = Vec::new();
    for (id, run) in &state.v3.runs {
        if run["status"] == "reserved" && live_run(root, id)? {
            owned.push(id);
        }
    }
    let context = strategy_context(root, state)?;
    Ok(
        json!({"owned":owned,"local":locals,"plan_bindings":context["plan_bindings"],"eligibility":context["native_eligibility"],"reassessment_required":context["required"],"context_digest":context["context_digest"],"assessment_id":context["assessment_id"]}),
    )
}

pub(super) fn select_next_action(
    state: &ControllerState,
    observations: &Value,
    policy_version: u64,
) -> CoreResult<Value> {
    if policy_version < SEARCH_EVENT_POLICY_VERSION_V3 {
        return compute_next_action_with_policy(state, policy_version);
    }
    let action = |name: &str, mut details: Value| {
        details["action"] = json!(name);
        details["revision"] = json!(state.revision);
        details["objective_id"] = json!(state.objective_id);
        details["proof_status"] = json!(state.proof_status);
        details["execution_status"] = json!(state.execution_status);
        if observations["eligibility"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["defects"][0] == "incomplete_historical_studies")
        }) {
            details["native_eligibility"] = observations["eligibility"].clone();
        }
        Ok(details)
    };
    if matches!(
        state.execution_status.as_str(),
        "ended" | "paused" | "resolved" | "blocked" | "handoff"
    ) {
        return action(&state.execution_status, json!({}));
    }
    if state.stop_count >= MAX_STOP_COUNT {
        return action("paused", json!({}));
    }
    for (id, run) in &state.v3.runs {
        if run["status"] != "terminal" {
            return action(
                if observations["owned"]
                    .as_array()
                    .is_some_and(|a| a.contains(&json!(id)))
                {
                    "execution_pending"
                } else {
                    "reconcile_run"
                },
                json!({"run_id":id,"node_id":run["node_id"]}),
            );
        }
    }
    for (id, run) in &state.v3.runs {
        if !run["computation_digest"].is_null() && !state.v3.interpretations.contains_key(id) {
            return action(
                "interpret_run",
                json!({"run_id":id,"node_id":run["node_id"]}),
            );
        }
    }
    if let Some(key) = state.v3.pending.first() {
        return action(
            "reconcile_move",
            json!({"move_id":key,"node_id":state.v3.moves[key]["node_id"],"pending_append":state.v3.intent.is_some()}),
        );
    }
    for (id, event) in &state.v3.interpretations {
        if matches!(
            event["interpretation"]["classification"].as_str(),
            Some("proof_candidate" | "counterexample_candidate")
        ) {
            let owner = &state.v3.runs[id]["node_id"];
            let reservation = &state.v3.runs[id]["reservation"];
            let movement = &state.v3.moves[read_text(&reservation["reservation_id"])?];
            let candidate = state.checkpoints.iter().rev().find(|(_, cp)| {
                cp["node_id"] == *owner
                    && (cp["origin"]["run_id"] == *id
                        || cp["origin"]["kind"] == "journal_move"
                            && cp["origin"]["move"] == movement["move"])
            });
            if candidate.is_none_or(|(_, cp)| cp["kind"] == "hypothesis") {
                let step = if reservation["kind"] == "command" {
                    "verification"
                } else {
                    "snapshot"
                };
                return action(
                    "prepare_result",
                    json!({"node_id":owner,"run_id":id,"move_id":reservation["reservation_id"],"checkpoint_id":candidate.map(|(key,_)|key),"step":step}),
                );
            }
        }
    }
    for (id, cp) in &state.checkpoints {
        if is_accepted(state, id) || cp["kind"] == "hypothesis" {
            continue;
        }
        if cp["result_candidate"].is_null()
            && find_approving_result_review(state, id).is_some()
            && !state
                .checkpoints
                .values()
                .any(|c| c["supersedes_checkpoint_id"] == *id)
        {
            return action(
                "prepare_result",
                json!({"node_id":cp["node_id"],"checkpoint_id":id,"step":"recheckpoint"}),
            );
        }
        if let Some(step) = cp["node_id"]
            .as_str()
            .and_then(|nid| state.nodes.get(nid))
            .and_then(|node| node["result_action"].as_str())
            .filter(|s| matches!(*s, "verification" | "snapshot"))
        {
            return action(
                "prepare_result",
                json!({"node_id":cp["node_id"],"checkpoint_id":id,"step":step}),
            );
        }
    }
    if let Some(id) = pending_results(state).first().copied() {
        let step = if state.checkpoints[id]["result_candidate"].is_null() {
            "recheckpoint"
        } else if find_approving_result_review(state, id).is_some() {
            "acceptance"
        } else {
            "review"
        };
        return action(
            "prepare_result",
            json!({"checkpoint_id":id,"node_id":state.checkpoints[id]["node_id"],"step":step}),
        );
    }
    let root_ready = match compute_root_support_with_policy(state, policy_version) {
        Ok(w) => w.is_some(),
        Err(e) if is_evidence_conflict_error(&e) => false,
        Err(e) => return Err(e),
    };
    let standalone_open = state.nodes.values().any(|n| {
        n["category"] == "standalone"
            && !matches!(n["status"].as_str(), Some("retreated" | "finished"))
    });
    if root_ready && !standalone_open {
        return action("finalize_root", json!({}));
    }
    let active = state.nodes.iter().find(|(_, n)| n["status"] == "active");
    let order = state
        .v3
        .assessments
        .last()
        .and_then(|a| a.assessment["strategy_order"].as_array());
    let available = |id: &str, n: &Value, strategy: &Value| {
        let a = &state.accounts[n["account_id"].as_str().unwrap_or_default()];
        matches!(n["status"].as_str(), Some("active" | "admitted"))
            && active.is_none_or(|(key, _)| key == id)
            && (!root_ready || n["category"] == "standalone")
            && interval_allows(state, n)
            && count(&a["used_moves"]) < count(&a["limits"]["max_moves"])
            && a["successor_account_id"].is_null()
            && eligible(observations, id, strategy)
            && state.historical_usage != "unknown"
            && !state.v3.priorities["deferred_node_ids"]
                .as_array()
                .is_some_and(|rows| rows.contains(&json!(id)))
    };
    let ordered = order.and_then(|rows| {
        rows.iter().find(|r| {
            r["node_id"]
                .as_str()
                .and_then(|id| state.nodes.get(id).map(|n| (id, n)))
                .is_some_and(|(id, n)| available(id, n, &r["strategy"]))
        })
    });
    let strategy_for = |id: &str| {
        ordered
            .filter(|row| row["node_id"] == id)
            .map(|row| &row["strategy"])
            .or_else(|| {
                observations["eligibility"]
                    .as_array()?
                    .iter()
                    .filter(|row| row["node_id"] == id && row["eligible"] == true)
                    .min_by_key(|row| row["rank"].as_u64().unwrap_or(u64::MAX))
                    .map(|row| &row["strategy"])
            })
            .unwrap_or(&Value::Null)
    };
    let preferred = ordered
        .and_then(|r| r["node_id"].as_str())
        .or_else(|| state.side_interval.as_ref()?.get("target")?.as_str());
    let candidate = active
        .or_else(|| {
            preferred
                .and_then(|id| state.nodes.get_key_value(id))
                .filter(|(id, n)| available(id, n, strategy_for(id)))
        })
        .or_else(|| {
            state
                .nodes
                .iter()
                .filter(|(id, n)| available(id, n, strategy_for(id)))
                .min_by_key(|(id, n)| {
                    let ob = n["obligation_id"].as_str().unwrap_or_default();
                    let route = state.v3.priorities["selected_routes"][ob]
                        .as_str()
                        .unwrap_or_default();
                    let position = |list: &Value| {
                        list.as_array()
                            .and_then(|rows| rows.iter().position(|v| v == *id))
                            .unwrap_or(usize::MAX)
                    };
                    (
                        position(&state.v3.priorities["obligation_orders"][ob]),
                        position(&state.v3.priorities["route_orders"][route]),
                    )
                })
        });
    if let Some((id, node)) = candidate {
        let local = &observations["local"][id];
        let mut details = json!({"node_id":id,"slug":node["slug"],"local":local});
        if local["is_finished"] == true || local.get("error").is_some() {
            return action("reconcile", details);
        }
        if local["budget"]["cashout_due"] == true || local["cashout_action"].is_string() {
            details["step"] = local["cashout_action"].clone();
            return action("local_cashout", details);
        }
    }
    if observations["reassessment_required"] == true {
        return action(
            "reassess_strategies",
            json!({"context_digest":observations["context_digest"],"previous_assessment_id":observations["assessment_id"]}),
        );
    }
    if let Some((id, node)) = candidate {
        let account = &state.accounts[read_text(&node["account_id"])?];
        if available(id, node, strategy_for(id))
            && remaining_moves(state) > 0
            && interval_allows(state, node)
            && account["used_moves"].as_u64() < account["limits"]["max_moves"].as_u64()
            && (order.is_none() || ordered.is_some_and(|r| r["node_id"] == *id))
        {
            return action(
                "execute_node",
                json!({"node_id":id,"slug":node["slug"],"budget":observations["local"][id]["budget"],"strategy":strategy_for(id)}),
            );
        }
    }
    action(
        "replan",
        json!({"native_eligibility":observations["eligibility"]}),
    )
}

pub(super) fn execution_node(state: &ControllerState, id: &str) -> CoreResult<Value> {
    let mut node = state
        .nodes
        .get(id)
        .cloned()
        .ok_or_else(|| CoreError::Validation(format!("unknown node '{id}'")))?;
    let proposal = state
        .v3
        .proposals
        .get(read_text(&node["proposal_id"])?)
        .ok_or_else(|| CoreError::Validation("missing original proposal".into()))?;
    let account = &state.accounts[read_text(&node["account_id"])?];
    node["claim_digest"] = json!(compute_canonical_digest(&node["claim"])?);
    node["proposal_digest"] = json!(compute_canonical_digest(proposal)?);
    node["admission"] = proposal.clone();
    if let Some((key, _)) = state
        .v3
        .moves
        .iter()
        .filter(|(key, m)| m["node_id"] == id && state.v3.pending.contains(*key))
        .max_by_key(|(_, m)| m["move"].as_u64())
    {
        node["reservation_id"] = json!(key);
    }
    node["historical_usage"] = json!(state.historical_usage);
    node["pending_work"] = json!(
        state
            .v3
            .runs
            .iter()
            .any(|(run_id, run)| run["node_id"] == id
                && (run["status"] != "terminal"
                    || (!run["computation_digest"].is_null()
                        && !state.v3.interpretations.contains_key(run_id))))
    );
    node["remaining_runs"] = json!(
        account["limits"]["max_runs"]
            .as_u64()
            .unwrap_or_default()
            .saturating_sub(account["used_runs"].as_u64().unwrap_or_default())
    );
    node["computation"] = state
        .v3
        .computations
        .get(id)
        .map_or(&proposal["computation"], |v| &v["subject"]["computation"])
        .clone();
    if let Some(event) = state
        .v3
        .selection
        .get(id)
        .and_then(|key| state.v3.foundations.get(key))
    {
        node["foundation"] = event["subject"]["foundation"].clone();
    }
    let approvers:Vec<_>=node["approval_review_ids"].as_array().into_iter().flatten().filter_map(|id|state.reviews.get(id.as_str()?))
        .map(|r|json!({"actor_id":r["reviewer"]["id"],"attestation_id":r["reviewer"]["attestation_id"]})).collect();
    node["basis_context"] = json!({"objective_id":state.objective_id,"reviews":state.reviews,"contract":state.contract,"independent_approvers":approvers,"obligations":state.obligations,
        "routes":state.routes,"checkpoints":state.checkpoints,"acceptances":state.acceptances,"audited_acceptance_ids":[]});
    Ok(node)
}

fn check_run_root(root: &Path, run: &Value) -> CoreResult<()> {
    let id = read_text(&run["run_id"])?;
    let canonical = fs::canonicalize(root).map_err(|e| CoreError::format_io(root, e))?;
    require(
        run["reservation"]["output_root"]
            == json!(canonical.join(".search/runs").join(id).join("output")),
        "unconfined run output",
    )
}

pub(super) fn audit_run(root: &Path, state: &ControllerState, run: &Value) -> CoreResult<()> {
    require(run["status"] == "terminal", "unresolved run")?;
    check_run_root(root, run)?;
    let node = execution_node(state, read_text(&run["node_id"])?)?;
    computation::audit_terminal_result(run, &node, true)?;
    Ok(())
}

pub(super) fn interpret(
    state: &ControllerState,
    target: Option<&str>,
    spec: &Value,
    live: Option<&Path>,
) -> CoreResult<(String, Value)> {
    let id = target.ok_or_else(|| CoreError::Usage("interpret requires run_id".into()))?;
    let run = state
        .v3
        .runs
        .get(id)
        .ok_or_else(|| CoreError::Validation(format!("unknown run '{id}'")))?;
    require(
        !state.v3.interpretations.contains_key(id),
        "run already interpreted",
    )?;
    let node = execution_node(state, read_text(&run["node_id"])?)?;
    let obligations: Vec<_> = remaining_obligations(state).into_iter().collect();
    let event = if let Some(root) = live {
        check_run_root(root, run)?;
        computation::validate_interpret_spec(run, &node["computation"], &node, &obligations, spec)?
    } else {
        computation::validate_interpret_binding(
            run,
            &node["computation"],
            &node,
            &obligations,
            spec,
            false,
        )?
    };
    Ok((id.to_owned(), event))
}

fn check_run_capacity(state: &ControllerState, node: &Value, count: u64) -> CoreResult<()> {
    require(
        node["status"] == "active" && state.execution_status == "running",
        "run requires an active node",
    )?;
    require(
        state.v3.runs.iter().all(|(id, r)| {
            r["status"] == "terminal"
                && (r["computation_digest"].is_null() || state.v3.interpretations.contains_key(id))
        }),
        "unresolved run",
    )?;
    require(
        node["remaining_runs"]
            .as_u64()
            .is_some_and(|remaining| remaining >= count),
        "max_runs account budget exhausted",
    )?;
    require(
        state.used_runs.checked_add(count).is_some_and(|total| {
            total
                <= state.contract["resource_policy"]["max_total_runs"]
                    .as_u64()
                    .unwrap_or(u64::MAX)
        }),
        "max_total_runs budget exhausted",
    )
}

fn audit_support(
    root: &Path,
    state: &ControllerState,
    node: &mut Value,
    verifier_dir: Option<&Path>,
) -> CoreResult<()> {
    let mut audited = Vec::new();
    let graph = &node["basis_context"];
    let support = computation::build_computation_support_projection(
        &graph["acceptances"],
        &graph["checkpoints"],
        &graph["routes"],
    );
    for (key, a) in &state.acceptances {
        if a["status"] == "accepted"
            && !standalone_acceptance(state, a)
            && support.checkpoint(key).is_ok()
        {
            verify_acceptance_live_step_evidence(root, state, key, a, None, verifier_dir)?;
            audited.push(key);
        }
    }
    node["basis_context"]["audited_acceptance_ids"] = json!(audited);
    Ok(())
}

pub(super) fn validate_admitted_support(
    root: &Path,
    state: &ControllerState,
    id: &str,
    dir: Option<&Path>,
) -> CoreResult<()> {
    let mut node = execution_node(state, id)?;
    let account = &state.accounts[read_text(&node["account_id"])?];
    if let Some(cp) = account["renewal_basis"].as_str() {
        let (key, a) = state
            .acceptances
            .iter()
            .find(|(_, a)| a["status"] == "accepted" && a["checkpoint_id"] == cp)
            .ok_or_else(|| CoreError::Validation("renewal basis invalidated".into()))?;
        verify_acceptance_live_step_evidence(root, state, key, a, None, dir)?;
    }
    if !node["computation"].is_null() {
        audit_support(root, state, &mut node, dir)?;
        computation::validate_basis_context(&node["computation"], &node["admission"], &node)?;
    }
    Ok(())
}

fn run_node(
    root: &Path,
    state: &ControllerState,
    id: &str,
    spec: &Value,
    verifier_dir: Option<&Path>,
) -> CoreResult<Value> {
    let mut node = execution_node(state, id)?;
    let key = read_text(&node["reservation_id"])
        .map_err(|_| CoreError::Validation("run requires outstanding reservation".into()))?;
    let mv = &state.v3.moves[key];
    let observations = observe_scheduler(root, state)?;
    validate_reservation(state, id, mv, &observations, false)?;
    require(
        node["status"] == "active"
            && state.execution_status == "running"
            && state.v3.intent.is_none()
            && state.historical_usage != "unknown"
            && pending_results(state).is_empty()
            && state.accounts[read_text(&node["account_id"])?]["successor_account_id"].is_null()
            && (mv["purpose"] == node["admission"]["task"]
                || mv["purpose"] == spec["kind"]
                || mv["purpose"]
                    == if spec["kind"] == "command" {
                        "research"
                    } else {
                        "verification"
                    }),
        "run authorization unavailable",
    )?;
    let slug = read_text(&node["slug"])?;
    require(
        mv["problem_digest"]
            == compute_sha256_hex(&read_regular_file(&root.join(slug).join("problem.json"))?),
        "reserved problem changed",
    )?;
    if state
        .v3
        .studies
        .contains_key(read_text(&node["proposal_id"])?)
    {
        verify_studies(root, &node["admission"], false)?;
    }
    if spec["kind"] == "lean" {
        node["toolchain_inventory"] =
            computation::resolve_live_lean_toolchain_inventory(root, slug)?;
    }
    node["strategy_context_digest"] = observations["context_digest"].clone();
    node["purpose"] = mv["purpose"].clone();
    if !node["computation"].is_null() {
        audit_support(root, state, &mut node, verifier_dir)?;
        computation::validate_basis_context(&node["computation"], &node["admission"], &node)?;
    }
    Ok(node)
}

pub(super) fn prepare_run(
    root: &Path,
    state: &ControllerState,
    target: Option<&str>,
    spec: &Value,
    auth: &Authority<'_>,
) -> CoreResult<computation::PreparedRun> {
    let id = target.ok_or_else(|| CoreError::Usage("run requires node_id".into()))?;
    let node = run_node(root, state, id, spec, auth.ctx.verifier_dir)?;
    check_run_capacity(state, &node, if spec["kind"] == "lean" { 2 } else { 1 })?;
    let runs = root.join(".search/runs");
    if runs.exists() {
        computation::cleanup_orphan_staging_dirs(&runs)?;
    }
    let current = strategy_context(root, state)?;
    let authority = reassessment::ProspectiveReviewContext {
        current: &current,
        base_root: root,
        verifier: auth,
    };
    let run_id = format!("run-{:06}", state.next_ids["run"]);
    computation::validate_run_spec_and_prepare_snapshot_verified(
        root,
        &node,
        &unsigned_spec(spec),
        &run_id,
        &authority,
    )
}

pub(super) fn live_run(root: &Path, id: &str) -> CoreResult<bool> {
    let path = root.join(".search/runs").join(id).join("controller.lock");
    if !path.exists() {
        return Ok(false);
    }
    let file = fs::File::open(&path).map_err(|e| CoreError::format_io(&path, e))?;
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(CoreError::format_io(&path, e)),
    }
}

fn reload(root: &Path) -> CoreResult<(TreeDocument, ControllerState)> {
    let doc = serde_json::from_value(read_strict_json_file(&root.join(".search/tree.json"))?)
        .map_err(|e| CoreError::Json(e.to_string()))?;
    let state = replay_existing_tree(&doc)?;
    Ok((doc, state))
}

pub(super) fn launch_run(
    ctx: &LiveAdmissionContext<'_>,
    spec: &Value,
    prepared: computation::PreparedRun,
) -> CoreResult<(u64, Value)> {
    let root = ctx.attack_root;
    let lock = root.join(".search/tree.lock");
    let id = read_text(&prepared.reservation()["id"])?.to_owned();
    let mut settled = None;
    let settle = |receipt: &Value| -> CoreResult<()> {
        let _lock = acquire_lock_file(&lock)?;
        let (mut doc, mut state) = reload(root)?;
        let result = commit_reconciliation(
            root,
            &mut doc,
            &mut state,
            json!({"run_receipts":[receipt]}),
        )?;
        settled = Some((state.revision, result["run_receipts"][0].clone()));
        Ok(())
    };
    let launched = computation::execute_controlled_run_with_settlement(
        prepared,
        |run, identity, check| {
            let _lock = acquire_lock_file(&lock)?;
            let (_, state) = reload(root)?;
            let pending = &state.v3.runs[&id];
            require(
                pending["status"] == "reserved"
                    && pending["reservation"] == *run
                    && identity["token"] == run["token"],
                "launcher reservation changed",
            )?;
            let node = run_node(
                root,
                &state,
                read_text(&run["node_id"])?,
                spec,
                ctx.verifier_dir,
            )?;
            let store_root = resolve_parent_research_store_root(root, Some(ctx.workspace_root));
            let _store_lock = store_root
                .as_ref()
                .map(|p| acquire_lock_file(&p.join(".exactory/store-v2.lock")))
                .transpose()?;
            if let Some(snapshot) = ctx.associated_store_snap {
                let path = store_root
                    .as_ref()
                    .ok_or_else(|| CoreError::Validation("missing pinned store".into()))?;
                require(
                    json!(ResearchStore::open(path, false)?.load_snapshot()?) == json!(snapshot),
                    "store changed before launch",
                )?;
            }
            if let Some(f) = node
                .get("foundation")
                .or_else(|| node["admission"].get("foundation"))
                .filter(|f| !f.is_null())
            {
                let auth = Authority {
                    ctx,
                    state: &state,
                    spec,
                };
                let current = strategy_context(root, &state)?;
                computation::verify_foundation_against_store(
                    f,
                    &node,
                    &reassessment::ProspectiveReviewContext {
                        current: &current,
                        base_root: root,
                        verifier: &auth,
                    },
                )?;
            }
            require(
                (run["kind"] != "lean"
                    || node["toolchain_inventory"] == run["toolchain_inventory"])
                    && node["strategy_context_digest"] == run["strategy_context_digest"]
                    && node["reservation_id"] == run["reservation_id"],
                "launch context changed",
            )?;
            check()?;
            write_canonical_file(
                &root.join(".search/runs").join(&id).join("authorized.json"),
                identity,
                false,
            )?;
            Ok(read_text(&run["token"])?.into())
        },
        settle,
    );
    if let Some(result) = settled {
        return Ok(result);
    }
    let _lock = acquire_lock_file(&lock)?;
    let (mut doc, mut state) = reload(root)?;
    let pending = &state.v3.runs[&id];
    let receipt = recover_run(root, pending)?;
    let result = commit_reconciliation(
        root,
        &mut doc,
        &mut state,
        json!({"run_receipts":[receipt]}),
    )?;
    launched?;
    Ok((state.revision, result["run_receipts"][0].clone()))
}

pub(super) fn reserve_run(
    state: &mut ControllerState,
    target: Option<&str>,
    spec: &Value,
    reservation: &Value,
) -> CoreResult<Value> {
    let id = target.ok_or_else(|| CoreError::Usage("run requires node_id".into()))?;
    let node = execution_node(state, id)?;
    let units = if spec["kind"] == "lean" { 2 } else { 1 };
    check_run_capacity(state, &node, units)?;
    let run_id = alloc_id(state, "run");
    let computation_digest = if node["computation"].is_null() {
        Value::Null
    } else {
        json!(compute_canonical_digest(&node["computation"])?)
    };
    require(
        reservation["id"] == run_id
            && reservation["reserved_units"] == units
            && reservation["node_id"] == id
            && reservation["kind"] == spec["kind"]
            && reservation["spec_digest"] == compute_canonical_digest(&unsigned_spec(spec))?
            && reservation["reservation_id"] == node["reservation_id"]
            && node["reservation_id"].is_string()
            && reservation["account_id"] == node["account_id"]
            && reservation["task"] == node["admission"]["task"]
            && reservation["computation_digest"] == computation_digest,
        "run reservation binding mismatch",
    )?;
    if spec["kind"] == "lean" {
        require(
            reservation["toolchain_inventory"].is_object()
                && reservation["toolchain_inventory_digest"] == spec["toolchain_inventory_digest"]
                && reservation["toolchain_inventory_digest"]
                    == compute_canonical_digest(&reservation["toolchain_inventory"])?,
            "Lean toolchain inventory mismatch",
        )?;
    }
    reassessment::read_digest(&reservation["token"])?;
    record_standings(
        state,
        &json!({"input_review_standing":reservation["input_review_standing"]}),
    )?;
    let account = state
        .accounts
        .get_mut(read_text(&node["account_id"])?)
        .ok_or_else(|| CoreError::Validation("missing run account".into()))?;
    account["reserved_runs"] = json!(units);
    let pending = json!({"status":"reserved","run_id":run_id,"node_id":id,"reserved_units":units,"reservation":reservation});
    state.v3.runs.insert(run_id, pending.clone());
    Ok(pending)
}

pub(super) fn settle_run(state: &mut ControllerState, receipt: &Value) -> CoreResult<Value> {
    let id = read_text(&receipt["run_id"])?;
    let pending = state
        .v3
        .runs
        .get(id)
        .ok_or_else(|| CoreError::Validation(format!("unknown run '{id}'")))?;
    let reservation = &pending["reservation"];
    let recovered = pending["status"] == "indeterminate" && receipt["status"] == "terminal";
    require(
        (pending["status"] == "reserved" || recovered)
            && receipt["reservation"] == *reservation
            && receipt["token"] == reservation["token"]
            && receipt["computation_digest"] == reservation["computation_digest"]
            && receipt["proof_credit"] == false,
        "run receipt binding mismatch",
    )?;
    let reserved = reservation["reserved_units"].as_u64().unwrap_or_default();
    let charge = receipt["charged_units"]
        .as_u64()
        .ok_or_else(|| CoreError::Validation("missing charged_units".into()))?;
    let mut record = receipt.clone();
    record["node_id"] = pending["node_id"].clone();
    let node = execution_node(state, read_text(&record["node_id"])?)?;
    match read_text(&record["status"])? {
        "indeterminate" => require(
            charge == reserved
                && record["success"] == false
                && record["termination"] == "indeterminate",
            "invalid indeterminate charge",
        )?,
        "terminal" => {
            let success = computation::audit_terminal_result(&record, &node, false)?;
            require(
                record["success"] == success && charge <= reserved,
                "invalid terminal success or charge",
            )?;
        }
        _ => return Err(CoreError::Validation("invalid run receipt status".into())),
    }
    let account = state
        .accounts
        .get_mut(read_text(&reservation["account_id"])?)
        .ok_or_else(|| CoreError::Validation("missing run account".into()))?;
    // An indeterminate launch already consumed the entire reservation.
    // A recovered original receipt replaces that charge without a second debit.
    let debited = if recovered { reserved } else { 0 };
    require(
        account["reserved_runs"] == reserved - debited,
        "run accounting mismatch",
    )?;
    let settle = |used: u64| computation::settled_run_usage(used, pending, receipt);
    account["reserved_runs"] = json!(0);
    account["used_runs"] = json!(settle(account["used_runs"].as_u64().unwrap_or_default())?);
    state.used_runs = settle(state.used_runs)?;
    state
        .v3
        .ordinals
        .insert(format!("run:{id}"), state.revision + 1);
    state.v3.runs.insert(id.to_owned(), record.clone());
    Ok(record)
}

// A missing receipt after a committed reservation must never cause a second
// launch. Charge the full reservation until the outcome can be established.
pub(super) fn recover_run(root: &Path, pending: &Value) -> CoreResult<Value> {
    let id = read_text(&pending["run_id"])?;
    let mut found = None;
    for name in ["terminal", "indeterminate"] {
        if let Some(raw) = crate::fs_atomic::read_confined_regular_file(
            root,
            &format!(".search/runs/{id}/{name}.json"),
        )? {
            let receipt = parse_strict_json(
                std::str::from_utf8(&raw).map_err(|e| CoreError::Json(e.to_string()))?,
                DEFAULT_JSON_MAX_DEPTH,
            )?;
            require(
                receipt["run_id"] == id && receipt["status"] == name,
                "recovery_conflict: invalid receipt identity",
            )?;
            let mut receipt = receipt;
            receipt["node_id"] = pending["node_id"].clone();
            require(
                receipt["reservation"] == pending["reservation"]
                    && receipt["token"] == pending["reservation"]["token"],
                "recovery_conflict: competing run receipts",
            )?;
            if name == "indeterminate" {
                require(
                    receipt["termination"] == "indeterminate"
                        && receipt["charged_units"] == pending["reservation"]["reserved_units"]
                        && receipt["success"] == false
                        && receipt["proof_credit"] == false
                        && (pending["status"] != "indeterminate" || *pending == receipt),
                    "recovery_conflict: competing run receipts",
                )?;
            }
            if found.is_none() {
                found = Some(receipt);
            }
        }
    }
    let r = &pending["reservation"];
    Ok(found.unwrap_or_else(||json!({"run_id":id,"node_id":pending["node_id"],"token":r["token"],"reservation":r,
        "status":"indeterminate","charged_units":r["reserved_units"],"started_units":null,"computation_digest":r["computation_digest"],
        "termination":"indeterminate","success":false,"proof_credit":false})))
}

pub(super) fn apply_imports(
    state: &mut ControllerState,
    spec: &Value,
    admission: &Value,
) -> CoreResult<Value> {
    let mappings = read_list(&spec["mappings"])?;
    let observations = read_list(&admission["observations"])?;
    require(
        !mappings.is_empty()
            && mappings.len() <= 64
            && mappings.len() == observations.len()
            && admission["mappings"] == spec["mappings"]
            && admission["inputs"] == spec["inputs"]
            && admission["execution_credit"] == false
            && admission["acceptance_credit"] == false,
        "invalid adoption receipt",
    )?;
    for (mapping, obs) in mappings.iter().zip(observations) {
        let slug = read_text(&mapping["attack_slug"])?;
        validate_slug(slug)?;
        require(
            !state.v3.imports.contains_key(slug)
                && !state.nodes.values().any(|node| node["slug"] == slug)
                && mapping["snapshot_digest"] == compute_canonical_digest(&obs["snapshot"])?,
            "duplicate or changed adoption snapshot",
        )?;
        if let Some(id) = mapping["target_obligation"].as_str() {
            require(
                state
                    .obligations
                    .get(id)
                    .is_some_and(|o| o["claim"] == mapping["claim"]),
                "adoption claim mismatch",
            )?;
        }
        if obs["historical_usage"] == "unknown" && obs["allowance_standing"].is_null() {
            state.historical_usage = "unknown".into();
        }
        state.used_moves = state
            .used_moves
            .checked_add(
                mapping["usage"]["moves"]
                    .as_u64()
                    .unwrap_or_else(|| count(&obs["journal_moves"])),
            )
            .ok_or_else(|| CoreError::Validation("import move overflow".into()))?;
        state.used_runs = state
            .used_runs
            .checked_add(count(&mapping["usage"]["runs"]))
            .ok_or_else(|| CoreError::Validation("import run overflow".into()))?;
        state.v3.imports.insert(
            slug.to_owned(),
            json!({"mapping":mapping,"observation":obs}),
        );
    }
    Ok(admission.clone())
}

pub(super) fn refresh_targets<'a>(
    state: &ControllerState,
    spec: &'a Value,
) -> CoreResult<BTreeSet<&'a str>> {
    let invalid = || {
        CoreError::Validation("invalid_record: refresh requires 1 to 256 distinct node IDs".into())
    };
    validate_fields(spec, "node_ids").map_err(|_| invalid())?;
    let targets = reassessment::read_strings(&spec["node_ids"]).map_err(|_| invalid())?;
    if !(1..=256).contains(&targets.len()) {
        return Err(invalid());
    }
    for id in &targets {
        let node = state
            .nodes
            .get(*id)
            .ok_or_else(|| CoreError::Validation("dangling_reference: unknown node".into()))?;
        require(
            node["proposal_id"]
                .as_str()
                .and_then(|p| state.proposals.get(p))
                .is_some_and(|p| p["status"] == "admitted"),
            "admission_required: missing admitted proposal",
        )?;
    }
    Ok(targets)
}

pub(super) fn prepare_refresh(
    root: &Path,
    state: &ControllerState,
    spec: &Value,
) -> CoreResult<Value> {
    let targets = refresh_targets(state, spec)?;
    require(
        state.v3.pending.is_empty()
            && !unresolved_runs(state)
            && prepare_selected_reconciliation(root, state, None)?
                .is_none_or(|v| v["finished_nodes"] == json!([])),
        "recovery_required: refresh requires reconciliation first",
    )?;
    let mut observed = BTreeMap::new();
    for id in &targets {
        let slug = read_text(&state.nodes[*id]["slug"])?;
        let obs = json!(budget::observe_local_attack(root, slug)?);
        if state.v3.refresh.get(*id) != Some(&obs) {
            observed.insert(id, obs);
        }
    }
    let mut admission =
        prepare_selected_reconciliation(root, state, Some(&targets))?.unwrap_or_else(|| json!({}));
    admission["observations"] = json!(observed);
    Ok(admission)
}

pub(super) fn read_python_projection(
    history: computation::HistoricalPythonSummary,
    command: &str,
) -> CoreResult<Value> {
    let mut view = json!({"objective_id":history.objective_id,"revision":history.revision,"contract_digest":history.contract_digest,
        "proof_status":history.proof_status,"execution_status":"recovery_required","used_moves":history.used_moves,"used_runs":history.used_runs,
        "reserved_moves":history.reserved_moves,"reserved_runs":history.reserved_runs,"historical_python":true});
    match command {
        "guard-status" => {}
        "next" => view["action"] = json!("recovery_required"),
        "status" | "strategy-context" => view["history"] = json!(history),
        "audit" => {
            view["ok"] = json!(false);
            view["findings"] = json!([{"code":"recovery_required","detail":"Historical operations decoded. Live evidence requires reviewed import."}]);
            view["history"] = json!(history);
        }
        _ => {
            return Err(CoreError::Validation(
                "recovery_required: historical subject requires reviewed import".into(),
            ));
        }
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn fixture_workspace() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
        let ws = tempfile::tempdir()?;
        let root = ws.path().join("attack");
        fs::create_dir_all(root.join(".search"))?;
        fs::create_dir_all(root.join("demo/units"))?;
        fs::create_dir_all(ws.path().join("work"))?;
        fs::write(
            root.join(".search/tree.json"),
            include_bytes!("../../tests/fixtures/v0952/disposed.json"),
        )?;
        fs::write(
            root.join("demo/journal.jsonl"),
            include_bytes!("../../tests/fixtures/v0952/journal.jsonl"),
        )?;
        fs::write(
            ws.path().join("work/result-2.json"),
            include_bytes!("../../tests/fixtures/v0952/result-2.json"),
        )?;
        Ok(ws)
    }

    fn request<'a>(
        command: &'a str,
        target: Option<&'a str>,
        spec: Value,
        id: &'a str,
        ws: &'a Path,
    ) -> SearchCommandRequest<'a> {
        SearchCommandRequest {
            command,
            target,
            spec,
            request_id: Some(id),
            expected_revision: read_strict_json_file(&ws.join("attack/.search/tree.json"))
                .ok()
                .and_then(|v| v["events"].as_array().map(|a| a.len() as u64)),
            workspace_root: Some(ws),
            is_check: false,
        }
    }

    #[test]
    fn planned_begin_validates_and_reserves_the_exact_journal_slot() -> TestResult {
        let ws = fixture_workspace()?;
        let root = ws.path().join("attack");
        let path = root.join(".search/tree.json");
        let mut doc = read_strict_json_file(&path)?;
        doc["events"].as_array_mut().ok_or("events")?.truncate(4);
        fs::write(path, serde_json::to_vec(&doc)?)?;
        let dir = root.join("demo");
        fs::remove_file(dir.join("journal.jsonl"))?;
        fs::create_dir_all(dir.join("study"))?;
        let strategy = "prove-the-barrier-first";
        let entry = "axiomatise-the-method-and-build-a-near-miss";
        fs::write(dir.join("study").join(format!("{strategy}.md")),b"Compare the cycle graph with an infinite path. A radius-one neighbourhood alone cannot distinguish them.\n")?;
        let claim = &doc["contract"]["original_claim"]["statement"];
        let mut problem = json!({"claim":claim,"quadruple":{"statement":claim,"stage":"attack","direction":"true","mode":"existence"},
            "known":[],"shape":{"known_bounds":"finite"}});
        for key in catalogue::CANONICAL_SHAPE_KEYS {
            if problem["shape"][*key].is_null() {
                problem["shape"][*key] = json!("unknown");
            }
        }
        fs::write(dir.join("problem.json"), serde_json::to_vec(&problem)?)?;
        fs::write(
            dir.join("preconditions.json"),
            serde_json::to_vec(
                &json!({"strategies":[{"name":strategy,"verdict":"yes","entries":[entry]}]}),
            )?,
        )?;
        plan_attack(&root, "demo")?;
        fs::write(
            dir.join("ranking.json"),
            serde_json::to_vec(
                &json!({"order":[{"strategy":strategy,"reason":"test","cites":["shape.known_bounds"]}]}),
            )?,
        )?;
        let begin = |id: &str, pass: u64| {
            execute_search_command(
                &root,
                &request(
                    "begin",
                    Some("node-000001"),
                    json!({
            "pass":pass,"strategy":strategy,"entry":entry,"trigger_features":["shape.known_bounds"],"step_cites":[]}),
                    id,
                    ws.path(),
                ),
            )
        };
        assert!(begin("bad", 2).is_err());
        let response = begin("good", 1)?;
        assert_eq!(response["result"]["reservation"]["move"], 1);
        assert_eq!(begin("good", 1)?, response);
        assert!(begin("again", 1).is_err());
        let row = json!({"move":1,"pass":1,"entry":entry,"walk":strategy,"strategy":strategy,"trigger_features":["shape.known_bounds"],"step_cites":[],"failure_signal_fired":true,"steps":[],"closes":false,"problem_changed":false,"action":"test","output":"failed","costs_paid":[]});
        add_journal_move(&root, "demo", row)?;
        let context = execute_search_command(
            &root,
            &request("strategy-context", None, json!({}), "context", ws.path()),
        )?;
        assert_eq!(context["required"], true);
        assert!(context["context"]["evidence"]["journal:move-node-000001-1"].is_object());
        Ok(())
    }

    #[test]
    fn hook_stop_pins_target_and_replays_without_local_files() -> TestResult {
        let ws = fixture_workspace()?;
        let root = ws.path().join("attack");
        let req = request("hook-stop", None, json!({}), "stop", ws.path());
        let stop = execute_search_command(&root, &req)?;
        assert_eq!(stop["result"]["next"]["action"], "local_cashout");
        assert_eq!(stop["result"]["next"]["node_id"], "node-000001");
        fs::remove_file(root.join("demo/journal.jsonl"))?;
        let live = execute_search_command(&root, &req)?;
        assert_eq!(live["revision"], stop["revision"]);
        assert_eq!(live["result"]["stop_count"], stop["result"]["stop_count"]);
        assert_eq!(
            live["result"]["next"],
            execute_search_command(&root, &request("next", None, json!({}), "next", ws.path()))?
        );
        assert_eq!(
            read_strict_json_file(&root.join(".search/tree.json"))?["events"]
                .as_array()
                .and_then(|a| a.last())
                .ok_or("event")?["payload"]["result"],
            stop["result"]
        );
        Ok(())
    }

    #[test]
    fn legacy_locator_preserves_review_and_reactivates_invalidated_checkpoint() -> TestResult {
        let ws = fixture_workspace()?;
        let root = ws.path().join("attack");
        let id = "checkpoint-000002";
        let bytes = b"Compare the cycle graph with an infinite path. A radius-one neighbourhood alone cannot distinguish them.\n";
        fs::write(root.join("demo/proof.md"), bytes)?;
        let req = request(
            "accept",
            Some(id),
            json!({"classification":"analytical","standard":"reviewed","outcome":"obstruction","dependency_ids":[],
            "analytical_artifacts":[{"path":"proof.md","sha256":compute_sha256_hex(bytes),"size":bytes.len()}]}),
            "accept",
            ws.path(),
        );
        let result = execute_search_command(&root, &req)?;
        let aid = result["result"]["acceptance_id"]
            .as_str()
            .ok_or("missing acceptance")?;
        let packet = execute_search_command(
            &root,
            &request("review-packet", Some(id), json!({}), "read", ws.path()),
        )?;
        assert_eq!(
            packet["packet_sha256"],
            "bfece6fce89a6ec305451cb7f289405e3a2a2542ff41a4233eb395604420c8de"
        );
        fs::write(root.join("demo/proof.md"), "changed")?;
        let audit = execute_search_command(
            &root,
            &request("audit", None, json!({}), "audit", ws.path()),
        )?;
        assert!(
            read_list(&audit["findings"])?
                .iter()
                .any(|f| f["record_id"] == aid && f["code"] == "evidence_drift")
        );
        execute_search_command(
            &root,
            &request("invalidate", Some(aid), json!({}), "invalidate", ws.path()),
        )?;
        let next =
            execute_search_command(&root, &request("next", None, json!({}), "next", ws.path()))?;
        assert_eq!(next["checkpoint_id"], id);
        assert_eq!(next["step"], "acceptance");
        Ok(())
    }

    #[test]
    fn prospective_review_binds_the_replayed_strategy_assessment() -> TestResult {
        let ws = fixture_workspace()?;
        let root = ws.path().join("attack");
        let call = |cmd: &str, spec: Value| {
            execute_search_command(&root, &request(cmd, None, spec, cmd, ws.path()))
        };
        let current = call("strategy-context", json!({}))?;
        let strategy = &current["context"]["strategies"][0];
        let assessment = json!({
            "author":{"source":"host","actor_id":"writer","attestation_id":"host:author"},
            "what_changed":"The local argument reached a barrier.",
            "context_digest":current["context_digest"],
            "remaining_obligation_ids":current["context"]["remaining_obligation_ids"],
            "considered_failure_ids":[],"plan_bindings":{},"strategy_order":[],
            "assessments":[{"node_id":strategy["node_id"],"strategy":strategy["strategy"],
                "disposition":"retire","reason":"Local obstruction","next_action":"Replan",
                "evidence_ids":["checkpoint:checkpoint-000001"],"failure_resolutions":[]}],
            "next_hypotheses":[],"no_new_hypothesis_reason":"No surviving strategy"
        });
        let reviewer = json!({"source":"host","actor_id":"reader","attestation_id":"isolated-same-family:assessment"});
        let packet = call(
            "review-packet",
            json!({"kind":"result","subject":assessment,"inputs":[],
             "reviewer":reviewer,"claim_digest":current["original_claim_digest"]}),
        )?;
        let mut review = json!({"reviewer":reviewer,"decision":"approve","claim_digest":current["original_claim_digest"],
            "subject_digest":packet["subject_digest"],
            "findings":{"statement":"checked","assumptions":"checked","scope":"checked","dependencies":"checked","policy":"checked"}});
        let mut forged = review.clone();
        forged["reviewer"]["attestation_id"] = json!("h2");
        assert!(call("reassess", json!({"assessment":assessment,"review":forged})).is_err());
        let bytes = serde_json::to_vec(
            &json!({"reviewer_id":"reader","subagent_id":"independent","target_id":packet["target_id"],"packet_sha256":packet["packet_sha256"],"blocking_objections":[],"decision":"approve","findings":review["findings"]}),
        )?;
        fs::write(ws.path().join("work/assessment.json"), &bytes)?;
        review["reviewer"]["isolated_subagent"] = json!({"host":"codex","model_family":"openai","subagent_id":"independent","blind_packet_sha256":packet["packet_sha256"],"author_context_excluded":true,"artifact_path":"work/assessment.json","artifact_sha256":compute_sha256_hex(&bytes)});
        let result = call("reassess", json!({"assessment":assessment,"review":review}))?;
        assert!(
            execute_search_command(
                &root,
                &request(
                    "reassess",
                    None,
                    json!({"assessment":assessment,"review":review}),
                    "reuse",
                    ws.path()
                )
            )
            .is_err()
        );
        assert_eq!(result["result"]["kind"], "strategies_reassessed");
        let refreshed = call("strategy-context", json!({}))?;
        assert_eq!(refreshed["required"], false);
        assert_eq!(
            refreshed["assessment_id"],
            result["result"]["assessment_id"]
        );
        Ok(())
    }

    #[test]
    fn descriptor_help_and_dispatch_share_unique_commands() -> TestResult {
        let help = format_search_command_help(None)?;
        let mut names = BTreeSet::new();
        for row in read_list(&help["commands"])? {
            let name = read_text(&row["command"])?;
            assert!(names.insert(name));
            assert_eq!(&format_search_command_help(Some(name))?, row);
            assert_eq!(search_descriptor(name)?, row);
            assert_eq!(
                read_list(&help["check_allowed_commands"])?.contains(&row["command"]),
                row["supports_check"] == true
            );
        }
        assert_eq!(names.len(), 36);
        Ok(())
    }

    #[test]
    fn refresh_cannot_invalidate_and_only_observes_named_nodes() -> TestResult {
        let ws = fixture_workspace()?;
        let root = ws.path().join("attack");
        let invalid = request(
            "refresh",
            None,
            json!({"acceptance_id":"acceptance-000001"}),
            "refresh",
            ws.path(),
        );
        assert!(execute_search_command(&root, &invalid).is_err());
        let valid = request(
            "refresh",
            None,
            json!({"node_ids":["node-000001"]}),
            "refresh",
            ws.path(),
        );
        let response = execute_search_command(&root, &valid)?;
        assert_eq!(
            response["result"]["observations"]["node-000001"]["budget"]["moves_used"],
            24
        );
        assert_eq!(execute_search_command(&root, &valid)?, response);
        Ok(())
    }

    #[test]
    fn side_interval_counts_do_not_stale_a_reviewed_strategy_order() -> TestResult {
        let mut state = disposed_state()?;
        state.side_interval = Some(
            json!({"instruction":"work","target":"node-000001","max_moves":2,"remaining_moves":2}),
        );
        let before = reassessment::build_strategy_context_data(&strategy_summary(
            &state,
            PlanningFacts::default(),
        )?)?;
        state.side_interval.as_mut().ok_or("side interval")?["remaining_moves"] = json!(1);
        let after = reassessment::build_strategy_context_data(&strategy_summary(
            &state,
            PlanningFacts::default(),
        )?)?;
        assert_eq!(before["context_digest"], after["context_digest"]);
        Ok(())
    }

    fn disposed_state() -> Result<ControllerState, Box<dyn std::error::Error>> {
        let doc =
            serde_json::from_slice(include_bytes!("../../tests/fixtures/v0952/disposed.json"))?;
        Ok(replay_existing_tree(&doc)?)
    }

    #[test]
    fn cannot_reuse_control_identity_or_dispose_twice() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = disposed_state()?;
        let spec = json!({"objective_id":"objective-000001","session_id":"claude:fixture","message_id":"msg-1",
            "instruction":"  resume\n","provenance":{"source":"reported_by_agent"}});
        assert!(apply_operation(&mut state, "resume", None, &spec, None, 3).is_err());
        let mut fresh = spec;
        fresh["message_id"] = json!("fresh");
        assert!(
            apply_operation(
                &mut state,
                "set-aside",
                Some("checkpoint-000001"),
                &fresh,
                None,
                3
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn side_interval_stops_at_exclusive_account_limit() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = disposed_state()?;
        let node = "node-000001";
        let account = "account-000001";
        state.accounts.get_mut(account).ok_or("account")?["used_moves"] = json!(21);
        state.nodes.get_mut(node).ok_or("node")?["category"] = json!("standalone");
        let spec = json!({"max_moves":2,"instruction":"  work on this\n","message_id":"fresh","provenance":{"source":"reported_by_agent"}});
        let interval = apply_operation(&mut state, "side-interval", Some(node), &spec, None, 3)?;
        assert_eq!(interval["instruction"], "  work on this\n");
        for _ in 0..2 {
            charge_begin(&mut state, node, 0, 3)?;
            let a = state.accounts.get_mut(account).ok_or("account")?;
            a["reserved_moves"] = json!(0);
            a["used_moves"] = json!(count(&a["used_moves"]) + 1);
        }
        assert!(charge_begin(&mut state, node, 0, 3).is_err());
        assert_eq!(state.accounts[account]["used_moves"], 23);
        Ok(())
    }
}
