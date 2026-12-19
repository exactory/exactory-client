//! Policy v3 observations, scheduling and replayable controller operations.
//! Live reads produce event inputs. Reducers consume those inputs so later
//! changes to native files cannot rewrite a historical decision.
use super::*;
use reassessment::{read_list, read_text, require, validate_fields};

#[derive(Clone, Debug, Default)]
pub(super) struct PolicyState {
    pub checkpoint_policy: BTreeMap<String, u64>,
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

pub(super) fn is_control(command: &str) -> bool {
    matches!(
        command,
        "side-interval" | "resume" | "end-objective" | "set-aside"
    )
}

fn is_disposed(state: &ControllerState, id: &str) -> bool {
    state.dispositions.iter().any(|d| {
        d["kind"] == "result_set_aside"
            && d["target"] == id
            && d["ended_by_acceptance_id"].is_null()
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
            state.execution_status = "needs_replan".into();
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
}

fn interval_allows(state: &ControllerState, node: &Value) -> bool {
    let Some(side) = &state.side_interval else {
        return true;
    };
    if side["target"] != node["id"] {
        return node["category"] != "standalone" || side["remaining_moves"] == 0;
    }
    side["account_id"].is_null()
        || (side["account_id"] == node["account_id"]
            && side["remaining_moves"].as_u64().is_some_and(|n| n > 0))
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
    let planned = is_planned_begin(spec);
    if planned
        || dir
            .join("openings.json")
            .try_exists()
            .map_err(|err| CoreError::format_io(&dir, err))?
    {
        require(
            spec.get("move").is_none_or(|m| m == &budget["next_move"]),
            "move number mismatch",
        )?;
    }
    if !planned {
        return Ok(None);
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
    let snapshot = budget::read_journal_snapshot(&dir)?;
    require(
        compute_sha256_hex(&snapshot.raw) == local["journal_sha256"],
        "journal changed before reservation",
    )?;
    let mut walk = read_list(&local["walk"])?
        .iter()
        .map(read_text)
        .collect::<CoreResult<Vec<_>>>()?;
    if walk.last() != Some(&strategy) {
        walk.push(strategy);
    }
    let mut reservation = json!({"node_id":id,"account_id":node["account_id"],"move":budget["next_move"],"pass":budget["current_pass"],
        "entry":spec["entry"],"strategy":strategy,"step_cites":spec["step_cites"],"walk":walk.join("+"),"trigger_features":spec["trigger_features"],
        "journal_prefix_digest":local["journal_sha256"],"context_digest":observations["context_digest"]});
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
                .all(|k| reservation[*k] == spec[*k])
            && spec
                .get("pass")
                .is_none_or(|pass| reservation["pass"] == *pass),
        "move reservation binding mismatch",
    )?;
    for key in ["journal_prefix_digest", "problem_digest", "context_digest"] {
        reassessment::read_digest(&reservation[key])?;
    }
    require(!state.v3.moves.contains_key(&key), "move already reserved")?;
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
    account["used_moves"] = json!(moves);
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
    let mut reservations = state
        .v3
        .moves
        .iter()
        .filter(|(_, mv)| mv["node_id"] == id)
        .peekable();
    if reservations.peek().is_none() {
        return Ok(());
    }
    let snapshot = budget::read_journal_snapshot(dir)?;
    for (key, mv) in reservations {
        let n = mv["move"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| CoreError::Validation("invalid reserved move number".into()))?;
        require(
            snapshot.matches_prefix(n - 1, &mv["journal_prefix_digest"]),
            "journal prefix changed since begin",
        )?;
        let Some(row) = snapshot.rows.get(n - 1) else {
            continue;
        };
        require(
            [
                "move",
                "pass",
                "entry",
                "strategy",
                "walk",
                "step_cites",
                "trigger_features",
            ]
            .iter()
            .all(|key| mv[*key] == row[*key]),
            "journal move differs from reservation",
        )?;
        let prefix = snapshot
            .prefix(n)
            .ok_or_else(|| CoreError::Validation("missing journal row".into()))?;
        facts.journal_receipts.insert(key.clone(),json!({"problem_digest":row["problem_digest"],"journal_prefix_digest":compute_sha256_hex(prefix)}));
        facts.journal_observations.insert(key.clone(), row.clone());
    }
    Ok(())
}

pub(super) fn observe_plans(root: &Path, state: &ControllerState) -> CoreResult<PlanningFacts> {
    let mut facts = PlanningFacts::default();
    for (id, node) in &state.nodes {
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
                if name == "preconditions"
                    && let Ok(pre) = planning::parse_preconditions_bytes(&raw)
                {
                    for (strategy, row) in pre.records {
                        if let Some(mv) = row.failed_after_move {
                            facts.failures.insert(
                                format!("strategy-failure:{id}:{strategy}"),
                                reassessment::StrategyFailure {
                                    node_id: id.clone(),
                                    strategy,
                                    revision: mv as u64,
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
            planning::validate_ranking_for_attack(&dir).ok()
        } else {
            None
        };
        let proposal = &state.proposals[read_text(&node["proposal_id"])?];
        for study in read_list(&proposal["studies"]["strategies"])? {
            let strategy = read_text(&study["method"])?;
            let eligible = ranking
                .as_ref()
                .and_then(|r| r["order"].as_array())
                .is_some_and(|order| order.contains(&study["method"]))
                && !facts
                    .failures
                    .contains_key(&format!("strategy-failure:{id}:{strategy}"));
            facts
                .eligibility
                .push(json!({"node_id":id,"strategy":strategy,"eligible":eligible,
                "defects":if eligible {vec![]} else {vec!["missing_or_invalid_opening"]}}));
        }
    }
    Ok(facts)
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
    Ok(reassessment::StrategyContextSummary {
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
    reassessment::build_strategy_context_data(&summary)
}

pub(super) fn apply_reassess(
    state: &mut ControllerState,
    spec: &Value,
    admission: &Value,
) -> CoreResult<Value> {
    let facts = PlanningFacts::deserialize(&admission["planning"])
        .map_err(|err| CoreError::Validation(err.to_string()))?;
    let mut summary = strategy_summary(state, facts)?;
    let authors: Vec<_> = state
        .nodes
        .values()
        .filter_map(|n| {
            state
                .proposals
                .get(n["proposal_id"].as_str()?)?
                .get("author")
        })
        .cloned()
        .collect();
    let mut result = reassessment::validate_and_apply_reassess(
        &mut summary,
        spec,
        &state.contract["original_claim"],
        &authors,
    )?;
    state.v3.assessments = summary.assessments;
    result["assessment_id"] = json!(state.v3.assessments.last().map(|a| &a.id));
    result["kind"] = json!("strategies_reassessed");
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
    let context = strategy_context(root, state)?;
    Ok(
        json!({"local":locals,"reassessment_required":context["required"],"context_digest":context["context_digest"],"assessment_id":context["assessment_id"]}),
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
                "reconcile_run",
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
    if let Some(id) = pending_results(state).first().copied() {
        let step = if find_approving_result_review(state, id).is_some() {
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
    let ordered = order.and_then(|rows| rows.first());
    let preferred = ordered
        .and_then(|row| row["node_id"].as_str())
        .or_else(|| state.side_interval.as_ref()?.get("target")?.as_str());
    let eligible = |node: &Value| {
        node["status"] == "admitted"
            && (!root_ready || node["category"] == "standalone")
            && interval_allows(state, node)
    };
    let candidate = active
        .or_else(|| {
            preferred
                .and_then(|id| state.nodes.get_key_value(id))
                .filter(|(_, n)| eligible(n))
        })
        .or_else(|| state.nodes.iter().find(|(_, n)| eligible(n)));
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
        if remaining_moves(state) > 0
            && interval_allows(state, node)
            && account["used_moves"].as_u64() < account["limits"]["max_moves"].as_u64()
            && (order.is_none() || ordered.is_some_and(|r| r["node_id"] == *id))
        {
            return action(
                "execute_node",
                json!({"node_id":id,"slug":node["slug"],"strategy":ordered.map_or(&node["method"],|row|&row["strategy"])}),
            );
        }
    }
    action("replan", json!({}))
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
        .filter(|(_, m)| m["node_id"] == id)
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
    node["basis_context"] = json!({"contract":state.contract,"independent_approvers":approvers,"obligations":state.obligations,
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

pub(super) fn prepare_run(
    root: &Path,
    state: &ControllerState,
    target: Option<&str>,
    spec: &Value,
    verifier_dir: Option<&Path>,
) -> CoreResult<computation::PreparedRun> {
    let id = target.ok_or_else(|| CoreError::Usage("run requires node_id".into()))?;
    let mut node = execution_node(state, id)?;
    check_run_capacity(state, &node, if spec["kind"] == "lean" { 2 } else { 1 })?;
    let observations = observe_scheduler(root, state)?;
    let next = select_next_action(state, &observations, SEARCH_EVENT_POLICY_VERSION_V3)?;
    require(
        next["action"] == "execute_node"
            || (next["action"] == "replan" && observations["reassessment_required"] == false),
        "run authorization unavailable: resolve scheduled work first",
    )?;
    require(
        observations["local"][id]["budget"]["next_move"].is_number(),
        "local move budget exhausted",
    )?;
    if let Some(mv) = node["reservation_id"]
        .as_str()
        .and_then(|key| state.v3.moves.get(key))
    {
        let local = &observations["local"][id];
        require(
            mv["context_digest"] == observations["context_digest"]
                && mv["journal_prefix_digest"] == local["journal_sha256"]
                && mv["move"] == local["budget"]["next_move"],
            "stale move reservation",
        )?;
    }
    node["strategy_context_digest"] = observations["context_digest"].clone();
    if node["computation"]["basis"]["dependencies"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        let mut audited = Vec::new();
        for (key, acceptance) in &state.acceptances {
            if acceptance["status"] == "accepted" {
                verify_acceptance_live_step_evidence(
                    root,
                    state,
                    key,
                    acceptance,
                    None,
                    verifier_dir,
                )?;
                audited.push(key);
            }
        }
        node["basis_context"]["audited_acceptance_ids"] = json!(audited);
    }
    let run_id = format!("run-{:06}", state.next_ids["run"]);
    computation::validate_run_spec_and_prepare_snapshot(root, &node, spec, &run_id)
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
            && reservation["spec_digest"] == compute_canonical_digest(spec)?
            && reservation["account_id"] == node["account_id"]
            && reservation["task"] == node["admission"]["task"]
            && reservation["computation_digest"] == computation_digest,
        "run reservation binding mismatch",
    )?;
    reassessment::read_digest(&reservation["token"])?;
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
    let settle = |used: u64| {
        used.checked_sub(debited)
            .and_then(|value| value.checked_add(charge))
            .ok_or_else(|| CoreError::Validation("run accounting overflow".into()))
    };
    account["reserved_runs"] = json!(0);
    account["used_runs"] = json!(settle(account["used_runs"].as_u64().unwrap_or_default())?);
    state.used_runs = settle(state.used_runs)?;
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
            require(found.is_none(), "recovery_conflict: competing run receipts")?;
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
            found = Some(receipt);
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
        if obs["historical_usage"] == "unknown" {
            state.historical_usage = "unknown".into();
        }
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
    validate_fields(spec, "node_ids")?;
    let targets = reassessment::read_strings(&spec["node_ids"])?;
    require(
        (1..=256).contains(&targets.len())
            && targets.iter().all(|id| state.nodes.contains_key(*id)),
        "refresh requires 1 to 256 distinct admitted node_ids",
    )?;
    Ok(targets)
}

pub(super) fn prepare_refresh(
    root: &Path,
    state: &ControllerState,
    spec: &Value,
) -> CoreResult<Value> {
    let targets = refresh_targets(state, spec)?;
    let mut observed = BTreeMap::new();
    for id in &targets {
        let slug = read_text(&state.nodes[*id]["slug"])?;
        observed.insert(id, budget::observe_local_attack(root, slug)?);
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
            expected_revision: None,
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
        let problem = json!({"claim":claim,"quadruple":{"statement":claim,"stage":"attack","direction":"true","mode":"existence"},
            "known":[],"shape":{"known_bounds":"finite"}});
        fs::write(dir.join("problem.json"), serde_json::to_vec(&problem)?)?;
        fs::write(
            dir.join("openings.json"),
            serde_json::to_vec(&json!({"openings":[{"strategy":strategy,"entries":[entry]}]}))?,
        )?;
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
        let mut row = response["result"]["reservation"].clone();
        row["failure_signal_fired"] = json!(true);
        fs::write(dir.join("journal.jsonl"), serde_json::to_vec(&row)?)?;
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
        assert_eq!(execute_search_command(&root, &req)?, stop);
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
            "author":{"source":"host","actor_id":"writer","attestation_id":"h1"},
            "what_changed":"The local argument reached a barrier.",
            "context_digest":current["context_digest"],
            "remaining_obligation_ids":current["context"]["remaining_obligation_ids"],
            "considered_failure_ids":[],"plan_bindings":{},"strategy_order":[],
            "assessments":[{"node_id":strategy["node_id"],"strategy":strategy["strategy"],
                "disposition":"retire","reason":"Local obstruction","next_action":"Replan",
                "evidence_ids":["checkpoint:checkpoint-000001"],"failure_resolutions":[]}],
            "next_hypotheses":[],"no_new_hypothesis_reason":"No surviving strategy"
        });
        let reviewer = json!({"source":"host","actor_id":"reader","attestation_id":"h2"});
        let packet = call(
            "review-packet",
            json!({"kind":"result","subject":assessment,"inputs":[],
             "reviewer":reviewer,"claim_digest":current["original_claim_digest"]}),
        )?;
        let review = json!({"reviewer":reviewer,"decision":"approve","claim_digest":current["original_claim_digest"],
            "subject_digest":packet["subject_digest"],
            "findings":{"statement":"checked","assumptions":"checked","scope":"checked","dependencies":"checked","policy":"checked"}});
        let result = call("reassess", json!({"assessment":assessment,"review":review}))?;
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
            apply_operation(&mut state, "begin", Some(node), &json!({}), None, 3)?;
        }
        assert!(apply_operation(&mut state, "begin", Some(node), &json!({}), None, 3).is_err());
        assert_eq!(state.accounts[account]["used_moves"], 23);
        Ok(())
    }
}
