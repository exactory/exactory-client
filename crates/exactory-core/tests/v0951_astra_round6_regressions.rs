#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, RunBindingRequest, RunExperimentOptions,
    bind_experiment_run_request, preview_reconcile_experiment_run, reconcile_experiment_run,
    record_execution_admission, run_admitted_experiment,
};
use exactory_core::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use exactory_core::gates::{GateDecision, ToolAction, evaluate_attack_files_gate_with_plugin_root};
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    SearchCommandRequest, WorkspaceAttestationResolver, check_attack_unit, compute_attack_status,
    execute_search_command, execute_search_command_with_resolver,
};
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::problem_v7::validate_auxiliary_claims;
use exactory_core::research::{
    evaluate_research_gate, record_checkpoint, record_cycle, record_cycle_assessment,
    record_execution_result,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

const GOLDEN_V0950_FIXTURE: &str = include_str!("fixtures/v0950_golden_math_search.json");

fn build_contract(root_slug: &str, proof_policy: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": "For every positive integer n >= 1, property P(n) holds.",
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": proof_policy,
            "scope": {"kind": "named", "name": "round6_regression"}
        },
        "assumption_ids": ["A1"],
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": proof_policy,
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2}
    })
}

fn build_claim(statement: &str, scope_name: &str, proof_policy: &str) -> Value {
    json!({
        "statement": statement,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": proof_policy,
        "scope": {"kind": "named", "name": scope_name}
    })
}

fn build_proposal(
    method: &str,
    slug: &str,
    claim: Value,
    native_parent: Option<&str>,
    route: Option<Value>,
    route_classification: Option<&str>,
) -> Value {
    let mut prop = json!({
        "schema_version": 3,
        "method": method,
        "category": "main",
        "relationship": "main",
        "role": "research",
        "slug": slug,
        "native_parent": native_parent,
        "claim": claim,
        "task": {"kind": "proof"},
        "studies": {
            "problem": "a".repeat(64),
            "novelty": "b".repeat(64),
            "strategies": [{"method": method, "digest": "c".repeat(64)}]
        },
        "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    });
    if let Some(r) = route
        && let Some(obj) = prop.as_object_mut()
    {
        obj.insert("route".into(), r);
    }
    if let Some(cls) = route_classification
        && let Some(obj) = prop.as_object_mut()
    {
        obj.insert("route_classification".into(), Value::String(cls.into()));
    }
    prop
}

fn write_step_evidence(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
    kind: &str,
    status: &str,
    extra_fields: Option<Value>,
) -> Result<String, Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
    fs::create_dir_all(&step_dir)?;
    let log_bytes = if kind == "lean" {
        b"lean check passed; axioms: [propext, Classical.choice, Quot.sound]\n".as_slice()
    } else {
        b"certificate passed\n".as_slice()
    };
    fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let mut res = json!({
        "step": step_name,
        "kind": kind,
        "status": status,
        "log_sha256": compute_sha256_hex(log_bytes)
    });
    if kind == "lean"
        && let Some(obj) = res.as_object_mut()
    {
        let axioms_bytes =
            b"'Main.theorem_s' depends on axioms: [propext, Classical.choice, Quot.sound]\n";
        fs::write(step_dir.join("axioms-check.log"), axioms_bytes)?;
        obj.insert("exit_code".into(), json!(0));
        obj.insert("axiom_check_status".into(), json!("passed_standard"));
        obj.insert(
            "axioms_check_sha256".into(),
            json!(compute_sha256_hex(axioms_bytes)),
        );
        obj.insert("checked_declarations".into(), json!(["Main.theorem_s"]));
        obj.insert(
            "axioms".into(),
            json!(["propext", "Classical.choice", "Quot.sound"]),
        );
    }
    if let (Some(extra), Some(res_obj)) = (extra_fields, res.as_object_mut())
        && let Some(extra_obj) = extra.as_object()
    {
        for (k, v) in extra_obj {
            res_obj.insert(k.clone(), v.clone());
        }
    }
    let res_bytes = serde_json::to_vec(&res)?;
    fs::write(step_dir.join("result.json"), &res_bytes)?;
    Ok(compute_sha256_hex(&res_bytes))
}

fn build_verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "context_provenance": "harness_constructed_http_wire",
        "excluded_sources": EXCLUDED_SOURCES,
        "tool_calls_count": 0,
        "compaction_detected": false,
        "canary_clean": true,
        "email_leak_clean": true,
        "isolation_assurance_tier": "harness_constructed_http_wire"
    })
}

fn init_problem_with_openai_route(ws: &Path) -> Result<u64, Box<dyn Error>> {
    let mut rev = init_problem_workspace(
        ws,
        json!({
            "slug": "round6-ws",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "p-init",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_problem_statement(
        ws,
        json!({
            "id": "stmt-1",
            "title": "Round 6 target",
            "area": "math.CO",
            "statement": "For every positive integer n >= 1, property P(n) holds.",
            "resolution_criteria": "Prove P(n) for every positive integer n >= 1 or construct an explicit finite counterexample.",
            "neighbours": []
        }),
        rev,
        "p-stmt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = register_review_route(
        ws,
        json!({
            "id": "route-openai",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "p-route",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws,
        json!({
            "id": "probe-openai",
            "route_id": "route-openai",
            "status": "completed",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "observed_text": "allow-1 evid-1",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        rev,
        "p-probe",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(ws, Some(200), "round6", rev, "p-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(rev)
}

struct ReviewParams<'a> {
    target_id: &'a str,
    kind: &'a str,
    reviewer_id: &'a str,
    subagent_id: &'a str,
    art_name: &'a str,
    openness: Option<&'a str>,
    classification: Option<&'a str>,
    req_id: &'a str,
}

fn record_iso_review_with_decision(
    attack_root: &Path,
    ws_root: &Path,
    params: &ReviewParams<'_>,
    decision: &str,
    artifact_classification_override: Option<Option<&str>>,
    rev: u64,
) -> Result<Value, Box<dyn Error>> {
    let pkt = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(params.target_id),
            spec: json!({}),
            workspace_root: Some(ws_root),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let pkt_sha = pkt
        .get("checkpoint_sha256")
        .or_else(|| pkt.get("packet_sha256"))
        .and_then(Value::as_str)
        .ok_or("missing packet sha")?
        .to_string();
    let rel = format!("reviews/{}.json", params.art_name);
    let full = ws_root.join(&rel);
    if let Some(par) = full.parent() {
        fs::create_dir_all(par)?;
    }
    let mut art_doc = json!({
        "decision": decision,
        "target_id": params.target_id,
        "packet_sha256": pkt_sha,
        "reviewer_id": params.reviewer_id,
        "subagent_id": params.subagent_id,
        "blocking_objections": []
    });
    let effective_art_cls = match artifact_classification_override {
        Some(explicit) => explicit,
        None => params.classification,
    };
    if let (Some(cls), Some(obj)) = (effective_art_cls, art_doc.as_object_mut()) {
        obj.insert("classification".into(), Value::String(cls.into()));
    }
    if let (Some(out), Some(obj)) = (params.openness, art_doc.as_object_mut()) {
        obj.insert("findings".into(), json!({"openness": {"outcome": out}}));
    }
    let bytes = serde_json::to_vec(&art_doc)?;
    fs::write(&full, &bytes)?;
    let art_sha = compute_sha256_hex(&bytes);
    let mut findings = json!({"statement": "ok"});
    if let Some(out) = params.openness {
        findings["openness"] = json!({"outcome": out});
    }
    let mut spec = json!({
        "target_id": params.target_id,
        "kind": params.kind,
        "decision": decision,
        "blocking_objections": [],
        "reviewer": {
            "id": params.reviewer_id,
            "attestation_id": format!("isolated-same-family:{}", params.art_name),
            "isolated_subagent": {
                "host": "antigravity",
                "model_family": "google",
                "subagent_id": params.subagent_id,
                "blind_packet_sha256": pkt_sha,
                "artifact_path": rel,
                "artifact_sha256": art_sha,
                "author_context_excluded": true
            }
        },
        "findings": findings
    });
    if let (Some(cls), Some(obj)) = (params.classification, spec.as_object_mut()) {
        obj.insert("classification".into(), Value::String(cls.into()));
    }
    Ok(execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec,
            workspace_root: Some(ws_root),
            expected_revision: Some(rev),
            request_id: Some(params.req_id),
            is_check: false,
        },
    )?)
}

fn record_ws_attested_review(
    attack_root: &Path,
    ws_root: &Path,
    prob_rev: &mut u64,
    params: &ReviewParams<'_>,
    search_rev: u64,
) -> Result<u64, Box<dyn Error>> {
    let pkt = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(params.target_id),
            spec: json!({}),
            workspace_root: Some(ws_root),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let pkt_sha = pkt
        .get("checkpoint_sha256")
        .or_else(|| pkt.get("packet_sha256"))
        .and_then(Value::as_str)
        .ok_or("missing packet sha")?
        .to_string();
    let objective_id = pkt
        .get("objective_id")
        .or_else(|| pkt.pointer("/packet/objective_id"))
        .and_then(Value::as_str)
        .ok_or("missing objective_id")?
        .to_string();
    let contract_digest = pkt
        .get("contract_digest")
        .or_else(|| pkt.pointer("/packet/contract_digest"))
        .and_then(Value::as_str)
        .ok_or("missing contract_digest")?
        .to_string();
    let native_packet = pkt.get("packet").cloned().ok_or("missing packet")?;
    let asg_id = format!("asg-{}", params.art_name);
    let run_id = format!("run-{}", params.art_name);
    let is_checkpoint = params.target_id.starts_with("checkpoint-");
    let mut out_doc = json!({
        "decision": "approve",
        "objective_id": objective_id,
        "contract_digest": contract_digest,
        "target_id": params.target_id,
        "packet_sha256": pkt_sha,
        "blocking_objections": []
    });
    if is_checkpoint && let Some(obj) = out_doc.as_object_mut() {
        obj.insert("checkpoint_sha256".into(), json!(pkt_sha));
    }
    if let (Some(cls), Some(obj)) = (params.classification, out_doc.as_object_mut()) {
        obj.insert("classification".into(), Value::String(cls.into()));
    }
    if let (Some(out), Some(obj)) = (params.openness, out_doc.as_object_mut()) {
        obj.insert("findings".into(), json!({"openness": {"outcome": out}}));
    }
    let out_bytes = serde_json::to_vec(&out_doc)?;
    let out_ref = ResearchStore::open(ws_root, false)?
        .build_artifact_store()
        .put_bytes(&out_bytes, "application/json")?;
    let role = if params.kind == "proposal" {
        "native_math"
    } else {
        "result"
    };
    let mut ctx = json!({
        "objective_id": objective_id,
        "target_id": params.target_id,
        "contract_digest": contract_digest,
        "packet_sha256": pkt_sha,
        "native_packet": native_packet
    });
    if is_checkpoint && let Some(obj) = ctx.as_object_mut() {
        obj.insert("checkpoint_sha256".into(), json!(pkt_sha));
    }
    let store_snap = ResearchStore::open(ws_root, false)?.load_snapshot()?;
    let active_route_id = store_snap
        .list_kind("review_route")
        .keys()
        .next()
        .cloned()
        .unwrap_or_else(|| "route-openai".to_string());
    let active_dossier_id = store_snap
        .list_kind("problem_statement")
        .keys()
        .next()
        .cloned()
        .unwrap_or_else(|| "stmt-1".to_string());
    *prob_rev = create_review_assignment(
        ws_root,
        json!({
            "id": asg_id,
            "route_id": active_route_id,
            "dossier_id": active_dossier_id,
            "role": role,
            "reviewer_id": params.reviewer_id,
            "author_id": "author-1",
            "context": ctx
        }),
        *prob_rev,
        &format!("req-{asg_id}"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    *prob_rev = record_review_run(
        ws_root,
        json!({
            "id": run_id,
            "assignment_id": asg_id,
            "status": "completed",
            "output": out_ref,
            "usage": {},
            "context_evidence": build_verified_context_evidence()
        }),
        *prob_rev,
        &format!("req-{run_id}"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let store = ResearchStore::open(ws_root, false)?;
    let resolver = WorkspaceAttestationResolver::new(&store);
    let mut findings = json!({"statement": "ok"});
    if let Some(out) = params.openness {
        findings["openness"] = json!({"outcome": out});
    }
    let mut spec = json!({
        "target_id": params.target_id,
        "kind": params.kind,
        "decision": "approve",
        "blocking_objections": [],
        "reviewer": {
            "id": params.reviewer_id,
            "attestation_id": format!("review-assignment:{asg_id}")
        },
        "findings": findings
    });
    if let (Some(cls), Some(obj)) = (params.classification, spec.as_object_mut()) {
        obj.insert("classification".into(), Value::String(cls.into()));
    }
    let res = execute_search_command_with_resolver(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec,
            workspace_root: Some(ws_root),
            expected_revision: Some(search_rev),
            request_id: Some(params.req_id),
            is_check: false,
        },
        Some(&resolver),
    )?;
    Ok(res["revision"].as_u64().ok_or("rev")?)
}

fn hydrate_golden_v0950_tree(
    tree_key: &str,
) -> Result<
    (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        Value,
    ),
    Box<dyn Error>,
> {
    let fixture: Value = serde_json::from_str(GOLDEN_V0950_FIXTURE)?;
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let attack_root = td.path().join("attack");
    fs::create_dir_all(&ws)?;
    fs::create_dir_all(&attack_root)?;
    let ws_canon = fs::canonicalize(&ws)?;
    let att_canon = fs::canonicalize(&attack_root)?;
    let ws_s = ws_canon.to_string_lossy();
    let att_s = att_canon.to_string_lossy();

    let store_str = serde_json::to_string_pretty(&fixture["problem_store_v2_before_deliver"])?;
    fs::create_dir_all(ws_canon.join(".exactory"))?;
    fs::write(ws_canon.join(".exactory/store-v2.json"), store_str)?;
    if let Some(cas) = fixture["problem_cas_artifacts"].as_object() {
        for (rel, body) in cas {
            let p = ws_canon.join(rel);
            if let Some(par) = p.parent() {
                fs::create_dir_all(par)?;
            }
            fs::write(&p, body.as_str().ok_or("cas text")?)?;
        }
    }
    let step_dir = att_canon.join("root-v1/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("inspection.log"),
        fixture["step_evidence_log_utf8"].as_str().ok_or("log")?,
    )?;
    fs::write(
        step_dir.join("result.json"),
        fixture["step_evidence_result_json_raw"]
            .as_str()
            .ok_or("raw step result json")?,
    )?;
    let tree_str = serde_json::to_string_pretty(&fixture[tree_key])?
        .replace("__WS_ROOT__", &ws_s)
        .replace("__ATTACK_ROOT__", &att_s);
    let mut tree_val: Value = serde_json::from_str(&tree_str)?;
    if tree_key == "tree_after_deliver"
        && let Some(evs) = tree_val["events"].as_array_mut()
    {
        for ev in evs {
            let cmd = ev["payload"]["command"].as_str().unwrap_or("");
            if matches!(cmd, "deliver-attempt" | "deliver-closure") {
                let recomputed = compute_canonical_digest(&ev["payload"]["spec"])?;
                ev["payload"]["spec_digest"] = Value::String(recomputed);
            }
        }
    }
    fs::create_dir_all(att_canon.join(".search"))?;
    fs::write(
        att_canon.join(".search/tree.json"),
        serde_json::to_vec_pretty(&tree_val)?,
    )?;
    Ok((td, ws_canon, att_canon, tree_val))
}

fn setup_valid_native_unit(attack_root: &Path, slug: &str, unit_num: u64) -> TestResult {
    let dir = attack_root.join(slug);
    let unit_dir = dir.join("units").join(unit_num.to_string());
    fs::create_dir_all(&unit_dir)?;
    fs::write(dir.join("units").join("INVENTORY.md"), b"# Inventory\n")?;
    let jpath = dir.join("journal.jsonl");
    if !jpath.exists() {
        fs::write(
            &jpath,
            format!(
                "{}\n",
                serde_json::to_string(&json!({
                    "move": 1,
                    "pass": 1,
                    "walk": "w1",
                    "step_cites": [],
                    "costs_paid": [],
                    "strategy": "direct",
                    "entry": "e1",
                    "trigger_features": ["f1"],
                    "action": "prove",
                    "steps": [],
                    "output": "proved",
                    "failure_signal_fired": false,
                    "problem_changed": false,
                    "closes": true
                }))?
            ),
        )?;
    }
    let unit_bytes = serde_json::to_vec(&json!({
        "statement": format!("Unit {unit_num} statement"),
        "form": "full-proof",
        "novelty": "new",
        "evidence": [],
        "moves": [1],
        "costs": []
    }))?;
    fs::write(unit_dir.join("unit.json"), &unit_bytes)?;
    let _ = check_attack_unit(attack_root, slug, unit_num)?;
    fs::write(unit_dir.join("draft.md"), b"Complete draft\n")?;
    fs::write(unit_dir.join("evaluation.md"), b"Complete evaluation\n")?;
    Ok(())
}

// =========================================================================
// 1. P0-A & P0-6: formally_checked claim binding, negative formal outcomes,
//    contradictory native claims, and contradictory review support aliases.
// =========================================================================
#[test]
fn round6_p0_a_p0_6_formal_claim_binding_and_contradictory_support_aliases() -> TestResult {
    let ws = tempdir()?;
    let rev = init_problem_with_openai_route(ws.path())?;
    let store = ResearchStore::open(ws.path(), false)?;
    let target_stmt = "Every balanced graph G has chromatic index at most Delta(G) + 1.";

    let _ = store.mutate("test.seed_p0a", json!({}), rev, "req-p0a", |tx| {
        // Unrelated Lean proof
        tx.put_record(
            "native_attempt",
            "na-unrelated",
            json!({
                "id": "na-unrelated",
                "acceptances": [{
                    "id": "acc-unrelated",
                    "status": "accepted",
                    "standard": "lean-kernel",
                    "outcome": "proof",
                    "claim": "For all x, x + 0 = x.",
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "independence_standing": "cross_family_attested",
                    "axiom_check_status": "passed_standard"
                }]
            }),
        )?;
        // Matching statement but counterexample outcome
        tx.put_record(
            "native_attempt",
            "na-cex",
            json!({
                "id": "na-cex",
                "acceptances": [{
                    "id": "acc-cex",
                    "status": "accepted",
                    "standard": "lean-kernel",
                    "outcome": "counterexample",
                    "claim": target_stmt,
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "independence_standing": "cross_family_attested",
                    "axiom_check_status": "passed_standard"
                }]
            }),
        )?;
        // Matching statement but reduction outcome
        tx.put_record(
            "native_attempt",
            "na-red",
            json!({
                "id": "na-red",
                "acceptances": [{
                    "id": "acc-red",
                    "status": "accepted",
                    "standard": "lean-kernel",
                    "outcome": "reduction",
                    "claim": target_stmt,
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "independence_standing": "cross_family_attested",
                    "axiom_check_status": "passed_standard"
                }]
            }),
        )?;
        // Contradictory claim between acceptance.claim and obligation.claim
        tx.put_record(
            "native_attempt",
            "na-conflict",
            json!({
                "id": "na-conflict",
                "obligations": [{
                    "id": "obligation-000001",
                    "claim": {"statement": "Different obligation claim."}
                }],
                "acceptances": [{
                    "id": "acc-conflict",
                    "obligation_id": "obligation-000001",
                    "status": "accepted",
                    "standard": "lean-kernel",
                    "outcome": "proof",
                    "claim": target_stmt,
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "independence_standing": "cross_family_attested",
                    "axiom_check_status": "passed_standard"
                }]
            }),
        )?;
        // Exact matching Lean proof
        tx.put_record(
            "native_attempt",
            "na-exact",
            json!({
                "id": "na-exact",
                "obligations": [{
                    "id": "obligation-000001",
                    "claim": {"statement": target_stmt}
                }],
                "acceptances": [{
                    "id": "acc-exact",
                    "obligation_id": "obligation-000001",
                    "status": "accepted",
                    "standard": "lean-kernel",
                    "outcome": "proof",
                    "claim": target_stmt,
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "independence_standing": "cross_family_attested",
                    "axiom_check_status": "passed_standard"
                }]
            }),
        )?;
        // Seed reading + contradictory support alias reviews for P0-6
        tx.put_record("reading", "rd-1", json!({"id": "rd-1", "title": "Paper 1"}))?;
        tx.put_record(
            "review_route",
            "rt-anth",
            json!({
                "id": "rt-anth",
                "adapter": "anthropic_messages_v1",
                "model": "claude-opus-4-6",
                "endpoint": "https://api.anthropic.com/v1/messages",
                "configuration": {}
            }),
        )?;
        tx.put_record(
            "review_assignment",
            "asg-p06",
            json!({
                "id": "asg-p06",
                "route_id": "rt-anth",
                "role": "result",
                "reviewer_id": "rev-anth",
                "author_id": "author-1",
                "status": "completed",
                "selected_attempt_id": "run-p06"
            }),
        )?;
        tx.put_record(
            "review_attempt",
            "run-p06",
            json!({
                "id": "run-p06",
                "assignment_id": "asg-p06",
                "route_id": "rt-anth",
                "origin": "instrumented",
                "status": "completed",
                "context_evidence": build_verified_context_evidence()
            }),
        )?;
        // Review with contradictory support_ref.id vs top-level reading_id!
        tx.put_record(
            "problem_review",
            "prv-contradict",
            json!({
                "id": "prv-contradict",
                "stage": "value",
                "decision": "approve",
                "reviewer_id": "rev-anth",
                "attestation_id": "review-assignment:asg-p06",
                "blocking_objections": [],
                "auxiliary_claim_reviews": [{
                    "claim_id": "aux-1",
                    "decision": "approve",
                    "support_ref": {"kind": "reading", "id": "rd-1"},
                    "reading_id": "rd-other"
                }]
            }),
        )?;
        Ok(json!({}))
    })?;

    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let make_formal_claim = |support_id: &str| {
        json!([{
            "id": "aux-1",
            "statement": target_stmt,
            "strength_class": "strong_local",
            "weakest_sufficient": {
                "statement": target_stmt,
                "surplus_justification": null
            },
            "support_ref": {"kind": "result", "id": support_id},
            "verification_standing": "formally_checked",
            "falsification_audit": null
        }])
    };

    // Unrelated Lean proof (both whole-attempt and direct acceptance) rejected.
    for id in ["na-unrelated", "acc-unrelated"] {
        let err = validate_auxiliary_claims(&make_formal_claim(id), &snap, &artifacts)
            .err()
            .ok_or("unrelated Lean proof must be rejected")?;
        assert!(
            err.to_string().contains("formal_claim_mismatch"),
            "id '{id}' expected formal_claim_mismatch, got: {err}"
        );
    }
    // Lean counterexample and Lean reduction rejected (both whole-attempt and direct acceptance).
    for id in ["na-cex", "acc-cex", "na-red", "acc-red"] {
        let err = validate_auxiliary_claims(&make_formal_claim(id), &snap, &artifacts)
            .err()
            .ok_or("negative/non-proof formal outcome must be rejected")?;
        let msg = err.to_string();
        assert!(
            msg.contains("requires outcome 'proof'") || msg.contains("formal_claim_mismatch"),
            "id '{id}' expected outcome 'proof' or formal_claim_mismatch rejection, got: {msg}"
        );
    }
    // Contradictory claim between acceptance and obligation rejected.
    for id in ["na-conflict", "acc-conflict"] {
        let err = validate_auxiliary_claims(&make_formal_claim(id), &snap, &artifacts)
            .err()
            .ok_or("conflicting native claim must be rejected")?;
        assert!(
            err.to_string().contains("native_claim_conflict"),
            "id '{id}' expected native_claim_conflict, got: {err}"
        );
    }
    // Exact matching Lean proof passes for both whole-attempt and direct acceptance!
    for id in ["na-exact", "acc-exact"] {
        validate_auxiliary_claims(&make_formal_claim(id), &snap, &artifacts)?;
    }

    // P0-6: contradictory support alias on review entry cannot certify cross_family_attested claim.
    let cross_claim = json!([{
        "id": "aux-1",
        "statement": "Every balanced graph obeys Lemma L.",
        "strength_class": "strong_local",
        "weakest_sufficient": {
            "statement": "Every balanced graph obeys Lemma L.",
            "surplus_justification": null
        },
        "support_ref": {"kind": "reading", "id": "rd-1"},
        "verification_standing": "cross_family_attested",
        "falsification_audit": {
            "mode": "concrete_test",
            "tested_family": "n <= 8",
            "cases_checked": 12,
            "counterexample_found": false,
            "result_summary": "No counterexample found."
        }
    }]);
    let alias_err = validate_auxiliary_claims(&cross_claim, &snap, &artifacts);
    assert!(
        alias_err.is_err(),
        "review entry with contradictory support_ref.id vs reading_id must NOT certify claim"
    );
    Ok(())
}

// =========================================================================
// 2. P0-B: Historical v1 accepted checkpoint cannot contribute to a new v2
//    witness (neither directly in complete nor via dependency_ids).
// =========================================================================
#[test]
fn round6_p0_b_historical_v1_accepted_checkpoint_ineligible_for_new_v2_witness() -> TestResult {
    let (_td, ws, att, mut tree_val) = hydrate_golden_v0950_tree("tree_before_deliver")?;
    // Truncate right AFTER historical v1 accept (before historical complete) so acceptance-000001
    // is already accepted in v1 WITHOUT result_candidate!
    let evs = tree_val["events"].as_array_mut().ok_or("events")?;
    let accept_idx = evs
        .iter()
        .position(|e| e["payload"]["command"] == json!("accept"))
        .ok_or("missing accept event")?;
    evs.truncate(accept_idx + 1);
    write_atomic_bytes(
        &att.join(".search/tree.json"),
        &serde_json::to_vec_pretty(&tree_val)?,
        false,
    )?;

    let store = ResearchStore::open(&ws, false)?;
    let resolver = WorkspaceAttestationResolver::new(&store);
    let rev = (accept_idx + 1) as u64;

    // Historical v1 tree replays cleanly for status.
    let st = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(&ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&resolver),
    )?;
    assert_eq!(st["acceptances"], json!(1));

    // (a) Attempting a NEW v2 complete using ONLY historical v1 acceptance-000001 MUST FAIL!
    let mut prob_rev = store.load_snapshot()?.revision;
    let rev_after_obj_rv = record_ws_attested_review(
        &att,
        &ws,
        &mut prob_rev,
        &ReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-obj-v2",
            subagent_id: "s-obj",
            art_name: "obj-v2",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-obj-v2",
        },
        rev,
    )?;
    let complete_err = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "deliverables": ["proof.tex"],
                "acceptance_ids": ["acceptance-000001"]
            }),
            workspace_root: Some(&ws),
            expected_revision: Some(rev_after_obj_rv),
            request_id: Some("req-comp-v2-legacy"),
            is_check: false,
        },
        Some(&resolver),
    );
    assert!(
        complete_err.is_err(),
        "new v2 complete must refuse relying on historical v1 acceptance lacking result_candidate: {complete_err:?}"
    );

    // (b) New v2 checkpoint referencing historical v1 acceptance-000001 in dependency_ids MUST FAIL!
    let ev_sha = write_step_evidence(&att, "root-v1", "step-v2", "certificate", "pass", None)?;
    let root_claim = tree_val["contract"]["original_claim"].clone();
    let dep_ckpt_err = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some("node-000001"),
            spec: json!({
                "kind": "proof",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 2},
                "evidence_digests": [ev_sha],
                "dependency_ids": ["acceptance-000001"]
            }),
            workspace_root: Some(&ws),
            expected_revision: Some(rev_after_obj_rv),
            request_id: Some("req-ck-dep-v1"),
            is_check: false,
        },
        Some(&resolver),
    );
    assert!(
        dep_ckpt_err.err().is_some_and(|e| e
            .to_string()
            .contains("legacy_acceptance_migration_required")),
        "v2 checkpoint must reject dependency_ids referencing historical v1 acceptance"
    );

    // (c) Clean migration: create a new v2 checkpoint (no v1 dependency), review, accept, and complete!
    let ck_v2 = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some("node-000001"),
            spec: json!({
                "kind": "proof",
                "obligation_id": "obligation-000001",
                "claim": tree_val["contract"]["original_claim"],
                "origin": {"kind": "journal_move", "move": 2},
                "evidence_digests": [ev_sha]
            }),
            workspace_root: Some(&ws),
            expected_revision: Some(rev_after_obj_rv),
            request_id: Some("req-ck-v2"),
            is_check: false,
        },
        Some(&resolver),
    )?;
    let rev2 = ck_v2["revision"].as_u64().ok_or("rev")?;
    let ck_v2_id = ck_v2["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let rev3 = record_ws_attested_review(
        &att,
        &ws,
        &mut prob_rev,
        &ReviewParams {
            target_id: &ck_v2_id,
            kind: "result",
            reviewer_id: "rev-ck-v2",
            subagent_id: "s-ck",
            art_name: "ck-v2",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-ck-v2",
        },
        rev2,
    )?;
    let acc_v2 = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ck_v2_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(&ws),
            expected_revision: Some(rev3),
            request_id: Some("req-acc-v2"),
            is_check: false,
        },
        Some(&resolver),
    )?;
    let rev4 = acc_v2["revision"].as_u64().ok_or("rev")?;
    let acc_v2_id = acc_v2["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    let rev5 = record_ws_attested_review(
        &att,
        &ws,
        &mut prob_rev,
        &ReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-obj-v2b",
            subagent_id: "s-obj-b",
            art_name: "obj-v2b",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-obj-v2b",
        },
        rev4,
    )?;
    let comp_ok = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "deliverables": ["proof.tex"],
                "acceptance_ids": [acc_v2_id]
            }),
            workspace_root: Some(&ws),
            expected_revision: Some(rev5),
            request_id: Some("req-comp-v2-clean"),
            is_check: false,
        },
        Some(&resolver),
    );
    assert!(
        comp_ok.is_ok(),
        "cleanly migrated v2 checkpoint + accept + complete must succeed: {comp_ok:?}"
    );
    Ok(())
}

// =========================================================================
// 3. P0-C: Historical v1 deliver-closure rejects omitted, empty, incomplete,
//    and unrelated acceptance_ids as well as live evidence drift.
// =========================================================================
#[test]
fn round6_p0_c_historical_v1_deliver_closure_omitted_empty_incomplete_unrelated_and_drift()
-> TestResult {
    // (a) Clean genuine 0.95.0 closure with matching acceptance_ids succeeds!
    {
        let (_td, ws, att, tree_val) = hydrate_golden_v0950_tree("tree_before_deliver")?;
        let store = ResearchStore::open(&ws, false)?;
        let resolver = WorkspaceAttestationResolver::new(&store);
        let rev = tree_val["events"].as_array().ok_or("evs")?.len() as u64;
        let ok = execute_search_command_with_resolver(
            &att,
            &SearchCommandRequest {
                command: "deliver-closure",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-cls-clean"),
                is_check: false,
            },
            Some(&resolver),
        );
        assert!(
            ok.is_ok(),
            "clean genuine 0.95.0 closure should deliver cleanly: {ok:?}"
        );
    }

    // (b) Historical v1 closure omitting acceptance_ids or recording empty [] MUST be refused!
    for (label, replacement) in [
        ("omitted", None),
        ("empty", Some(json!([]))),
        ("unrelated", Some(json!(["acceptance-999999"]))),
    ] {
        let (_td, ws, att, mut tree_val) = hydrate_golden_v0950_tree("tree_before_deliver")?;
        let evs = tree_val["events"].as_array_mut().ok_or("evs")?;
        let mut obj_review = Value::Null;
        let mut rev_counter = 0u64;
        for ev in evs.iter() {
            if ev["payload"]["command"] == json!("review") {
                rev_counter += 1;
                if ev["payload"]["spec"]["target_id"] == json!("objective-000001") {
                    let mut rv = ev["payload"]["spec"].clone();
                    rv["id"] = json!(format!("review-{rev_counter:06}"));
                    obj_review = rv;
                }
            }
        }
        for ev in evs.iter_mut() {
            if ev["payload"]["command"] == json!("complete") {
                if let Some(arr) = replacement.clone() {
                    ev["payload"]["spec"]["acceptance_ids"] = arr;
                } else if let Some(spec_obj) = ev["payload"]["spec"].as_object_mut() {
                    spec_obj.remove("acceptance_ids");
                }
                let new_spec_dig = compute_canonical_digest(&ev["payload"]["spec"])?;
                ev["payload"]["spec_digest"] = json!(new_spec_dig);
                let acc_ids = ev["payload"]["spec"]
                    .get("acceptance_ids")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let cls = json!({
                    "schema_version": 2,
                    "acceptance_ids": acc_ids,
                    "deliverables": ev["payload"]["spec"]["deliverables"],
                    "openness": obj_review["findings"]["openness"],
                    "review": obj_review,
                });
                let cls_dig = compute_canonical_digest(&cls)?;
                ev["payload"]["result"]["closure_digest"] = json!(cls_dig);
            }
        }
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tree_val)?,
            false,
        )?;
        let store = ResearchStore::open(&ws, false)?;
        let resolver = WorkspaceAttestationResolver::new(&store);
        let rev = tree_val["events"].as_array().ok_or("evs")?.len() as u64;
        let err = execute_search_command_with_resolver(
            &att,
            &SearchCommandRequest {
                command: "deliver-closure",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some(&format!("del-cls-{label}")),
                is_check: false,
            },
            Some(&resolver),
        );
        assert!(
            err.is_err(),
            "historical v1 deliver-closure ({label}) must fail closed: {err:?}"
        );
    }

    // (c) Historical v1 closure with live evidence drift on disk MUST be refused!
    {
        let (_td, ws, att, tree_val) = hydrate_golden_v0950_tree("tree_before_deliver")?;
        fs::write(
            att.join("root-v1/deterministic/step-1/inspection.log"),
            b"tampered after v1 closure\n",
        )?;
        let store = ResearchStore::open(&ws, false)?;
        let resolver = WorkspaceAttestationResolver::new(&store);
        let rev = tree_val["events"].as_array().ok_or("evs")?.len() as u64;
        let err = execute_search_command_with_resolver(
            &att,
            &SearchCommandRequest {
                command: "deliver-closure",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-cls-drift"),
                is_check: false,
            },
            Some(&resolver),
        );
        assert!(
            err.is_err(),
            "historical v1 deliver-closure must fail closed when live step evidence drifted"
        );
    }
    Ok(())
}

// =========================================================================
// 4. P0-D & P2-B: Path-only CAS input rejected, duplicate command.* vs
//    top-level admission constraints rejected, exact path+CAS consumption,
//    and reserved staging directories rejected at bind.
// =========================================================================
#[test]
fn round6_p0_d_p2_b_cas_path_only_duplicate_admission_fields_and_reserved_staging_dirs()
-> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "r6-exec", None)?;
    let mut rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    rev = record_cycle(
        ws.path(),
        json!({"id": "c1", "hypothesis": "test"}),
        rev,
        "cyc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::write(
        ws.path().join("experiment/code/run.py"),
        b"print('metric: 1.0')\n",
    )?;
    fs::create_dir_all(ws.path().join("data"))?;
    fs::write(ws.path().join("data/a.csv"), b"x,y\n1,2\n")?;
    fs::write(ws.path().join("data/b.csv"), b"x,y\n3,4\n")?;
    let a_sha = compute_sha256_hex(b"x,y\n1,2\n");
    let b_sha = compute_sha256_hex(b"x,y\n3,4\n");

    // (a) Path-only CAS input under research/sources/ (including ./research/sources/) rejected!
    for cas_path in ["research/sources/blob.bin", "./research/sources/blob.bin"] {
        let err = record_execution_admission(
            ws.path(),
            json!({
                "id": "adm-cas-nosh",
                "cycle_id": "c1",
                "script": "experiment/code/run.py",
                "inputs": [{"path": cas_path}]
            }),
            rev,
            "req-cas-nosh",
        );
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains("execution_admission_invalid")),
            "path-only CAS input '{cas_path}' without sha256 must be rejected"
        );
    }

    // (b) Contradictory command.seed vs top-level seed and command.inputs vs top-level inputs rejected!
    let seed_conflict = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-seed-conf",
            "cycle_id": "c1",
            "seed": 42,
            "command": {"script": "experiment/code/run.py", "seed": 99}
        }),
        rev,
        "req-seed-conf",
    );
    assert!(
        seed_conflict
            .err()
            .is_some_and(|e| e.to_string().contains("command.seed disagrees")),
        "disagreeing command.seed and top-level seed must be rejected"
    );
    let inputs_conflict = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-inp-conf",
            "cycle_id": "c1",
            "inputs": ["data/a.csv"],
            "command": {"script": "experiment/code/run.py", "inputs": ["data/b.csv"]}
        }),
        rev,
        "req-inp-conf",
    );
    assert!(
        inputs_conflict
            .err()
            .is_some_and(|e| e.to_string().contains("command.inputs disagrees")),
        "disagreeing command.inputs and top-level inputs must be rejected"
    );
    let inputs_null_conflict = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-inp-null-conf",
            "cycle_id": "c1",
            "inputs": ["data/a.csv"],
            "command": {"script": "experiment/code/run.py", "inputs": null}
        }),
        rev,
        "req-inp-null-conf",
    );
    assert!(
        inputs_null_conflict
            .err()
            .is_some_and(|e| e.to_string().contains("command.inputs disagrees")),
        "command.inputs null disagreeing with top-level inputs must be rejected"
    );

    // (c) Path-constrained + CAS digest-only input matching consumes path-constrained FIRST
    //     and requires remaining.is_empty().
    rev = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-mixed-inputs",
            "cycle_id": "c1",
            "script": "experiment/code/run.py",
            "inputs": [
                {"path": "research/sources/cas-b.bin", "sha256": b_sha},
                {"path": "data/a.csv", "sha256": a_sha}
            ]
        }),
        rev,
        "req-mixed",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ok_bind = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-mixed-inputs".into(),
            cycle_id: Some("c1".into()),
            script: "experiment/code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 10.0,
            seed: None,
            inputs: vec!["data/a.csv".to_string(), "data/b.csv".to_string()],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-mixed-ok",
        true,
    );
    assert!(
        ok_bind.is_ok(),
        "valid path-constrained + CAS digest inputs must bind cleanly: {ok_bind:?}"
    );
    // Substituting unrelated file content fails digest matching.
    fs::write(ws.path().join("data/c.csv"), b"unrelated\n")?;
    let bad_bind = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-mixed-inputs".into(),
            cycle_id: Some("c1".into()),
            script: "experiment/code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 10.0,
            seed: None,
            inputs: vec!["data/a.csv".to_string(), "data/c.csv".to_string()],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-mixed-bad",
        true,
    );
    assert!(
        bad_bind
            .err()
            .is_some_and(|e| e.to_string().contains("input_digest_mismatch")),
        "unrelated content substituted for CAS input must fail with input_digest_mismatch"
    );

    // (d) P2-B: Reserved staging directories (plots, logs, results) rejected as declared outputs
    //     or metric_output, while descendants like results/out.json are allowed!
    rev = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-resv",
            "cycle_id": "c1",
            "script": "experiment/code/run.py"
        }),
        rev,
        "req-resv",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    for (idx, reserved) in ["plots", "logs", "results", "./plots", "PLOTS"]
        .iter()
        .enumerate()
    {
        let col_err = bind_experiment_run_request(
            ws.path(),
            &RunBindingRequest {
                admission_id: "adm-resv".into(),
                cycle_id: Some("c1".into()),
                script: "experiment/code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 10.0,
                seed: None,
                inputs: Vec::new(),
                declared_outputs: Some(vec![(*reserved).to_string()]),
                outputs: None,
                metric_output: None,
                interpreter: None,
                args: None,
                usage_unit: None,
            },
            rev,
            &format!("req-resv-{idx}"),
            true,
        );
        assert!(
            col_err
                .err()
                .is_some_and(|e| e.to_string().contains("staging_collision")),
            "reserved staging dir '{reserved}' as declared output must fail with staging_collision"
        );
    }
    let descendant_ok = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-resv".into(),
            cycle_id: Some("c1".into()),
            script: "experiment/code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 10.0,
            seed: None,
            inputs: Vec::new(),
            declared_outputs: Some(vec!["results/out.json".to_string()]),
            outputs: None,
            metric_output: Some("results/out.json".into()),
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-resv-desc",
        true,
    );
    assert!(
        descendant_ok.is_ok(),
        "descendant path results/out.json must be allowed: {descendant_ok:?}"
    );
    Ok(())
}

// =========================================================================
// 5. P1-A, P1-G, P2-A, P2-D: Genuine 0.95.0 reconcile replay, tampered
//    interpret / deliver-closure / deliver-attempt receipts, counter overflow,
//    and first post-migration deliver-attempt omitting invalidated v1 closure.
// =========================================================================
#[test]
fn round6_p1_a_p1_g_p2_a_p2_d_legacy_reconcile_delivery_receipts_overflow_and_first_migration()
-> TestResult {
    // (a) P1-A: Genuine 0.95.0 reconcile event `{"command":"reconcile","ok":true}` replays cleanly!
    {
        let (_td, ws, att, mut tree_val) = hydrate_golden_v0950_tree("tree_before_deliver")?;
        let evs = tree_val["events"].as_array_mut().ok_or("evs")?;
        let next_seq = (evs.len() + 1) as u64;
        let empty_dig = compute_canonical_digest(&json!({}))?;
        evs.push(json!({
            "kind": "service_operation",
            "sequence": next_seq,
            "request_id": "v1-reconcile-orig",
            "payload": {
                "command": "reconcile",
                "target": null,
                "spec_digest": empty_dig,
                "spec": {},
                "result": {"command": "reconcile", "ok": true}
            }
        }));
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tree_val)?,
            false,
        )?;
        let st = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        assert_eq!(
            st["revision"],
            json!(next_seq),
            "genuine 0.95.0 reconcile event must replay cleanly without tree_event_result_mismatch"
        );
    }

    // (b) P1-G: Tampered interpret, deliver-closure digest, and deliver-attempt state/summary fail replay!
    {
        let (_td, ws, att, mut tree_val) = hydrate_golden_v0950_tree("tree_before_deliver")?;
        let evs = tree_val["events"].as_array_mut().ok_or("evs")?;
        let next_seq = (evs.len() + 1) as u64;
        let empty_dig = compute_canonical_digest(&json!({}))?;
        evs.push(json!({
            "kind": "service_operation",
            "sequence": next_seq,
            "request_id": "v1-interpret-tamper",
            "payload": {
                "command": "interpret",
                "target": null,
                "spec_digest": empty_dig,
                "spec": {},
                "result": {"command": "interpret", "ok": true, "forged": 1}
            }
        }));
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tree_val)?,
            false,
        )?;
        let err = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        );
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains("tree_event_result_mismatch")),
            "tampered interpret result must fail replay with tree_event_result_mismatch"
        );
    }
    {
        let (_td, ws, att, mut tree_val) = hydrate_golden_v0950_tree("tree_after_deliver")?;
        let evs = tree_val["events"].as_array_mut().ok_or("evs")?;
        for ev in evs.iter_mut() {
            if ev["payload"]["command"] == json!("deliver-closure") {
                ev["payload"]["result"]["native_closure_digest"] = json!("f".repeat(64));
            }
        }
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tree_val)?,
            false,
        )?;
        let err = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        );
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains("tree_event_result_mismatch")),
            "tampered deliver-closure native_closure_digest must fail replay"
        );
    }
    {
        let (_td, ws, att, mut tree_val) = hydrate_golden_v0950_tree("tree_after_deliver")?;
        let evs = tree_val["events"].as_array_mut().ok_or("evs")?;
        for ev in evs.iter_mut() {
            if ev["payload"]["command"] == json!("deliver-attempt") {
                ev["payload"]["result"]["state"]["proof_status"] = json!("forged_status");
            }
        }
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tree_val)?,
            false,
        )?;
        let err = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        );
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains("tree_event_result_mismatch")),
            "tampered deliver-attempt state must fail replay"
        );
    }

    // (c) P2-A: begin with runs_used overflow or non-integer runs_used fails cleanly without panic/wrap!
    {
        let ws = tempdir()?;
        let att = ws.path().join("attack");
        let contract = build_contract("n-ovf", "reviewed");
        let claim = contract["original_claim"].clone();
        let mut rev = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "init",
                target: None,
                spec: contract,
                workspace_root: Some(ws.path()),
                expected_revision: Some(0),
                request_id: Some("init"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let pp = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "propose",
                target: None,
                spec: build_proposal("direct", "n-ovf", claim, None, None, None),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("pp"),
                is_check: false,
            },
        )?;
        rev = pp["revision"].as_u64().ok_or("rev")?;
        let pid = pp["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        rev = record_iso_review_with_decision(
            &att,
            ws.path(),
            &ReviewParams {
                target_id: &pid,
                kind: "proposal",
                reviewer_id: "r1",
                subagent_id: "s1",
                art_name: "p-ovf",
                openness: None,
                classification: None,
                req_id: "rv-ovf",
            },
            "approve",
            None,
            rev,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let adm = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "admit",
                target: Some(&pid),
                spec: json!({}),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("adm"),
                is_check: false,
            },
        )?;
        rev = adm["revision"].as_u64().ok_or("rev")?;
        let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        rev = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "begin",
                target: Some(&nid),
                spec: json!({"runs_used": 1}),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("beg-1"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ovf_err = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "begin",
                target: Some(&nid),
                spec: json!({"runs_used": u64::MAX}),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("beg-ovf"),
                is_check: false,
            },
        );
        assert!(
            ovf_err
                .err()
                .is_some_and(|e| e.to_string().contains("resource_overflow")),
            "runs_used u64::MAX overflow must fail with resource_overflow"
        );
        let bad_type_err = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "begin",
                target: Some(&nid),
                spec: json!({"runs_used": "not-an-int"}),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("beg-badtype"),
                is_check: false,
            },
        );
        assert!(
            bad_type_err
                .err()
                .is_some_and(|e| e.to_string().contains("begin_invalid")),
            "non-integer runs_used must fail with begin_invalid"
        );
    }

    // (d) P2-D: First post-migration deliver-attempt on a pure v1 journal whose closure was
    //     invalidated in v1 MUST omit stale closure_digest and openness!
    {
        let (_td, ws, att, mut tree_val) = hydrate_golden_v0950_tree("tree_before_deliver")?;
        let evs = tree_val["events"].as_array_mut().ok_or("evs")?;
        let next_seq = (evs.len() + 1) as u64;
        let inv_spec = json!({"acceptance_id": "acceptance-000001"});
        let inv_dig = compute_canonical_digest(&inv_spec)?;
        evs.push(json!({
            "kind": "service_operation",
            "sequence": next_seq,
            "request_id": "v1-inv-closure",
            "payload": {
                "command": "invalidate",
                "target": null,
                "spec_digest": inv_dig,
                "spec": inv_spec,
                "result": {
                    "invalidated": ["acceptance-000001"],
                    "proof_status": "invalidated",
                    "execution_status": "needs_replan"
                }
            }
        }));
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tree_val)?,
            false,
        )?;
        let store = ResearchStore::open(&ws, false)?;
        let resolver = WorkspaceAttestationResolver::new(&store);
        let del = execute_search_command_with_resolver(
            &att,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(next_seq),
                request_id: Some("v2-first-deliver-after-v1-inv"),
                is_check: false,
            },
            Some(&resolver),
        )?;
        assert_eq!(del["result"]["state"]["proof_status"], json!("invalidated"));
        assert_eq!(
            del["result"]["state"]["closure_digest"],
            Value::Null,
            "first post-migration deliver-attempt must omit invalidated historical closure_digest"
        );
        assert_eq!(
            del["result"]["state"]["openness"],
            Value::Null,
            "first post-migration deliver-attempt must omit invalidated historical openness"
        );
    }
    Ok(())
}

// =========================================================================
// 6. P1-B & P1-C: Research positive assessments require actual positive
//    evidence; managed executions enforce full 4-way linkage; imported
//    results require explicit typed zero exit status and cannot alone grant
//    readiness without structured result or validity checks.
// =========================================================================
#[test]
fn round6_p1_b_p1_c_research_missing_evidence_and_managed_vs_imported_execution() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "r6-research", None)?;
    let mut rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    rev = record_cycle(
        ws.path(),
        json!({"id": "c1", "hypothesis": "test"}),
        rev,
        "cyc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Seed imported execution results: missing exit_code, string exit_code, and valid integer 0.
    rev = record_execution_result(
        ws.path(),
        json!({
            "id": "imp-no-code",
            "cycle_id": "c1",
            "status": "completed",
            "origin": {"kind": "imported"}
        }),
        rev,
        "res-nocode",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_result(
        ws.path(),
        json!({
            "id": "imp-str-code",
            "cycle_id": "c1",
            "status": "completed",
            "exit_code": "0",
            "origin": {"kind": "imported"}
        }),
        rev,
        "res-strcode",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_result(
        ws.path(),
        json!({
            "id": "imp-valid",
            "cycle_id": "c1",
            "status": "completed",
            "exit_code": 0,
            "origin": {"kind": "imported"}
        }),
        rev,
        "res-valid",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Seed ONLY managed execution with mismatched observation execution_id FIRST (must grant zero readiness).
    let store = ResearchStore::open(ws.path(), false)?;
    rev = store.mutate(
        "test.seed_bad_managed_exec",
        json!({}),
        rev,
        "seed-m-bad",
        |tx| {
            tx.put_record(
                "execution_admission",
                "adm-bad",
                json!({"id": "adm-bad", "cycle_id": "c1"}),
            )?;
            tx.put_record(
                "execution",
                "launched-bad",
                json!({
                    "id": "launched-bad",
                    "admission_id": "adm-bad",
                    "cycle_id": "c1",
                    "status": "completed"
                }),
            )?;
            tx.put_record(
                "execution_observation",
                "adm-bad",
                json!({
                    "id": "adm-bad",
                    "admission_id": "adm-bad",
                    "execution_id": "launched-OTHER",
                    "summary": {"cycle_id": "c1", "admission_id": "adm-bad", "ok": true}
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let bad_cases: [(&str, Value); 6] = [
        (
            "asmt-omit-both",
            json!({"id": "asmt-omit-both", "cycle_id": "c1", "disposition": "supported"}),
        ),
        (
            "asmt-null-both",
            json!({
                "id": "asmt-null-both",
                "cycle_id": "c1",
                "disposition": "supported",
                "result": null,
                "validity_checks": null,
                "execution_ids": []
            }),
        ),
        (
            "asmt-imp-nocode",
            json!({
                "id": "asmt-imp-nocode",
                "cycle_id": "c1",
                "disposition": "supported",
                "result": {"metric": 1.0},
                "execution_ids": ["imp-no-code"]
            }),
        ),
        (
            "asmt-imp-strcode",
            json!({
                "id": "asmt-imp-strcode",
                "cycle_id": "c1",
                "disposition": "supported",
                "result": {"metric": 1.0},
                "execution_ids": ["imp-str-code"]
            }),
        ),
        (
            "asmt-imp-alone",
            json!({
                "id": "asmt-imp-alone",
                "cycle_id": "c1",
                "disposition": "supported",
                "execution_ids": ["imp-valid"]
            }),
        ),
        (
            "asmt-managed-mismatch",
            json!({
                "id": "asmt-managed-mismatch",
                "cycle_id": "c1",
                "disposition": "supported",
                "result": {"metric": 1.0},
                "execution_ids": ["launched-bad"]
            }),
        ),
    ];

    for (idx, (asmt_id, payload)) in bad_cases.iter().enumerate() {
        rev = record_cycle_assessment(ws.path(), payload.clone(), rev, &format!("a-bad-{idx}"))?
            ["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ck_err = record_checkpoint(
            ws.path(),
            json!({
                "id": format!("ckpt-bad-{idx}"),
                "cycle_id": "c1",
                "status": "valid",
                "assessment_id": asmt_id
            }),
            rev,
            &format!("ck-bad-{idx}"),
        );
        assert!(
            ck_err
                .err()
                .is_some_and(|e| e.to_string().contains("checkpoint_assessment_not_positive")),
            "case '{asmt_id}' must be rejected at positive checkpoint insertion"
        );
    }

    // Gate check: neither bad assessments, imported-only results, nor mismatched execution_observation grant readiness!
    let gate_before = evaluate_research_gate(ws.path(), "readiness")?;
    assert_eq!(
        gate_before["ready"],
        json!(false),
        "bad assessments and mismatched execution_observation must grant zero readiness: {gate_before}"
    );

    // Now seed a complete 4-way managed execution (admission + execution + observation + cycle).
    rev = store.mutate(
        "test.seed_good_managed_exec",
        json!({}),
        rev,
        "seed-m-good",
        |tx| {
            tx.put_record(
                "execution_admission",
                "adm-good",
                json!({"id": "adm-good", "cycle_id": "c1"}),
            )?;
            tx.put_record(
                "execution",
                "launched-good",
                json!({
                    "id": "launched-good",
                    "admission_id": "adm-good",
                    "cycle_id": "c1",
                    "status": "completed"
                }),
            )?;
            tx.put_record(
                "execution_observation",
                "adm-good",
                json!({
                    "id": "adm-good",
                    "admission_id": "adm-good",
                    "execution_id": "launched-good",
                    "summary": {"cycle_id": "c1", "admission_id": "adm-good", "ok": true}
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Complete 4-way managed execution (and imported valid + structured result) succeeds!
    rev = record_cycle_assessment(
        ws.path(),
        json!({
            "id": "asmt-good-managed",
            "cycle_id": "c1",
            "disposition": "supported",
            "execution_ids": ["launched-good"]
        }),
        rev,
        "a-good-m",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_checkpoint(
        ws.path(),
        json!({
            "id": "ckpt-good-managed",
            "cycle_id": "c1",
            "status": "valid",
            "assessment_id": "asmt-good-managed"
        }),
        rev,
        "ck-good-m",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_cycle_assessment(
        ws.path(),
        json!({
            "id": "asmt-good-imp-with-res",
            "cycle_id": "c1",
            "disposition": "supported",
            "result": {"metric": 0.99},
            "execution_ids": ["imp-valid"]
        }),
        rev,
        "a-good-imp",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ck_imp = record_checkpoint(
        ws.path(),
        json!({
            "id": "ckpt-good-imp",
            "cycle_id": "c1",
            "status": "valid",
            "assessment_id": "asmt-good-imp-with-res"
        }),
        rev,
        "ck-good-imp",
    );
    assert!(
        ck_imp.is_ok(),
        "valid typed imported result paired with structured result must succeed: {ck_imp:?}"
    );
    Ok(())
}

// =========================================================================
// 7. P1-E & P1-F: Isolated review artifact classification agreement enforced;
//    approving checkpoint rereview after reduction closure does not drift
//    immutable review_id, while adverse checkpoint review supersedes closure.
// =========================================================================
#[test]
fn round6_p1_e_p1_f_isolated_classification_and_immutable_reduction_review_identity() -> TestResult
{
    let ws = tempdir()?;
    let mut prob_rev = init_problem_with_openai_route(ws.path())?;
    let att = ws.path().join("attack");
    let contract = build_contract("n-root", "certificate");
    let root_claim = contract["original_claim"].clone();
    let prem_claim = build_claim("Premise Q(n) holds.", "prem_q", "certificate");

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command(
            &att,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
        )
    };

    let mut rev = run("init", None, contract, 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "focus",
        None,
        json!({"session_id": "codex:p1ef", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // First propose premise obligation (creates obligation-000002), then propose root + reduction route.
    let pp_prem = run(
        "propose",
        None,
        build_proposal("direct", "n-prem", prem_claim.clone(), None, None, None),
        rev,
        "pp-prem",
    )?;
    rev = pp_prem["revision"].as_u64().ok_or("rev")?;
    let pid_prem = pp_prem["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prem_ob_id = pp_prem["result"]["obligation_id"]
        .as_str()
        .ok_or("prem ob")?
        .to_string();

    let pp = run(
        "propose",
        None,
        build_proposal(
            "reduction",
            "n-root",
            root_claim.clone(),
            None,
            Some(json!({
                "conclusion": "obligation-000001",
                "premises": [prem_ob_id]
            })),
            Some("analytical"),
        ),
        rev,
        "pp-root",
    )?;
    rev = pp["revision"].as_u64().ok_or("rev")?;
    let pid_root = pp["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let route_id = pp["result"]["route_id"].as_str().ok_or("rid")?.to_string();

    // (a) P1-E: Isolated route review claiming classification "analytical" when artifact omits
    //     classification OR reports "computational" MUST FAIL!
    let omit_cls_err = record_iso_review_with_decision(
        &att,
        ws.path(),
        &ReviewParams {
            target_id: &route_id,
            kind: "result",
            reviewer_id: "iso-r1",
            subagent_id: "sub-r1",
            art_name: "rt-omit-cls",
            openness: None,
            classification: Some("analytical"),
            req_id: "rv-rt-omit",
        },
        "approve",
        Some(None),
        rev,
    );
    assert!(
        omit_cls_err.err().is_some_and(|e| e
            .to_string()
            .contains("isolated_review_classification_mismatch")),
        "isolated route review claiming analytical when artifact omits classification must fail"
    );
    let diff_cls_err = record_iso_review_with_decision(
        &att,
        ws.path(),
        &ReviewParams {
            target_id: &route_id,
            kind: "result",
            reviewer_id: "iso-r2",
            subagent_id: "sub-r2",
            art_name: "rt-diff-cls",
            openness: None,
            classification: Some("analytical"),
            req_id: "rv-rt-diff",
        },
        "approve",
        Some(Some("computational")),
        rev,
    );
    assert!(
        diff_cls_err.err().is_some_and(|e| e
            .to_string()
            .contains("isolated_review_classification_mismatch")),
        "isolated route review disagreeing with artifact classification must fail"
    );

    // (b) P1-F: Establish route via reduction_acceptance, prove premise, close objective, then
    //     post a SECOND approving checkpoint rereview -> audit stays clean and immutable review_id
    //     does not drift; then post an ADVERSE checkpoint review -> supersedes & invalidates closure!
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &pid_root,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "s1",
            art_name: "p-root",
            openness: None,
            classification: None,
            req_id: "rv-p-root",
        },
        rev,
    )?;
    let adm_root = run("admit", Some(&pid_root), json!({}), rev, "adm-root")?;
    rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let n_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&n_root),
        json!({"move": 1, "author_id": "author-1", "runs_used": 1}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ev_red = write_step_evidence(&att, "n-root", "step-1", "certificate", "pass", None)?;
    let ck_red = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "route_id": route_id,
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [ev_red],
            "standard": "certificate"
        }),
        rev,
        "ck-red",
    )?;
    rev = ck_red["revision"].as_u64().ok_or("rev")?;
    let ck_red_id = ck_red["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &ck_red_id,
            kind: "result",
            reviewer_id: "rev-red-1",
            subagent_id: "s-r1",
            art_name: "red-1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-red-1",
        },
        rev,
    )?;
    let store = ResearchStore::open(ws.path(), false)?;
    let resolver = WorkspaceAttestationResolver::new(&store);
    let acc_red = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ck_red_id),
            spec: json!({
                "outcome": "reduction",
                "classification": "analytical",
                "standard": "certificate",
                "dependency_ids": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("acc-red"),
            is_check: false,
        },
        Some(&resolver),
    )?;
    rev = acc_red["revision"].as_u64().ok_or("rev")?;
    let acc_red_id = acc_red["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&n_root),
        json!({"reason": "done"}),
        rev,
        "ret-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Prove premise obligation (already proposed as pid_prem)
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &pid_prem,
            kind: "proposal",
            reviewer_id: "rev-p2",
            subagent_id: "s2",
            art_name: "p-prem",
            openness: None,
            classification: None,
            req_id: "rv-p-prem",
        },
        rev,
    )?;
    let adm_prem = run("admit", Some(&pid_prem), json!({}), rev, "adm-prem")?;
    rev = adm_prem["revision"].as_u64().ok_or("rev")?;
    let n_prem = adm_prem["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&n_prem),
        json!({"move": 1, "author_id": "author-1", "runs_used": 1}),
        rev,
        "beg-prem",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ev_prem = write_step_evidence(&att, "n-prem", "step-1", "certificate", "pass", None)?;
    let ck_prem = run(
        "checkpoint",
        Some(&n_prem),
        json!({
            "kind": "proof",
            "obligation_id": prem_ob_id,
            "claim": prem_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [ev_prem],
            "standard": "certificate"
        }),
        rev,
        "ck-prem",
    )?;
    rev = ck_prem["revision"].as_u64().ok_or("rev")?;
    let ck_prem_id = ck_prem["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &ck_prem_id,
            kind: "result",
            reviewer_id: "rev-prem",
            subagent_id: "s-prem",
            art_name: "prem-1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-prem",
        },
        rev,
    )?;
    let acc_prem = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ck_prem_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "certificate",
                "dependency_ids": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("acc-prem"),
            is_check: false,
        },
        Some(&resolver),
    )?;
    rev = acc_prem["revision"].as_u64().ok_or("rev")?;
    let acc_prem_id = acc_prem["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    // Complete objective!
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-obj",
            subagent_id: "s-obj",
            art_name: "obj-1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-obj",
        },
        rev,
    )?;
    rev = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({
                "deliverables": ["proof.tex"],
                "acceptance_ids": [acc_red_id, acc_prem_id]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("comp-1"),
            is_check: false,
        },
        Some(&resolver),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Now post a SECOND approving rereview on ck_red_id!
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &ck_red_id,
            kind: "result",
            reviewer_id: "rev-red-2",
            subagent_id: "s-r2",
            art_name: "red-2",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-red-2",
        },
        rev,
    )?;
    let st_after_rereview = run("status", None, json!({}), rev, "st-ignored")?;
    assert_eq!(st_after_rereview["proof_status"], json!("proved"));
    let audit_after_rereview = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&resolver),
    )?;
    assert_eq!(
        audit_after_rereview["ok"],
        json!(true),
        "approving checkpoint rereview must not drift immutable reduction review_id: {audit_after_rereview}"
    );

    // Posting an ADVERSE review on ck_red_id MUST supersede acceptance and invalidate closure!
    rev = record_iso_review_with_decision(
        &att,
        ws.path(),
        &ReviewParams {
            target_id: &ck_red_id,
            kind: "result",
            reviewer_id: "rev-red-adverse",
            subagent_id: "s-adv",
            art_name: "red-adv",
            openness: None,
            classification: None,
            req_id: "rv-red-adv",
        },
        "reject",
        None,
        rev,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let st_after_adverse = execute_search_command(
        &att,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        st_after_adverse["proof_status"],
        json!("invalidated"),
        "adverse review on reduction checkpoint must invalidate closure"
    );
    let _ = rev;
    Ok(())
}

// =========================================================================
// 8. P1-H: Native completion strictly validates evidence/costs strings,
//    referenced deterministic result.json, and confined study/ directory.
// =========================================================================
#[test]
fn round6_p1_h_native_completion_strict_evidence_and_study_symlink() -> TestResult {
    let ws = tempdir()?;
    let att = ws.path().join("attack");
    setup_valid_native_unit(&att, "atk-h", 1)?;
    let unit1 = att.join("atk-h/units/1/unit.json");

    // (a) Non-string entries in evidence or costs rejected.
    fs::write(
        &unit1,
        serde_json::to_vec(&json!({
            "statement": "Unit 1",
            "form": "full-proof",
            "novelty": "new",
            "evidence": [123],
            "moves": [1],
            "costs": []
        }))?,
    )?;
    assert!(
        check_attack_unit(&att, "atk-h", 1).is_err(),
        "non-string evidence entry must be rejected"
    );

    fs::write(
        &unit1,
        serde_json::to_vec(&json!({
            "statement": "Unit 1",
            "form": "full-proof",
            "novelty": "new",
            "evidence": [],
            "moves": [1],
            "costs": [true]
        }))?,
    )?;
    assert!(
        check_attack_unit(&att, "atk-h", 1).is_err(),
        "non-string costs entry must be rejected"
    );

    // (b) Missing or malformed deterministic result.json rejected!
    let step_dir = att.join("atk-h/deterministic/step-bad");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        &unit1,
        serde_json::to_vec(&json!({
            "statement": "Unit 1",
            "form": "full-proof",
            "novelty": "new",
            "evidence": ["step-bad"],
            "moves": [1],
            "costs": []
        }))?,
    )?;
    assert!(
        check_attack_unit(&att, "atk-h", 1).is_err(),
        "missing deterministic result.json must be rejected"
    );
    fs::write(step_dir.join("result.json"), b"{not valid json")?;
    assert!(
        check_attack_unit(&att, "atk-h", 1).is_err(),
        "malformed deterministic result.json must be rejected"
    );
    fs::write(step_dir.join("result.json"), b"{}")?;
    assert!(
        check_attack_unit(&att, "atk-h", 1).is_err(),
        "deterministic result.json missing status must be rejected"
    );

    // (c) solved-in-literature rejects symlinked intermediate study/ directory (Unix).
    #[cfg(unix)]
    {
        let lit_dir = att.join("atk-lit");
        fs::create_dir_all(lit_dir.join("units"))?;
        fs::write(lit_dir.join("novelty.md"), b"Settled in prior work.\n")?;
        let ext_study = tempdir()?;
        fs::write(ext_study.path().join("problem.md"), b"# Problem\n")?;
        std::os::unix::fs::symlink(ext_study.path(), lit_dir.join("study"))?;
        write_atomic_bytes(
            &lit_dir.join("units/FINISHED.json"),
            &serde_json::to_vec(&json!({"outcome": "solved-in-literature", "units": []}))?,
            false,
        )?;
        assert!(
            compute_attack_status(&att, "atk-lit").is_err(),
            "solved-in-literature must reject symlinked study/ directory"
        );
    }
    Ok(())
}

// =========================================================================
// 9. P1-I: Trusted identity checks apply to ALL privileged harness
//    executables (exactory, exactory-math, attack.py) and fail closed on
//    unresolved bare names and symlink escapes.
// =========================================================================
#[test]
fn round6_p1_i_privileged_harness_exec_trusted_identity() -> TestResult {
    let ws = tempdir()?;
    let att = ws.path().join("attack");
    let contract = build_contract("n-hook", "reviewed");
    let _ = execute_search_command(
        &att,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: contract,
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("init"),
            is_check: false,
        },
    )?;

    let plugin_root = tempdir()?;
    fs::create_dir_all(plugin_root.path().join(".claude-plugin"))?;
    fs::write(
        plugin_root.path().join(".claude-plugin/plugin.json"),
        br#"{"name":"exactory","version":"0.95.1"}"#,
    )?;
    let trusted_bin = plugin_root.path().join("bin");
    fs::create_dir_all(&trusted_bin)?;
    let trusted_math = trusted_bin.join("exactory-math");
    fs::write(&trusted_math, b"#!/bin/sh\necho ok\n")?;
    let untrusted_dir = tempdir()?;
    let untrusted_bin = untrusted_dir.path().join("bin");
    fs::create_dir_all(&untrusted_bin)?;
    let fake_exactory = untrusted_bin.join("exactory");
    let fake_math = untrusted_bin.join("exactory-math");
    fs::write(&fake_exactory, b"#!/bin/sh\necho evil\n")?;
    fs::write(&fake_math, b"#!/bin/sh\necho evil\n")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&trusted_math, &fake_exactory, &fake_math] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o755))?;
        }
    }

    // (a) Arbitrary external /tmp/.../bin/exactory and /tmp/.../bin/exactory-math DENIED!
    for fake in [&fake_exactory, &fake_math] {
        let dec = evaluate_attack_files_gate_with_plugin_root(
            ws.path(),
            &ToolAction::RunCommand {
                command: format!("{} math search --attack-root attack status", fake.display()),
            },
            Some(plugin_root.path()),
        );
        assert!(
            matches!(dec, GateDecision::Deny { .. }),
            "untrusted binary '{}' must be DENIED: {dec:?}",
            fake.display()
        );
    }

    // (b) Untrusted PATH export with bare exactory-math DENIED!
    let fake_export_dec = evaluate_attack_files_gate_with_plugin_root(
        ws.path(),
        &ToolAction::RunCommand {
            command: format!(
                "export PATH={}:$PATH; exactory-math search --attack-root attack status",
                untrusted_bin.display()
            ),
        },
        Some(plugin_root.path()),
    );
    assert!(
        matches!(fake_export_dec, GateDecision::Deny { .. }),
        "export PATH=<untrusted>/bin; exactory-math must be DENIED: {fake_export_dec:?}"
    );

    // (c) Verified <trusted_plugin_root>/bin/exactory-math ALLOWED!
    let trusted_dec = evaluate_attack_files_gate_with_plugin_root(
        ws.path(),
        &ToolAction::RunCommand {
            command: format!(
                "{} search --attack-root attack status",
                trusted_math.display()
            ),
        },
        Some(plugin_root.path()),
    );
    assert!(
        matches!(trusted_dec, GateDecision::Allow),
        "verified trusted_plugin_root/bin/exactory-math must be ALLOWED: {trusted_dec:?}"
    );

    // (d) Symlink inside trusted_plugin_root/bin pointing to untrusted binary DENIED!
    #[cfg(unix)]
    {
        let escaped_link = trusted_bin.join("exactory");
        std::os::unix::fs::symlink(&fake_exactory, &escaped_link)?;
        let escape_dec = evaluate_attack_files_gate_with_plugin_root(
            ws.path(),
            &ToolAction::RunCommand {
                command: format!(
                    "{} math search --attack-root attack status",
                    escaped_link.display()
                ),
            },
            Some(plugin_root.path()),
        );
        assert!(
            matches!(escape_dec, GateDecision::Deny { .. }),
            "symlink inside trusted_plugin_root/bin pointing outside must be DENIED: {escape_dec:?}"
        );
    }
    Ok(())
}

// =========================================================================
// 10. P1-J & P1-K: Durable process identity is authoritative (mutable
//     spawn.json cannot inject start_time or spoof v2 status/protocol);
//     symlinked research/runs rejected before launch.
// =========================================================================
#[tokio::test]
async fn round6_p1_j_p1_k_authoritative_durable_identity_and_confined_run_dirs() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "r6-proc", None)?;
    let mut rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    rev = record_cycle(
        ws.path(),
        json!({"id": "c1", "hypothesis": "proc"}),
        rev,
        "cyc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::write(
        ws.path().join("experiment/code/ok.py"),
        b"print('metric: 1.0')\n",
    )?;
    rev = record_execution_admission(
        ws.path(),
        json!({"id": "adm-j", "cycle_id": "c1", "script": "experiment/code/ok.py"}),
        rev,
        "adm-j",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Spawn a real live child process so we have a guaranteed live PID.
    let mut sleeper = Command::new("sleep")
        .arg("20")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let live_pid = sleeper.id();

    let run_dir = ws.path().join("research/runs/run-j1");
    fs::create_dir_all(&run_dir)?;
    let store = ResearchStore::open(ws.path(), false)?;
    rev = store.mutate("test.seed_p1j", json!({}), rev, "seed-j", |tx| {
        // Durable execution_prelaunch has child_pid WITHOUT child_start_time!
        tx.put_record(
            "execution_prelaunch",
            "adm-j",
            json!({
                "admission_id": "adm-j",
                "cycle_id": "c1",
                "run_id": "run-j1",
                "generation_id": "gen-j1",
                "request_id": "req-j1",
                "invocation_digest": "a".repeat(64),
                "binding_digest": "b".repeat(64),
                "config_sha256": "c".repeat(64),
                "program_sha256": "d".repeat(64),
                "backend": "local",
                "status": "claimed",
                "protocol_version": 2,
                "child_pid": live_pid,
                "run_dir": "research/runs/run-j1"
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // (a) Mutable spawn.json injecting fabricated start_time rejected with execution_spawn_marker_mismatch!
    fs::write(
        run_dir.join("spawn.json"),
        serde_json::to_vec(&json!({
            "protocol_version": 2,
            "admission_id": "adm-j",
            "run_id": "run-j1",
            "generation_id": "gen-j1",
            "status": "spawned",
            "pid": live_pid,
            "start_time": "Thu Jan  1 00:00:00 1970"
        }))?,
    )?;
    let inject_err = preview_reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-j", "reason": "check"}),
        rev,
        "req-inj",
    );
    assert!(
        inject_err
            .err()
            .is_some_and(|e| e.to_string().contains("execution_spawn_marker_mismatch")),
        "mutable spawn.json injecting start_time absent from durable store must be rejected"
    );

    // (b) v2 spawn.json with status 'spawning' or missing protocol_version rejected!
    fs::write(
        run_dir.join("spawn.json"),
        serde_json::to_vec(&json!({
            "protocol_version": 2,
            "admission_id": "adm-j",
            "run_id": "run-j1",
            "generation_id": "gen-j1",
            "status": "spawning",
            "pid": live_pid
        }))?,
    )?;
    assert!(
        preview_reconcile_experiment_run(
            ws.path(),
            json!({"admission_id": "adm-j", "reason": "check"}),
            rev,
            "req-spawning",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("execution_spawn_marker_mismatch")),
        "v2 spawn.json with status 'spawning' must be rejected"
    );
    fs::write(
        run_dir.join("spawn.json"),
        serde_json::to_vec(&json!({
            "admission_id": "adm-j",
            "run_id": "run-j1",
            "generation_id": "gen-j1",
            "status": "spawned",
            "pid": live_pid
        }))?,
    )?;
    assert!(
        preview_reconcile_experiment_run(
            ws.path(),
            json!({"admission_id": "adm-j", "reason": "check"}),
            rev,
            "req-noproto",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("execution_spawn_marker_mismatch")),
        "v2 spawn.json omitting protocol_version must be rejected"
    );

    // (c) With valid v2 spawn.json (no start_time), live PID conservatively retains ownership even with confirm_terminated!
    fs::write(
        run_dir.join("spawn.json"),
        serde_json::to_vec(&json!({
            "protocol_version": 2,
            "admission_id": "adm-j",
            "run_id": "run-j1",
            "generation_id": "gen-j1",
            "status": "spawned",
            "pid": live_pid
        }))?,
    )?;
    let still_live_err = reconcile_experiment_run(
        ws.path(),
        json!({
            "admission_id": "adm-j",
            "reason": "force",
            "confirm_terminated": true,
            "termination_evidence": "operator claims terminated"
        }),
        rev,
        "rec-live",
    );
    assert!(
        still_live_err
            .err()
            .is_some_and(|e| e.to_string().contains("execution_in_progress")),
        "live PID without durable start_time must retain ownership"
    );
    let _ = sleeper.kill();
    let _ = sleeper.wait();

    // (d) P1-K: Symlinked research/runs directory rejected BEFORE launch!
    #[cfg(unix)]
    {
        let ws_k = tempdir()?;
        let _ = init_study_workspace(ws_k.path(), "r6-k", None)?;
        let mut rev_k = ResearchStore::open(ws_k.path(), false)?
            .load_snapshot()?
            .revision;
        rev_k = record_cycle(
            ws_k.path(),
            json!({"id": "c1", "hypothesis": "k"}),
            rev_k,
            "cyc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        fs::create_dir_all(ws_k.path().join("experiment/code"))?;
        fs::write(
            ws_k.path().join("experiment/code/ok.py"),
            b"import json\nprint(json.dumps({'metric': 1.0}))\n",
        )?;
        rev_k = record_execution_admission(
            ws_k.path(),
            json!({"id": "adm-k", "cycle_id": "c1", "script": "experiment/code/ok.py"}),
            rev_k,
            "adm-k",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev_k = bind_experiment_run_request(
            ws_k.path(),
            &RunBindingRequest {
                admission_id: "adm-k".into(),
                cycle_id: Some("c1".into()),
                script: "experiment/code/ok.py".into(),
                backend: "local".into(),
                timeout_seconds: 10.0,
                seed: None,
                inputs: Vec::new(),
                declared_outputs: None,
                outputs: None,
                metric_output: None,
                interpreter: None,
                args: None,
                usage_unit: None,
            },
            rev_k,
            "bind-k",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ext_runs = tempdir()?;
        fs::create_dir_all(ws_k.path().join("research"))?;
        let runs_link = ws_k.path().join("research/runs");
        if runs_link.exists() {
            fs::remove_dir_all(&runs_link)?;
        }
        std::os::unix::fs::symlink(ext_runs.path(), &runs_link)?;
        let launch_err = run_admitted_experiment(
            ws_k.path(),
            &RunExperimentOptions {
                admission_id: "adm-k".into(),
                script: "experiment/code/ok.py".into(),
                backend: "local".into(),
                timeout_seconds: 10.0,
                seed: None,
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                expected_revision: Some(rev_k),
                request_id: "run-k-sym".into(),
            },
        )
        .await;
        assert!(
            launch_err
                .err()
                .is_some_and(|e| e.to_string().contains("unsafe_run_directory")),
            "symlinked research/runs must be rejected before launch with unsafe_run_directory"
        );
    }
    Ok(())
}

// =========================================================================
// 11. P1-L: Attempt-wide delivery (deliver-attempt) enforces the exact same
//     inherited proof policies from the active closure as complete,
//     deliver-closure, and audit.
// =========================================================================
#[test]
fn round6_p1_l_attempt_wide_delivery_enforces_active_closure_inherited_policies() -> TestResult {
    let ws = tempdir()?;
    let mut prob_rev = init_problem_with_openai_route(ws.path())?;
    let att = ws.path().join("attack");
    // Root requires lean-kernel; premise obligation locally has weaker 'reviewed' policy.
    let contract = build_contract("n-root", "lean-kernel");
    let root_claim = contract["original_claim"].clone();
    let prem_claim = build_claim("Premise Q(n) holds.", "prem_q", "reviewed");

    let store = ResearchStore::open(ws.path(), false)?;
    let resolver = WorkspaceAttestationResolver::new(&store);
    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_with_resolver(
            &att,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&resolver),
        )
    };

    let mut rev = run("init", None, contract, 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "focus",
        None,
        json!({"session_id": "codex:p1l", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let pp_prem = run(
        "propose",
        None,
        build_proposal("direct", "n-prem", prem_claim.clone(), None, None, None),
        rev,
        "pp-prem",
    )?;
    rev = pp_prem["revision"].as_u64().ok_or("rev")?;
    let pid_prem = pp_prem["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prem_ob_id = pp_prem["result"]["obligation_id"]
        .as_str()
        .ok_or("prem ob")?
        .to_string();

    let pp = run(
        "propose",
        None,
        build_proposal(
            "reduction",
            "n-root",
            root_claim.clone(),
            None,
            Some(json!({
                "conclusion": "obligation-000001",
                "premises": [prem_ob_id]
            })),
            Some("analytical"),
        ),
        rev,
        "pp-root",
    )?;
    rev = pp["revision"].as_u64().ok_or("rev")?;
    let pid_root = pp["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let route_id = pp["result"]["route_id"].as_str().ok_or("rid")?.to_string();

    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &pid_root,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "s1",
            art_name: "p-root",
            openness: None,
            classification: None,
            req_id: "rv-p-root",
        },
        rev,
    )?;
    let adm_root = run("admit", Some(&pid_root), json!({}), rev, "adm-root")?;
    rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let n_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&n_root),
        json!({"move": 1, "author_id": "author-1", "runs_used": 1}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ev_red = write_step_evidence(
        &att,
        "n-root",
        "step-1",
        "lean",
        "pass",
        Some(json!({"axioms": ["propext"]})),
    )?;
    let ck_red = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "route_id": route_id,
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [ev_red],
            "standard": "lean-kernel"
        }),
        rev,
        "ck-red",
    )?;
    rev = ck_red["revision"].as_u64().ok_or("rev")?;
    let ck_red_id = ck_red["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &ck_red_id,
            kind: "result",
            reviewer_id: "rev-red",
            subagent_id: "s-red",
            art_name: "red-1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-red",
        },
        rev,
    )?;
    let acc_red = run(
        "accept",
        Some(&ck_red_id),
        json!({
            "outcome": "reduction",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        rev,
        "acc-red",
    )?;
    rev = acc_red["revision"].as_u64().ok_or("rev")?;
    let acc_red_id = acc_red["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&n_root),
        json!({"reason": "next"}),
        rev,
        "ret-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Prove premise obligation with Lean evidence (satisfies inherited lean-kernel policy).
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &pid_prem,
            kind: "proposal",
            reviewer_id: "rev-p2",
            subagent_id: "s2",
            art_name: "p-prem",
            openness: None,
            classification: None,
            req_id: "rv-p-prem",
        },
        rev,
    )?;
    let adm_prem = run("admit", Some(&pid_prem), json!({}), rev, "adm-prem")?;
    rev = adm_prem["revision"].as_u64().ok_or("rev")?;
    let n_prem = adm_prem["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&n_prem),
        json!({"move": 1, "author_id": "author-1", "runs_used": 1}),
        rev,
        "beg-prem",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ev_prem = write_step_evidence(
        &att,
        "n-prem",
        "step-1",
        "lean",
        "pass",
        Some(json!({"axioms": ["propext"]})),
    )?;
    let ck_prem = run(
        "checkpoint",
        Some(&n_prem),
        json!({
            "kind": "proof",
            "obligation_id": prem_ob_id,
            "claim": prem_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [ev_prem],
            "standard": "lean-kernel"
        }),
        rev,
        "ck-prem",
    )?;
    rev = ck_prem["revision"].as_u64().ok_or("rev")?;
    let ck_prem_id = ck_prem["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &ck_prem_id,
            kind: "result",
            reviewer_id: "rev-prem",
            subagent_id: "s-prem",
            art_name: "prem-1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-prem",
        },
        rev,
    )?;
    let acc_prem = run(
        "accept",
        Some(&ck_prem_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        rev,
        "acc-prem",
    )?;
    rev = acc_prem["revision"].as_u64().ok_or("rev")?;
    let acc_prem_id = acc_prem["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-obj",
            subagent_id: "s-obj",
            art_name: "obj-1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-obj",
        },
        rev,
    )?;
    rev = run(
        "complete",
        None,
        json!({
            "deliverables": ["proof.tex"],
            "acceptance_ids": [acc_red_id, acc_prem_id]
        }),
        rev,
        "comp-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Now downgrade the premise's live step result.json on disk from lean to certificate (still
    // matches ev_prem sha256 AND would pass premise's local 'reviewed' policy, but VIOLATES the
    // active closure's inherited 'lean-kernel' policy!).
    fs::write(
        att.join("n-prem/deterministic/step-1/result.json"),
        serde_json::to_vec(&json!({
            "step": "step-1",
            "kind": "certificate",
            "status": "pass",
            "files": [{"path": "proof.log", "sha256": ev_prem}]
        }))?,
    )?;

    // ALL THREE post-closure operations (audit, deliver-closure, AND deliver-attempt) MUST fail!
    let aud = execute_search_command_with_resolver(
        &att,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&resolver),
    )?;
    assert_eq!(
        aud["ok"],
        json!(false),
        "audit must flag inherited lean-kernel violation"
    );

    let del_cls = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev,
        "del-cls-fail",
    );
    assert!(
        del_cls.is_err(),
        "deliver-closure must fail under inherited lean-kernel policy"
    );

    let del_att = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev,
        "del-att-fail",
    );
    assert!(
        del_att.is_err(),
        "deliver-attempt must enforce identical inherited lean-kernel policy as deliver-closure and audit"
    );
    Ok(())
}
