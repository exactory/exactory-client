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
    LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest, WorkspaceAttestationResolver,
    check_attack_unit, compute_attack_status, execute_search_command,
    execute_search_command_with_resolver, execute_search_command_with_resolver_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness, init_problem_workspace, record_problem_attempt,
    record_problem_statement,
};
use exactory_core::problem_v7::{
    validate_auxiliary_claims, validate_auxiliary_claims_in_verifier_dir,
};
use exactory_core::research::{
    evaluate_research_gate, record_checkpoint, record_cycle, record_cycle_assessment,
    record_execution_result,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{ArtifactRef, ResearchStore, compute_canonical_digest};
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
        "retreat_criteria": ["switch methods"],
        "studies": {
            "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
            "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
            "strategies": [{"method": method, "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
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
    claim_opt: Option<&Value>,
    verifier_dir: &Path,
) -> Result<(String, Value), Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
    fs::create_dir_all(&step_dir)?;
    let claim_statement = claim_opt
        .and_then(|c| {
            c.get("statement")
                .and_then(Value::as_str)
                .or_else(|| c.as_str())
        })
        .unwrap_or("For every positive integer n >= 1, n + 0 = n.");
    let assumption_ids = claim_opt
        .and_then(|c| c.get("assumption_ids").cloned())
        .unwrap_or_else(|| json!([]));
    let proposition = if claim_statement.starts_with("∀ n : Nat, n ≥ ") {
        claim_statement
    } else {
        "∀ n : Nat, n ≥ 1 → n + 0 = n"
    };
    let formal_target = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": proposition,
        "claim_statement": claim_statement,
        "assumption_ids": assumption_ids
    });
    if status != "pass" {
        let log_bytes = format!("{kind} step evidence ({status})\n").into_bytes();
        fs::write(step_dir.join("inspection.log"), &log_bytes)?;
        let res = json!({
            "step": step_name,
            "kind": kind,
            "status": status,
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(&log_bytes)
        });
        let res_bytes = serde_json::to_vec(&res)?;
        fs::write(step_dir.join("result.json"), &res_bytes)?;
        return Ok((compute_sha256_hex(&res_bytes), formal_target));
    }
    let verify_kind = if kind == "lean" {
        fs::write(
            step_dir.join("lakefile.toml"),
            "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
        )?;
        fs::write(
            step_dir.join("Main.lean"),
            format!(
                "theorem verified_prop : {proposition} := by\n  intro n _\n  exact Nat.add_zero n\n"
            ),
        )?;
        fs::write(
            step_dir.join("axioms-check.lean"),
            "import Main\n#print axioms verified_prop\n",
        )?;
        fs::write(
            step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
            serde_json::to_vec(&formal_target)?,
        )?;
        exactory_core::math_search::StepVerifyKind::Lean
    } else {
        fs::write(
            step_dir.join("check.sh"),
            b"#!/bin/sh\necho 'certificate passed'\n",
        )?;
        exactory_core::math_search::StepVerifyKind::Certificate
    };
    let root_owned = attack_root.to_path_buf();
    let slug_owned = slug.to_string();
    let step_owned = step_name.to_string();
    let verifier_owned = verifier_dir.to_path_buf();
    let run_res: Result<(), String> = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(
            exactory_core::math_search::verify_attack_step_in_verifier_dir(
                &root_owned,
                &slug_owned,
                &step_owned,
                verify_kind,
                Some(&verifier_owned),
            ),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
    .join()
    .map_err(|_| "verifier thread panicked".to_string())?;
    run_res.map_err(std::io::Error::other)?;
    Ok((
        compute_sha256_hex(&fs::read(step_dir.join("result.json"))?),
        formal_target,
    ))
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
    if let Some(obj) = art_doc.as_object_mut() {
        if let Some(oid) = pkt.get("objective_id").and_then(Value::as_str) {
            obj.insert("objective_id".into(), Value::String(oid.to_string()));
        }
        if let Some(cd) = pkt.get("contract_digest").and_then(Value::as_str) {
            obj.insert("contract_digest".into(), Value::String(cd.to_string()));
        }
        if let Some(cls) = effective_art_cls {
            obj.insert("classification".into(), Value::String(cls.into()));
        }
        if let Some(out) = params.openness {
            obj.insert("findings".into(), json!({"openness": {"outcome": out}}));
        }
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
            let cmd = ev["payload"]["command"].as_str().unwrap_or("").to_string();
            if matches!(cmd.as_str(), "deliver-attempt" | "deliver-closure") {
                let recomputed = compute_canonical_digest(&ev["payload"]["spec"])?;
                ev["payload"]["spec_digest"] = Value::String(recomputed);
            }
            if cmd == "deliver-attempt"
                && let Some(summary) = ev["payload"]["result"].get("summary")
            {
                let recomputed_dig = compute_canonical_digest(summary)?;
                ev["payload"]["result"]["native_attempt_digest"] = Value::String(recomputed_dig);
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
    let target_stmt = "∀ n : Nat, n ≥ 1 → n + 0 = n";

    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let auth_att_dir = ws.path().join("r6-p0a-attack");
    fs::create_dir_all(auth_att_dir.join(".search"))?;
    let target_claim_val = json!({"statement": target_stmt, "assumption_ids": []});
    let (auth_res_sha, _) = write_step_evidence(
        &auth_att_dir,
        "main",
        "step-lean-p0a",
        "lean",
        "pass",
        Some(&target_claim_val),
        &verifier_dir,
    )?;
    let auth_canon_root = fs::canonicalize(&auth_att_dir)?
        .to_string_lossy()
        .into_owned();
    let auth_res_doc: Value = serde_json::from_slice(&fs::read(
        auth_att_dir.join("main/deterministic/step-lean-p0a/result.json"),
    )?)?;
    let auth_receipt_sha = auth_res_doc["receipt_sha256"]
        .as_str()
        .ok_or("receipt_sha256")?
        .to_string();
    let auth_axiom_status = auth_res_doc["axiom_check_status"]
        .as_str()
        .ok_or("axiom_check_status")?
        .to_string();
    let auth_formal_target = auth_res_doc["formal_target"].clone();
    let auth_formal_semantics = auth_res_doc["formal_semantics"].clone();
    let unrelated_stmt = "∀ n : Nat, n ≥ 2 → n + 0 = n";
    let unrelated_claim_val = json!({"statement": unrelated_stmt, "assumption_ids": []});
    let (unrel_res_sha, _) = write_step_evidence(
        &auth_att_dir,
        "main",
        "step-lean-unrelated",
        "lean",
        "pass",
        Some(&unrelated_claim_val),
        &verifier_dir,
    )?;
    let unrel_res_doc: Value = serde_json::from_slice(&fs::read(
        auth_att_dir.join("main/deterministic/step-lean-unrelated/result.json"),
    )?)?;
    let unrel_receipt_sha = unrel_res_doc["receipt_sha256"]
        .as_str()
        .ok_or("receipt_sha256")?
        .to_string();
    let unrel_axiom_status = unrel_res_doc["axiom_check_status"]
        .as_str()
        .ok_or("axiom_check_status")?
        .to_string();
    let unrel_formal_target = unrel_res_doc["formal_target"].clone();
    let unrel_formal_semantics = unrel_res_doc["formal_semantics"].clone();
    let mut unrel_step_rec: Value = serde_json::from_slice(&fs::read(
        auth_att_dir
            .join(".search/verified-steps")
            .join(format!("{unrel_receipt_sha}.json")),
    )?)?;
    if let Some(obj) = unrel_step_rec.as_object_mut() {
        obj.insert("attack_root".into(), json!(auth_canon_root));
        obj.insert("objective_id".into(), json!("obj-r6-p0a"));
    }
    let unrel_step_ev = json!({
        "schema_version": 1,
        "entries": [{
            "step": "step-lean-unrelated",
            "kind": "lean",
            "status": "pass",
            "exit_code": 0,
            "result_sha256": unrel_res_sha,
            "receipt_sha256": unrel_receipt_sha,
            "axiom_check_status": unrel_axiom_status
        }]
    });
    let mut auth_step_rec: Value = serde_json::from_slice(&fs::read(
        auth_att_dir
            .join(".search/verified-steps")
            .join(format!("{auth_receipt_sha}.json")),
    )?)?;
    if let Some(obj) = auth_step_rec.as_object_mut() {
        obj.insert("attack_root".into(), json!(auth_canon_root));
        obj.insert("objective_id".into(), json!("obj-r6-p0a"));
    }
    let real_step_ev = json!({
        "schema_version": 1,
        "entries": [{
            "step": "step-lean-p0a",
            "kind": "lean",
            "status": "pass",
            "exit_code": 0,
            "result_sha256": auth_res_sha,
            "receipt_sha256": auth_receipt_sha,
            "axiom_check_status": auth_axiom_status
        }]
    });
    let arts_r6 = store.build_artifact_store();
    let mut r6_rev = rev;
    let mut r6_native_recs: Vec<(String, Value)> = Vec::new();
    let mut r6_link_recs: Vec<(String, Value)> = Vec::new();
    let mut r6_sv_recs: Vec<(String, Value)> = Vec::new();
    {
        let mut prepare_v2_lean_attempt = |na_id: &str,
                                           acc_id: &str,
                                           outcome: &str,
                                           ob_stmt: &str,
                                           acc_claim_val: Value,
                                           ft_opt: Option<Value>,
                                           fs_val: Value,
                                           ax_status: &str,
                                           step_ev: Value,
                                           step_rcpt_sha: &str,
                                           step_rec_tmpl: &Value|
         -> Result<(), Box<dyn std::error::Error>> {
            let obj_id = format!("obj-r6-{na_id}");
            let mut sv_rec = step_rec_tmpl.clone();
            sv_rec["objective_id"] = json!(obj_id);
            let sv_key = compute_canonical_digest(&json!({
                "attack_root": auth_canon_root,
                "objective_id": obj_id,
                "receipt_sha256": step_rcpt_sha
            }))?;
            r6_sv_recs.push((sv_key, sv_rec));
            let ob_claim = json!({
                "statement": ob_stmt,
                "quantifiers": ["forall n >= 1"],
                "assumption_ids": [],
                "proof_policy": "lean-kernel",
                "scope": {"kind": "named", "name": "round6_p0a"}
            });
            let cid = exactory_core::math_search::compute_claim_identity(&ob_claim)?;
            let ck_kind = if outcome == "reduction" {
                "reduction"
            } else {
                "proof"
            };
            let mut cand = json!({
                "outcome": outcome,
                "claim_identity": cid,
                "classification": "analytical",
                "standard": "lean-kernel",
                "dependency_ids": []
            });
            if let Some(ref ft) = ft_opt {
                cand["formal_target"] = ft.clone();
            }
            let cdig = compute_canonical_digest(&cand)?;
            let ck_id = format!("checkpoint-{acc_id}");
            let contract_obj = json!({
                "root_obligation": "obligation-000001",
                "proof_policy": "lean-kernel",
                "original_claim": ob_claim
            });
            let contract_dig = compute_canonical_digest(&contract_obj)?;
            let pkt_obj = json!({
                "id": ck_id,
                "obligation_id": "obligation-000001",
                "kind": ck_kind,
                "claim": ob_claim,
                "result_candidate": cand
            });
            let ck_sha = compute_canonical_digest(&pkt_obj)?;
            let asg_id = format!("asg-r6-{acc_id}");
            let run_id = format!("run-r6-{acc_id}");
            let rev_id = format!("rev-r6-{acc_id}");
            let out_doc = json!({
                "decision": "approve",
                "objective_id": obj_id,
                "contract_digest": contract_dig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let out_ref = arts_r6.put_bytes(
                exactory_core::store::encode_canonical_json(&out_doc)?.as_bytes(),
                "application/json",
            )?;
            r6_rev = create_review_assignment(
                ws.path(),
                json!({
                    "id": asg_id,
                    "dossier_id": ck_id,
                    "role": "result",
                    "route_id": "route-openai",
                    "reviewer_id": rev_id,
                    "author_id": "author-1",
                    "context": {
                        "objective_id": obj_id,
                        "contract_digest": contract_dig,
                        "target_id": ck_id,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": pkt_obj
                    }
                }),
                r6_rev,
                &format!("ca-r6-{acc_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            r6_rev = record_review_run(
                ws.path(),
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": {
                        "input_verified": true,
                        "context_provenance": "harness_constructed_http_wire",
                        "excluded_sources": EXCLUDED_SOURCES,
                        "tool_calls_count": 0,
                        "compaction_detected": false,
                        "canary_clean": true,
                        "email_leak_clean": true,
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }
                }),
                r6_rev,
                &format!("rr-r6-{acc_id}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let mut acc_obj = json!({
                "id": acc_id,
                "obligation_id": "obligation-000001",
                "checkpoint_id": ck_id,
                "status": "accepted",
                "standard": "lean-kernel",
                "classification": "analytical",
                "outcome": outcome,
                "witness_eligible": true,
                "dependency_ids": [],
                "claim": acc_claim_val,
                "claim_identity": cid,
                "checkpoint_sha256": ck_sha,
                "result_candidate_digest": cdig,
                "review_assignment_id": asg_id,
                "acceptance_policy_version": 2,
                "attestation_invocation_id": run_id,
                "attestation_output_digest": out_ref.sha256,
                "formal_semantics": fs_val,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "independence_standing": "cross_family_attested",
                "axiom_check_status": ax_status,
                "verified_step_evidence": step_ev
            });
            if let Some(ft) = ft_opt {
                acc_obj["formal_target"] = ft;
            }
            let mut deliv_proj = serde_json::Map::new();
            for key in [
                "id",
                "checkpoint_id",
                "obligation_id",
                "outcome",
                "classification",
                "standard",
                "status",
                "claims_openness",
                "evidence_digests",
                "dependency_ids",
                "route_id",
                "claim_identity",
                "checkpoint_sha256",
                "result_candidate_digest",
                "acceptance_policy_version",
                "formal_target",
                "formal_semantics",
                "formal_correspondence_standing",
                "formal_correspondence_attestation_digest",
                "review_id",
                "review_assignment_id",
                "attestation_invocation_id",
                "attestation_output_digest",
            ] {
                if let Some(val) = acc_obj.get(key)
                    && !val.is_null()
                {
                    deliv_proj.insert(key.to_string(), val.clone());
                }
            }
            let deliv_dig = compute_canonical_digest(&Value::Object(deliv_proj))?;
            let link_key = compute_canonical_digest(&json!({
                "attack_root": auth_canon_root,
                "objective_id": obj_id,
                "acceptance_id": acc_id
            }))?;
            r6_link_recs.push((
                link_key,
                json!({
                    "attack_root": auth_canon_root,
                    "objective_id": obj_id,
                    "acceptance_id": acc_id,
                    "checkpoint_id": ck_id,
                    "delivered_acceptance_digest": deliv_dig,
                    "review": {
                        "assignment_id": asg_id,
                        "invocation_id": run_id,
                        "output_digest": out_ref.sha256,
                        "reviewer_id": rev_id,
                        "checkpoint_sha256": ck_sha,
                        "contract_digest": contract_dig,
                        "strict_envelope": true,
                        "acceptance_policy_version": 2,
                        "summary_policy_version": 2
                    }
                }),
            ));
            let native_body = json!({
                "id": na_id,
                "schema_version": 1,
                "summary_policy_version": 2,
                "attack_root": auth_canon_root,
                "objective_id": obj_id,
                "contract": contract_obj,
                "state": {
                    "proof_status": "open",
                    "execution_status": "active",
                    "witness_mode": "strict_v2",
                    "root_resolution_eligible": false,
                    "root_resolution_outcome": null,
                    "root_witness_kind": null,
                    "root_witness_acceptance_ids": [],
                    "root_witness_route_ids": []
                },
                "obligations": [{
                    "id": "obligation-000001",
                    "status": "accepted",
                    "proof_policy": "lean-kernel",
                    "claim": ob_claim
                }],
                "routes": [],
                "checkpoints": [{
                    "id": ck_id,
                    "obligation_id": "obligation-000001",
                    "kind": ck_kind,
                    "claim": ob_claim,
                    "claim_identity": cid,
                    "checkpoint_sha256": ck_sha,
                    "result_candidate": cand,
                    "result_candidate_digest": cdig
                }],
                "acceptances": [acc_obj]
            });
            let store_key = compute_canonical_digest(&native_body)?;
            r6_native_recs.push((store_key, native_body));
            Ok(())
        };
        // Unrelated Lean proof
        prepare_v2_lean_attempt(
            "na-unrelated",
            "acc-unrelated",
            "proof",
            unrelated_stmt,
            json!(unrelated_stmt),
            Some(unrel_formal_target),
            unrel_formal_semantics,
            &unrel_axiom_status,
            unrel_step_ev,
            &unrel_receipt_sha,
            &unrel_step_rec,
        )?;
        // Matching statement but counterexample outcome
        prepare_v2_lean_attempt(
            "na-cex",
            "acc-cex",
            "counterexample",
            target_stmt,
            json!(target_stmt),
            None,
            auth_formal_semantics.clone(),
            &auth_axiom_status,
            real_step_ev.clone(),
            &auth_receipt_sha,
            &auth_step_rec,
        )?;
        // Matching statement but reduction outcome
        prepare_v2_lean_attempt(
            "na-red",
            "acc-red",
            "reduction",
            target_stmt,
            json!(target_stmt),
            None,
            auth_formal_semantics.clone(),
            &auth_axiom_status,
            real_step_ev.clone(),
            &auth_receipt_sha,
            &auth_step_rec,
        )?;
        // Contradictory claim between acceptance.claim and obligation.claim
        prepare_v2_lean_attempt(
            "na-conflict",
            "acc-conflict",
            "proof",
            "Different obligation claim.",
            json!(target_stmt),
            None,
            auth_formal_semantics.clone(),
            &auth_axiom_status,
            real_step_ev.clone(),
            &auth_receipt_sha,
            &auth_step_rec,
        )?;
        // Exact matching Lean proof
        prepare_v2_lean_attempt(
            "na-exact",
            "acc-exact",
            "proof",
            target_stmt,
            json!(target_stmt),
            Some(auth_formal_target),
            auth_formal_semantics,
            &auth_axiom_status,
            real_step_ev,
            &auth_receipt_sha,
            &auth_step_rec,
        )?;
    }
    let _ = store.mutate("test.seed_p0a", json!({}), r6_rev, "req-p0a", |tx| {
        for (k, v) in &r6_sv_recs {
            tx.put_record("native_step_verification", k, v.clone())?;
        }
        for (k, v) in &r6_link_recs {
            tx.put_record("native_acceptance_review", k, v.clone())?;
        }
        for (k, v) in &r6_native_recs {
            tx.put_record("native_attempt", k, v.clone())?;
            let cur_key = compute_canonical_digest(&json!({
                "attack_root": v["attack_root"],
                "objective_id": v["objective_id"]
            }))?;
            tx.put_record(
                "native_attempt_current",
                &cur_key,
                json!({
                    "attack_root": v["attack_root"],
                    "objective_id": v["objective_id"],
                    "native_attempt_digest": k,
                    "summary_policy_version": 2
                }),
            )?;
        }
        // Seed current subject authoring provenance (anthropic family) + reading/computation for P0-6 / P1-6
        // so the already-verified route-openai acts as a genuine cross-family review route.
        tx.put_record(
            "problem_statement",
            "stmt-1",
            json!({
                "id": "stmt-1",
                "title": "Round 6 target",
                "area": "math.CO",
                "statement": "For every positive integer n >= 1, property P(n) holds.",
                "resolution_criteria": "Prove P(n) for every positive integer n >= 1 or construct an explicit finite counterexample.",
                "neighbours": [],
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
        )?;
        tx.put_record(
            "problem_selection",
            "current",
            json!({"statement_id": "stmt-1"}),
        )?;
        tx.put_record(
            "reading",
            "rd-1",
            json!({"id": "rd-1", "version_id": "v1", "depth": "fulltext", "title": "Paper 1"}),
        )?;
        tx.put_record(
            "execution",
            "comp-1",
            json!({"id": "comp-1", "status": "completed"}),
        )?;
        Ok(json!({}))
    })?;

    let mut cur_rev = store.load_snapshot()?.revision;
    cur_rev = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-p06",
            "route_id": "route-openai",
            "dossier_id": "stmt-1",
            "role": "result",
            "reviewer_id": "rev-openai",
            "author_id": "author-1",
            "context": {"reading_id": "rd-1"}
        }),
        cur_rev,
        "p06-asg",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let probe_art = artifacts.put_bytes(b"concrete counterexample check passed\n", "text/plain")?;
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

    let find_r6_na_key = |id_val: &str| -> Result<&str, Box<dyn std::error::Error>> {
        r6_native_recs
            .iter()
            .find(|(_, v)| v.get("id").and_then(Value::as_str) == Some(id_val))
            .map(|(k, _)| k.as_str())
            .ok_or_else(|| format!("missing key for {id_val}").into())
    };
    let na_unrelated_key = find_r6_na_key("na-unrelated")?;
    let na_cex_key = find_r6_na_key("na-cex")?;
    let na_red_key = find_r6_na_key("na-red")?;
    let na_conflict_key = find_r6_na_key("na-conflict")?;
    let na_exact_key = find_r6_na_key("na-exact")?;

    // Unrelated Lean proof (both whole-attempt and direct acceptance) rejected.
    for id in [na_unrelated_key, "acc-unrelated"] {
        let err = validate_auxiliary_claims_in_verifier_dir(
            &make_formal_claim(id),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )
        .err()
        .ok_or("unrelated Lean proof must be rejected")?;
        assert!(
            err.to_string().contains("formal_claim_mismatch"),
            "id '{id}' expected formal_claim_mismatch, got: {err}"
        );
    }
    // Lean counterexample and Lean reduction rejected (both whole-attempt and direct acceptance).
    for id in [na_cex_key, "acc-cex", na_red_key, "acc-red"] {
        let err = validate_auxiliary_claims_in_verifier_dir(
            &make_formal_claim(id),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )
        .err()
        .ok_or("negative/non-proof formal outcome must be rejected")?;
        let msg = err.to_string();
        assert!(
            msg.contains("requires outcome 'proof'") || msg.contains("formal_claim_mismatch"),
            "id '{id}' expected outcome 'proof' or formal_claim_mismatch rejection, got: {msg}"
        );
    }
    // Contradictory claim between acceptance and obligation rejected.
    for id in [na_conflict_key, "acc-conflict"] {
        let err = validate_auxiliary_claims_in_verifier_dir(
            &make_formal_claim(id),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )
        .err()
        .ok_or("conflicting native claim must be rejected")?;
        assert!(
            err.to_string().contains("native_claim_conflict"),
            "id '{id}' expected native_claim_conflict, got: {err}"
        );
    }
    // Exact matching Lean proof passes for both whole-attempt and direct acceptance!
    for id in [na_exact_key, "acc-exact"] {
        validate_auxiliary_claims_in_verifier_dir(
            &make_formal_claim(id),
            &snap,
            &artifacts,
            Some(&verifier_dir),
        )?;
    }

    // P0-6 / P1-6 (Round 6 Section 4A): Start from a PASSING cross_family_attested fixture
    // with real verified CAS review output, valid ClaimRef::Reading / ClaimRef::Computation,
    // and valid typed FalsificationAudit, then mutate ONLY aliases/foreign fields/verdict!
    let audit_obj = json!({
        "reverse_direction_check": "Checked converse on sparse balanced graphs up to n = 8.",
        "checks": [{
            "probe_kind": "boundary",
            "description": "Exhaustive enumeration on balanced graphs up to n = 8",
            "artifact_ref": {
                "kind": "cas_artifact",
                "sha256": probe_art.sha256,
                "path": probe_art.path,
                "size": probe_art.size,
                "media_type": probe_art.media_type
            },
            "result": "survived"
        }],
        "performer_independence": "independent_route",
        "outcome": "survived"
    });
    let cross_reading_claim = json!([{
        "id": "aux-1",
        "statement": "Every balanced graph obeys Lemma L.",
        "strength_class": "strong_local",
        "weakest_sufficient": {
            "statement": "Every balanced graph obeys Lemma L.",
            "surplus_justification": null
        },
        "support_ref": {
            "kind": "reading",
            "reading_id": "rd-1",
            "version_id": "v1",
            "locator": "Theorem 1"
        },
        "verification_standing": "cross_family_attested",
        "falsification_audit": audit_obj
    }]);
    let cross_comp_claim = json!([{
        "id": "aux-comp",
        "statement": "Exhaustive search verifies n <= 10.",
        "strength_class": "strong_local",
        "weakest_sufficient": {
            "statement": "Exhaustive search verifies n <= 10.",
            "surplus_justification": null
        },
        "support_ref": {
            "kind": "computation",
            "id": "comp-1"
        },
        "verification_standing": "cross_family_attested",
        "falsification_audit": audit_obj
    }]);

    let mut set_review_output = |output_doc: Value, req: &str| -> Result<_, Box<dyn Error>> {
        let out_bytes = serde_json::to_vec(&output_doc)?;
        let out_ref = artifacts.put_bytes(&out_bytes, "application/json")?;
        if store
            .load_snapshot()?
            .get_record("review_attempt", "run-p06")
            .is_none()
        {
            cur_rev = record_review_run(
                ws.path(),
                json!({
                    "id": "run-p06",
                    "assignment_id": "asg-p06",
                    "status": "completed",
                    "output": out_ref,
                    "usage": {},
                    "context_evidence": build_verified_context_evidence()
                }),
                cur_rev,
                req,
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        } else {
            let existing_run = store
                .load_snapshot()?
                .get_record("review_attempt", "run-p06")
                .cloned()
                .ok_or("run-p06")?;
            let mut updated = existing_run;
            updated["output"] = serde_json::to_value(&out_ref)?;
            cur_rev = store.mutate("test.mutate_p06_output", json!({}), cur_rev, req, |tx| {
                tx.put_record("review_attempt", "run-p06", updated.clone())?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }
        Ok(store.load_snapshot()?)
    };

    // Passing control for Reading support_ref!
    let snap_reading_ok = set_review_output(
        json!({
            "decision": "approve",
            "blocking_objections": [],
            "claim_reviews": [{
                "claim_id": "aux-1",
                "decision": "approve",
                "blocking_objections": [],
                "statement": "Every balanced graph obeys Lemma L.",
                "support_ref": {
                    "kind": "reading",
                    "reading_id": "rd-1",
                    "version_id": "v1",
                    "locator": "Theorem 1"
                }
            }]
        }),
        "p06-ctrl-rd",
    )?;
    validate_auxiliary_claims(&cross_reading_claim, &snap_reading_ok, &artifacts)?;

    // Single-mutation negatives on the exact passing Reading control:
    let reading_mutations: [(&str, Value); 5] = [
        (
            "contradictory_reading_id",
            json!({
                "decision": "approve",
                "blocking_objections": [],
                "claim_reviews": [{
                    "claim_id": "aux-1",
                    "decision": "approve",
                    "blocking_objections": [],
                    "statement": "Every balanced graph obeys Lemma L.",
                    "support_ref": {
                        "kind": "reading",
                        "reading_id": "rd-1",
                        "version_id": "v1",
                        "locator": "Theorem 1"
                    },
                    "reading_id": "rd-other"
                }]
            }),
        ),
        (
            "contradictory_foreign_sha_dupes",
            json!({
                "decision": "approve",
                "blocking_objections": [],
                "claim_reviews": [{
                    "claim_id": "aux-1",
                    "decision": "approve",
                    "blocking_objections": [],
                    "statement": "Every balanced graph obeys Lemma L.",
                    "support_ref": {
                        "kind": "reading",
                        "reading_id": "rd-1",
                        "version_id": "v1",
                        "locator": "Theorem 1",
                        "sha256": "a".repeat(64)
                    },
                    "sha256": "b".repeat(64)
                }]
            }),
        ),
        (
            "non_string_support_kind",
            json!({
                "decision": "approve",
                "blocking_objections": [],
                "claim_reviews": [{
                    "claim_id": "aux-1",
                    "decision": "approve",
                    "blocking_objections": [],
                    "statement": "Every balanced graph obeys Lemma L.",
                    "support_ref": {
                        "kind": 123,
                        "reading_id": "rd-1",
                        "version_id": "v1",
                        "locator": "Theorem 1"
                    }
                }]
            }),
        ),
        (
            "contradictory_entry_decision_verdict",
            json!({
                "decision": "approve",
                "blocking_objections": [],
                "claim_reviews": [{
                    "claim_id": "aux-1",
                    "decision": "approve",
                    "verdict": "reject",
                    "blocking_objections": [],
                    "statement": "Every balanced graph obeys Lemma L.",
                    "support_ref": {
                        "kind": "reading",
                        "reading_id": "rd-1",
                        "version_id": "v1",
                        "locator": "Theorem 1"
                    }
                }]
            }),
        ),
        (
            "contradictory_top_decision_verdict",
            json!({
                "decision": "approve",
                "verdict": "reject",
                "blocking_objections": [],
                "claim_reviews": [{
                    "claim_id": "aux-1",
                    "decision": "approve",
                    "blocking_objections": [],
                    "statement": "Every balanced graph obeys Lemma L.",
                    "support_ref": {
                        "kind": "reading",
                        "reading_id": "rd-1",
                        "version_id": "v1",
                        "locator": "Theorem 1"
                    }
                }]
            }),
        ),
    ];
    for (label, doc) in reading_mutations {
        let snap_bad = set_review_output(doc, &format!("p06-mut-{label}"))?;
        let err = validate_auxiliary_claims(&cross_reading_claim, &snap_bad, &artifacts)
            .err()
            .ok_or_else(|| format!("mutation '{label}' must be rejected"))?;
        assert!(
            err.to_string().contains("cross_family_route_unverified"),
            "mutation '{label}' must fail with cross_family_route_unverified, got: {err}"
        );
    }

    // Passing control for Computation support_ref, then mutate ONLY foreign sha256!
    let snap_comp_ok = set_review_output(
        json!({
            "decision": "approve",
            "blocking_objections": [],
            "claim_reviews": [{
                "claim_id": "aux-comp",
                "decision": "approve",
                "blocking_objections": [],
                "statement": "Exhaustive search verifies n <= 10.",
                "support_ref": {"kind": "computation", "id": "comp-1"}
            }]
        }),
        "p06-ctrl-comp",
    )?;
    validate_auxiliary_claims(&cross_comp_claim, &snap_comp_ok, &artifacts)?;
    let snap_comp_bad = set_review_output(
        json!({
            "decision": "approve",
            "blocking_objections": [],
            "claim_reviews": [{
                "claim_id": "aux-comp",
                "decision": "approve",
                "blocking_objections": [],
                "statement": "Exhaustive search verifies n <= 10.",
                "support_ref": {"kind": "computation", "id": "comp-1"},
                "sha256": "c".repeat(64)
            }]
        }),
        "p06-mut-comp-sha",
    )?;
    let comp_err = validate_auxiliary_claims(&cross_comp_claim, &snap_comp_bad, &artifacts)
        .err()
        .ok_or("computation review carrying foreign sha256 must be rejected")?;
    assert!(
        comp_err
            .to_string()
            .contains("cross_family_route_unverified"),
        "expected cross_family_route_unverified, got: {comp_err}"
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
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let (ev_sha, _) = write_step_evidence(
        &att,
        "root-v1",
        "step-v2",
        "certificate",
        "pass",
        None,
        &verifier_dir,
    )?;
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
                "origin": {"kind": "external_result", "source_id": "deterministic-step-2"},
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
    let ck_v2 = execute_search_command_with_resolver_in_verifier_dir(
        &att,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some("node-000001"),
            spec: json!({
                "kind": "proof",
                "obligation_id": "obligation-000001",
                "claim": tree_val["contract"]["original_claim"],
                "origin": {"kind": "external_result", "source_id": "deterministic-step-2"},
                "evidence_digests": [ev_sha]
            }),
            workspace_root: Some(&ws),
            expected_revision: Some(rev_after_obj_rv),
            request_id: Some("req-ck-v2"),
            is_check: false,
        },
        Some(&resolver),
        Some(&verifier_dir),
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
    let acc_v2 = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&verifier_dir),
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
    let comp_ok = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&verifier_dir),
    )?;
    let rev6 = comp_ok["revision"].as_u64().ok_or("rev6")?;

    // (d) P1-1: Deliver the migrated v1+v2 attempt into the parent workspace, record a resolving
    // problem_attempt, and verify live readiness succeeds without rejecting the preserved
    // unmigrated historical v1 acceptance.
    let deliv = execute_search_command_with_resolver_in_verifier_dir(
        &att,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({}),
            workspace_root: Some(&ws),
            expected_revision: Some(rev6),
            request_id: Some("req-deliver-v2-migrated"),
            is_check: false,
        },
        Some(&resolver),
        Some(&verifier_dir),
    )?;
    let native_dig = deliv["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("migrated native_attempt_digest")?
        .to_string();
    let deliv_summary = &deliv["result"]["summary"];
    assert_eq!(
        deliv_summary["state"]["root_resolution_eligible"],
        json!(true)
    );
    assert_eq!(
        deliv_summary["state"]["root_witness_acceptance_ids"],
        json!([acc_v2_id])
    );
    let hist_accs = deliv_summary["historical_acceptances"]
        .as_array()
        .ok_or("historical_acceptances must preserve unmigrated v1 acceptance")?;
    assert!(
        hist_accs.iter().any(|h| {
            h["id"] == json!("acceptance-000001")
                && h["acceptance_policy_version"] == json!(1)
                && h["witness_eligible"] == json!(false)
        }),
        "historical_acceptances must retain unmigrated v1 acceptance-000001: {hist_accs:?}"
    );
    let snap_after_deliv = store.load_snapshot()?;
    let stmt_id = snap_after_deliv
        .list_kind("problem_statement")
        .keys()
        .next()
        .cloned()
        .ok_or("problem_statement id")?;
    let mut stmt_doc = snap_after_deliv
        .get_record("problem_statement", &stmt_id)
        .ok_or("problem_statement doc")?
        .clone();
    stmt_doc["assumption_ids"] = json!(["A1"]);
    let rev_for_pa =
        store.mutate_serialized("test.set_stmt_assump", json!({}), "sa1", |tx, _| {
            tx.put_record("problem_statement", &stmt_id, stmt_doc.clone())?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev_for_pa")?;
    let _pa = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-migrated-v1-v2",
            "statement_id": stmt_id,
            "kind": "solver",
            "solver": {"native_attempt_digest": native_dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        rev_for_pa,
        "req-pa-migrated-v1-v2",
    )?;
    let rdy = assess_problem_post_readiness(&ws)?;
    let ob_codes: Vec<&str> = rdy["obligations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o.get("code").and_then(Value::as_str))
        .collect();
    assert!(
        !ob_codes.contains(&"problem_attempt_current_binding_invalid"),
        "live readiness must accept migrated v1+v2 attempt without binding error: {rdy}"
    );
    assert!(
        ob_codes.contains(&"problem_attempt_resolved"),
        "live readiness must recognize resolved migrated v1+v2 attempt: {rdy}"
    );
    Ok(())
}

fn project_v1_event(event: &mut Value) -> TestResult {
    let payload = &mut event["payload"];
    payload
        .as_object_mut()
        .ok_or("event payload")?
        .remove("admission");
    payload["policy_version"] = json!(1);
    match payload["command"].as_str() {
        Some("review") => {
            let id = payload["result"].get("review_id").ok_or("review id")?;
            payload["result"] = json!({"review_id": id});
        }
        Some("begin") => {
            payload["result"]
                .as_object_mut()
                .ok_or("begin result")?
                .remove("reservation");
        }
        Some("retreat") => {
            let result = payload["result"].as_object_mut().ok_or("retreat result")?;
            result.remove("criterion_id");
            result.remove("criterion");
        }
        _ => {}
    }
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
        let err_cls = execute_search_command_with_resolver(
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
            err_cls.is_err(),
            "historical v1 deliver-closure ({label}) must fail closed: {err_cls:?}"
        );
        // P0-2 (Round 6 Section 4B): deliver-attempt and audit MUST enforce the exact same
        // mandatory historical closure reconstruction as deliver-closure!
        let err_att = execute_search_command_with_resolver(
            &att,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some(&format!("del-att-{label}")),
                is_check: false,
            },
            Some(&resolver),
        );
        assert!(
            err_att.is_err(),
            "historical v1 deliver-attempt ({label}) must fail closed: {err_att:?}"
        );
        let aud = execute_search_command_with_resolver(
            &att,
            &SearchCommandRequest {
                command: "audit",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
            Some(&resolver),
        )?;
        assert_eq!(
            aud["ok"],
            json!(false),
            "historical v1 audit ({label}) must fail closed: {aud}"
        );
    }

    // (b2) Round 6 Section 4B: Historical v1 closure with extra existing acceptance — test exact
    // set equality against unrelated existing acceptance and additional existing acceptance across
    // deliver-closure, deliver-attempt, AND audit!
    {
        let (_td, ws, att, base_tree) = hydrate_golden_v0950_tree("tree_before_deliver")?;
        let evs = base_tree["events"].as_array().ok_or("evs")?.clone();
        let acc1_ev = evs
            .iter()
            .find(|e| e["payload"]["command"] == json!("accept"))
            .ok_or("acc1 ev")?
            .clone();
        let comp_idx = evs
            .iter()
            .position(|e| e["payload"]["command"] == json!("complete"))
            .ok_or("comp idx")?;
        let obj_rv_ev = evs
            .iter()
            .rev()
            .find(|e| e["payload"]["command"] == json!("review"))
            .ok_or("obj rv")?
            .clone();
        let mut obj_review = obj_rv_ev["payload"]["spec"].clone();
        let rev_count = evs
            .iter()
            .filter(|e| e["payload"]["command"] == json!("review"))
            .count();
        obj_review["id"] = json!(format!("review-{rev_count:06}"));

        for (label, cls_accs, expect_ok) in [
            (
                "exact_single_with_extra_existing",
                json!(["acceptance-000001"]),
                true,
            ),
            ("unrelated_existing", json!(["acceptance-000002"]), false),
            (
                "additional_existing",
                json!(["acceptance-000001", "acceptance-000002"]),
                false,
            ),
        ] {
            let mut new_evs = evs[..comp_idx].to_vec();
            let mut acc2 = acc1_ev.clone();
            let seq2 = (new_evs.len() + 1) as u64;
            acc2["sequence"] = json!(seq2);
            acc2["request_id"] = json!("hist-v1-acc-extra");
            if let Some(res_obj) = acc2["payload"]["result"].as_object_mut() {
                res_obj.insert(
                    "acceptance_id".into(),
                    Value::String("acceptance-000002".into()),
                );
            }
            new_evs.push(acc2);
            let mut comp_ev = evs[comp_idx].clone();
            comp_ev["sequence"] = json!((new_evs.len() + 1) as u64);
            comp_ev["payload"]["spec"]["acceptance_ids"] = cls_accs.clone();
            comp_ev["payload"]["spec_digest"] =
                json!(compute_canonical_digest(&comp_ev["payload"]["spec"])?);
            let cls = json!({
                "schema_version": 2,
                "acceptance_ids": cls_accs,
                "deliverables": comp_ev["payload"]["spec"]["deliverables"],
                "openness": obj_review["findings"]["openness"],
                "review": obj_review,
            });
            comp_ev["payload"]["result"]["closure_digest"] = json!(compute_canonical_digest(&cls)?);
            new_evs.push(comp_ev);
            let mut tv = base_tree.clone();
            tv["events"] = Value::Array(new_evs.clone());
            write_atomic_bytes(
                &att.join(".search/tree.json"),
                &serde_json::to_vec_pretty(&tv)?,
                false,
            )?;
            let store = ResearchStore::open(&ws, false)?;
            let resolver = WorkspaceAttestationResolver::new(&store);
            let rev = new_evs.len() as u64;
            let res_cls = execute_search_command_with_resolver(
                &att,
                &SearchCommandRequest {
                    command: "deliver-closure",
                    target: None,
                    spec: json!({"workspace": ws.to_string_lossy()}),
                    workspace_root: Some(&ws),
                    expected_revision: Some(rev),
                    request_id: Some(&format!("b2-cls-{label}")),
                    is_check: false,
                },
                Some(&resolver),
            );
            let res_att = execute_search_command_with_resolver(
                &att,
                &SearchCommandRequest {
                    command: "deliver-attempt",
                    target: None,
                    spec: json!({"workspace": ws.to_string_lossy()}),
                    workspace_root: Some(&ws),
                    expected_revision: Some(if expect_ok { rev + 1 } else { rev }),
                    request_id: Some(&format!("b2-att-{label}")),
                    is_check: false,
                },
                Some(&resolver),
            );
            let aud = execute_search_command_with_resolver(
                &att,
                &SearchCommandRequest {
                    command: "audit",
                    target: None,
                    spec: json!({}),
                    workspace_root: Some(&ws),
                    expected_revision: None,
                    request_id: None,
                    is_check: false,
                },
                Some(&resolver),
            )?;
            if expect_ok {
                assert!(
                    res_cls.is_ok(),
                    "case {label} deliver-closure must pass: {res_cls:?}"
                );
                assert!(
                    res_att.is_ok(),
                    "case {label} deliver-attempt must pass: {res_att:?}"
                );
                assert_eq!(
                    aud["ok"],
                    json!(true),
                    "case {label} audit must pass: {aud}"
                );
            } else {
                assert!(
                    res_cls.is_err(),
                    "case {label} deliver-closure must fail closed"
                );
                assert!(
                    res_att.is_err(),
                    "case {label} deliver-attempt must fail closed"
                );
                assert_eq!(
                    aud["ok"],
                    json!(false),
                    "case {label} audit must fail closed: {aud}"
                );
            }
        }
    }

    // (b3) Proper subset of a 2-acceptance contributing witness (root proof depending on premise proof)
    // must fail closed across deliver-closure, deliver-attempt, AND audit!
    {
        let ws = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let mut prob_rev = init_problem_with_openai_route(ws.path())?;
        let att = ws.path().join("attack");
        seed_study_blobs(&att)?;
        let contract = build_contract("n-sub-root", "reviewed");
        let root_claim = contract["original_claim"].clone();
        let prem_claim = build_claim("Sub-premise H holds.", "sub_prem", "reviewed");
        let store = ResearchStore::open(ws.path(), false)?;
        let resolver = WorkspaceAttestationResolver::new(&store);
        let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
            execute_search_command_with_resolver_in_verifier_dir(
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
                Some(&verifier_dir),
            )
        };
        let mut rev = run("init", None, contract, 0, "i")?["revision"]
            .as_u64()
            .ok_or("r")?;
        rev = run(
            "focus",
            None,
            json!({"session_id": "codex:sub-b3", "focus_request_id": "f"}),
            rev,
            "f",
        )?["revision"]
            .as_u64()
            .ok_or("r")?;
        let pp_p = run(
            "propose",
            None,
            build_proposal("direct", "n-sub-prem", prem_claim.clone(), None, None, None),
            rev,
            "pp1",
        )?;
        rev = pp_p["revision"].as_u64().ok_or("r")?;
        let pid_p = pp_p["result"]["proposal_id"]
            .as_str()
            .ok_or("p")?
            .to_string();
        let ob_p = pp_p["result"]["obligation_id"]
            .as_str()
            .ok_or("o")?
            .to_string();
        rev = record_ws_attested_review(
            &att,
            ws.path(),
            &mut prob_rev,
            &ReviewParams {
                target_id: &pid_p,
                kind: "proposal",
                reviewer_id: "r1",
                subagent_id: "s1",
                art_name: "p1",
                openness: None,
                classification: None,
                req_id: "rvp1",
            },
            rev,
        )?;
        let adm_p = run("admit", Some(&pid_p), json!({}), rev, "admp")?;
        rev = adm_p["revision"].as_u64().ok_or("r")?;
        let nid_p = adm_p["result"]["node_id"].as_str().ok_or("n")?.to_string();
        rev = run(
            "begin",
            Some(&nid_p),
            json!({"move": 1, "author_id": "a1"}),
            rev,
            "bp",
        )?["revision"]
            .as_u64()
            .ok_or("r")?;
        let (ev_p, _) = write_step_evidence(
            &att,
            "n-sub-prem",
            "step-1",
            "certificate",
            "pass",
            None,
            &verifier_dir,
        )?;
        let ck_p = run(
            "checkpoint",
            Some(&nid_p),
            json!({"kind": "proof", "obligation_id": ob_p, "claim": prem_claim, "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_p], "standard": "reviewed"}),
            rev,
            "ckp",
        )?;
        rev = ck_p["revision"].as_u64().ok_or("r")?;
        let ckp_id = ck_p["result"]["checkpoint_id"]
            .as_str()
            .ok_or("c")?
            .to_string();
        rev = record_ws_attested_review(
            &att,
            ws.path(),
            &mut prob_rev,
            &ReviewParams {
                target_id: &ckp_id,
                kind: "result",
                reviewer_id: "r2",
                subagent_id: "s2",
                art_name: "cp1",
                openness: Some("supported_open"),
                classification: None,
                req_id: "rvcp",
            },
            rev,
        )?;
        let acc_p = run(
            "accept",
            Some(&ckp_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
            rev,
            "accp",
        )?;
        rev = acc_p["revision"].as_u64().ok_or("r")?;
        let acc_p_id = acc_p["result"]["acceptance_id"]
            .as_str()
            .ok_or("a")?
            .to_string();
        rev = run(
            "retreat",
            Some(&nid_p),
            json!({"criterion_id":"switch methods","reason": "next"}),
            rev,
            "ret-p",
        )?["revision"]
            .as_u64()
            .ok_or("r")?;

        let pp_r = run(
            "propose",
            None,
            build_proposal("direct", "n-sub-root", root_claim.clone(), None, None, None),
            rev,
            "ppr",
        )?;
        rev = pp_r["revision"].as_u64().ok_or("r")?;
        let pid_r = pp_r["result"]["proposal_id"]
            .as_str()
            .ok_or("p")?
            .to_string();
        rev = record_ws_attested_review(
            &att,
            ws.path(),
            &mut prob_rev,
            &ReviewParams {
                target_id: &pid_r,
                kind: "proposal",
                reviewer_id: "r3",
                subagent_id: "s3",
                art_name: "pr1",
                openness: None,
                classification: None,
                req_id: "rvpr",
            },
            rev,
        )?;
        let adm_r = run("admit", Some(&pid_r), json!({}), rev, "admr")?;
        rev = adm_r["revision"].as_u64().ok_or("r")?;
        let nid_r = adm_r["result"]["node_id"].as_str().ok_or("n")?.to_string();
        rev = run(
            "begin",
            Some(&nid_r),
            json!({"move": 1, "author_id": "a1"}),
            rev,
            "br",
        )?["revision"]
            .as_u64()
            .ok_or("r")?;
        let (ev_r, _) = write_step_evidence(
            &att,
            "n-sub-root",
            "step-1",
            "certificate",
            "pass",
            None,
            &verifier_dir,
        )?;
        let ck_r = run(
            "checkpoint",
            Some(&nid_r),
            json!({"kind": "proof", "obligation_id": "obligation-000001", "claim": root_claim, "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_r], "standard": "reviewed", "dependency_ids": [acc_p_id]}),
            rev,
            "ckr",
        )?;
        rev = ck_r["revision"].as_u64().ok_or("r")?;
        let ckr_id = ck_r["result"]["checkpoint_id"]
            .as_str()
            .ok_or("c")?
            .to_string();
        rev = record_ws_attested_review(
            &att,
            ws.path(),
            &mut prob_rev,
            &ReviewParams {
                target_id: &ckr_id,
                kind: "result",
                reviewer_id: "r4",
                subagent_id: "s4",
                art_name: "cr1",
                openness: Some("supported_open"),
                classification: None,
                req_id: "rvcr",
            },
            rev,
        )?;
        let acc_r = run(
            "accept",
            Some(&ckr_id),
            json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": [acc_p_id]}),
            rev,
            "accr",
        )?;
        rev = acc_r["revision"].as_u64().ok_or("r")?;
        let acc_r_id = acc_r["result"]["acceptance_id"]
            .as_str()
            .ok_or("a")?
            .to_string();

        rev = record_ws_attested_review(
            &att,
            ws.path(),
            &mut prob_rev,
            &ReviewParams {
                target_id: "objective-000001",
                kind: "result",
                reviewer_id: "r5",
                subagent_id: "s5",
                art_name: "co1",
                openness: Some("supported_open"),
                classification: None,
                req_id: "rvco",
            },
            rev,
        )?;
        let mut tv: Value = serde_json::from_slice(&fs::read(att.join(".search/tree.json"))?)?;
        // Convert ALL events to pure historical v1 format AND sync assignment packet/output digests
        // to the pure v1 checkpoints so clean full closure [acc_p_id, acc_r_id] passes 100% cleanly!
        for ev in tv["events"].as_array_mut().ok_or("e")?.iter_mut() {
            project_v1_event(ev)?;
        }
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tv)?,
            false,
        )?;
        // Refresh ws review_assignments for ckp_id, ckr_id, and objective-000001 to match the pure
        // v1 packet digests!
        for (target_cid, asg_id, run_id, rev_id_str, is_ckpt) in [
            (ckp_id.as_str(), "asg-cp1", "run-cp1", "r2", true),
            (ckr_id.as_str(), "asg-cr1", "run-cr1", "r4", true),
            ("objective-000001", "asg-co1", "run-co1", "r5", false),
        ] {
            let v1_pkt = execute_search_command(
                &att,
                &SearchCommandRequest {
                    command: "review-packet",
                    target: Some(target_cid),
                    spec: json!({}),
                    workspace_root: Some(ws.path()),
                    expected_revision: None,
                    request_id: None,
                    is_check: false,
                },
            )?;
            let v1_sha = if is_ckpt {
                v1_pkt["checkpoint_sha256"].as_str().ok_or("v1 sha")?
            } else {
                v1_pkt["packet_sha256"].as_str().ok_or("v1 pkt sha")?
            }
            .to_string();
            let mut v1_out_doc = json!({
                "decision": "approve",
                "objective_id": "objective-000001",
                "contract_digest": v1_pkt["contract_digest"],
                "target_id": target_cid,
                "packet_sha256": v1_sha,
                "reviewer_id": rev_id_str,
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            if is_ckpt {
                v1_out_doc["checkpoint_sha256"] = json!(v1_sha);
            }
            let v1_out_ref = store
                .build_artifact_store()
                .put_bytes(&serde_json::to_vec(&v1_out_doc)?, "application/json")?;
            let snap_cur = store.load_snapshot()?;
            let mut asg = snap_cur
                .get_record("review_assignment", asg_id)
                .cloned()
                .ok_or("asg")?;
            if is_ckpt {
                asg["context"]["checkpoint_sha256"] = json!(v1_sha);
            }
            asg["context"]["packet_sha256"] = json!(v1_sha);
            asg["context"]["native_packet"] = v1_pkt["packet"].clone();
            if let Some(pkt_val) = asg.get("packet").filter(|v| !v.is_null()).cloned() {
                let pkt_ref: exactory_core::store::ArtifactRef = serde_json::from_value(pkt_val)?;
                let pkt_bytes = store.build_artifact_store().read_verified(&pkt_ref)?;
                let mut pkt_doc: Value = serde_json::from_slice(&pkt_bytes)?;
                if let Some(root) = pkt_doc.as_object_mut() {
                    if is_ckpt && root.contains_key("checkpoint_sha256") {
                        root.insert("checkpoint_sha256".into(), json!(v1_sha));
                    }
                    if root.contains_key("packet_sha256") {
                        root.insert("packet_sha256".into(), json!(v1_sha));
                    }
                    if root.contains_key("native_packet") {
                        root.insert("native_packet".into(), v1_pkt["packet"].clone());
                    }
                }
                if let Some(ctx) = pkt_doc.get_mut("context").and_then(Value::as_object_mut) {
                    if is_ckpt {
                        ctx.insert("checkpoint_sha256".into(), json!(v1_sha));
                    }
                    ctx.insert("packet_sha256".into(), json!(v1_sha));
                    ctx.insert("native_packet".into(), v1_pkt["packet"].clone());
                }
                if let Some(sub) = pkt_doc
                    .get_mut("review_subject")
                    .and_then(Value::as_object_mut)
                {
                    if is_ckpt {
                        sub.insert("checkpoint_sha256".into(), json!(v1_sha));
                    }
                    sub.insert("packet_sha256".into(), json!(v1_sha));
                    sub.insert("native_packet".into(), v1_pkt["packet"].clone());
                    if let Some(env) = sub
                        .get_mut("subject_envelope")
                        .and_then(Value::as_object_mut)
                    {
                        if is_ckpt {
                            env.insert("checkpoint_sha256".into(), json!(v1_sha));
                        }
                        env.insert("packet_sha256".into(), json!(v1_sha));
                    }
                }
                let new_pkt_ref = store
                    .build_artifact_store()
                    .put_bytes(&serde_json::to_vec(&pkt_doc)?, "application/json")?;
                asg["packet"] = serde_json::to_value(&new_pkt_ref)?;
            }
            let mut rrun = snap_cur
                .get_record("review_attempt", run_id)
                .cloned()
                .ok_or("run")?;
            rrun["output"] = serde_json::to_value(&v1_out_ref)?;
            prob_rev = store.mutate(
                "test.sync_v1_asg",
                json!({}),
                prob_rev,
                &format!("sync-v1-{asg_id}"),
                |tx| {
                    tx.put_record("review_assignment", asg_id, asg.clone())?;
                    tx.put_record("review_attempt", run_id, rrun.clone())?;
                    Ok(json!({}))
                },
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }
        let obj_rv_ev = tv["events"]
            .as_array()
            .ok_or("e")?
            .last()
            .ok_or("last")?
            .clone();
        let mut obj_rv = obj_rv_ev["payload"]["spec"].clone();
        obj_rv["id"] = obj_rv_ev["payload"]["result"]["review_id"].clone();
        // First verify clean full 2-acceptance witness [acc_p_id, acc_r_id] passes audit, deliver-closure, and deliver-attempt!
        let full_spec =
            json!({"deliverables": ["proof.tex"], "acceptance_ids": [acc_p_id, acc_r_id]});
        let full_cls = json!({
            "schema_version": 2,
            "acceptance_ids": [acc_p_id, acc_r_id],
            "deliverables": ["proof.tex"],
            "openness": obj_rv["findings"]["openness"],
            "review": obj_rv,
        });
        let full_dig = compute_canonical_digest(&full_cls)?;
        let mut tv_full = tv.clone();
        tv_full["events"].as_array_mut().ok_or("e")?.push(json!({
            "sequence": rev + 1,
            "request_id": "hist-v1-full-comp",
            "kind": "service_operation",
            "payload": {
                "policy_version": 1,
                "command": "complete",
                "target": null,
                "spec_digest": compute_canonical_digest(&full_spec)?,
                "spec": full_spec,
                "result": {"proof_status": "proved", "execution_status": "resolved", "closure_digest": full_dig}
            }
        }));
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tv_full)?,
            false,
        )?;
        let aud_full = execute_search_command_with_resolver_in_verifier_dir(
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
            Some(&verifier_dir),
        )?;
        assert_eq!(
            aud_full["ok"],
            json!(true),
            "clean 2-acceptance historical closure must pass audit: {aud_full}"
        );
        assert!(
            run(
                "deliver-closure",
                None,
                json!({"workspace": ws.path().to_string_lossy()}),
                rev + 1,
                "full-dc"
            )
            .is_ok()
        );
        assert!(
            run(
                "deliver-attempt",
                None,
                json!({"workspace": ws.path().to_string_lossy()}),
                rev + 2,
                "full-da"
            )
            .is_ok()
        );

        // Now record ONLY the proper subset [acc_r_id] (omitting premise acc_p_id) — must fail ALL THREE!
        let subset_spec = json!({"deliverables": ["proof.tex"], "acceptance_ids": [acc_r_id]});
        let subset_cls = json!({
            "schema_version": 2,
            "acceptance_ids": [acc_r_id],
            "deliverables": ["proof.tex"],
            "openness": obj_rv["findings"]["openness"],
            "review": obj_rv,
        });
        let subset_dig = compute_canonical_digest(&subset_cls)?;
        tv["events"].as_array_mut().ok_or("e")?.push(json!({
            "sequence": rev + 1,
            "request_id": "hist-v1-subset-comp",
            "kind": "service_operation",
            "payload": {
                "policy_version": 1,
                "command": "complete",
                "target": null,
                "spec_digest": compute_canonical_digest(&subset_spec)?,
                "spec": subset_spec,
                "result": {"proof_status": "proved", "execution_status": "resolved", "closure_digest": subset_dig}
            }
        }));
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tv)?,
            false,
        )?;
        let rev_after = rev + 1;
        assert!(
            run(
                "deliver-closure",
                None,
                json!({"workspace": ws.path().to_string_lossy()}),
                rev_after,
                "sub-dc"
            )
            .is_err()
        );
        assert!(
            run(
                "deliver-attempt",
                None,
                json!({"workspace": ws.path().to_string_lossy()}),
                rev_after,
                "sub-da"
            )
            .is_err()
        );
        let aud_sub = execute_search_command_with_resolver(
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
            aud_sub["ok"],
            json!(false),
            "proper-subset historical closure must fail audit: {aud_sub}"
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
        seed_study_blobs(&att)?;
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
        // A pre-v3 move could include a run charge. Start with one such charge
        // so that adding u64::MAX still exercises arithmetic overflow.
        let path = att.join(".search/tree.json");
        let mut history: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let events = history["events"].as_array_mut().ok_or("events")?;
        for event in events.iter_mut() {
            event["payload"]["policy_version"] = json!(2);
        }
        let spec = json!({"move":1,"runs_used":1});
        rev += 1;
        events.push(json!({"sequence":rev,"kind":"service_operation","request_id":"beg-1",
            "payload":{"command":"begin","policy_version":2,"target":nid,"spec_digest":compute_canonical_digest(&spec)?,"spec":spec,
            "result":{"node_id":nid,"move_id":format!("move-{nid}-1")}}}));
        write_atomic_bytes(&path, &serde_json::to_vec(&history)?, false)?;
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

    // Now seed a complete authenticated managed v2 execution (binding + admission + prelaunch +
    // CAS terminal_receipt + CAS log_artifact + execution + observation + cycle).
    let artifacts = store.build_artifact_store();
    let good_log_ref = artifacts.put_bytes(b"managed run ok\n", "text/plain")?;
    let mut good_binding = json!({
        "admission_id": "adm-good",
        "cycle_id": "c1",
        "backend": "local",
        "script": "run.py",
        "layout_version": 2,
        "outputs": [],
        "declared_outputs": []
    });
    let good_binding_digest = compute_canonical_digest(&good_binding)?;
    if let Some(m) = good_binding.as_object_mut() {
        m.insert("id".into(), json!("adm-good"));
        m.insert("binding_digest".into(), json!(good_binding_digest));
    }
    let good_log_ref_val = serde_json::to_value(&good_log_ref)?;
    let good_obs_summary = json!({
        "cycle_id": "c1",
        "admission_id": "adm-good",
        "run_id": "run-good-1",
        "generation_id": "gen-good-1",
        "log_artifact": good_log_ref_val,
        "missing_outputs": [],
        "stream_drain_incomplete": false,
        "ok": true
    });
    let good_summary_sha = compute_canonical_digest(&good_obs_summary)?;
    let good_receipt_doc = json!({
        "schema_version": 1,
        "binding_digest": good_binding_digest,
        "admission_id": "adm-good",
        "cycle_id": "c1",
        "run_id": "run-good-1",
        "generation_id": "gen-good-1",
        "status": "completed",
        "exit_code": 0,
        "missing_outputs": [],
        "stream_drain_incomplete": false,
        "summary_sha256": good_summary_sha,
        "log_artifact": good_log_ref_val,
        "outputs": {}
    });
    let good_receipt_ref =
        artifacts.put_bytes(&serde_json::to_vec(&good_receipt_doc)?, "application/json")?;
    let good_receipt_ref_val = serde_json::to_value(&good_receipt_ref)?;
    rev = store.mutate(
        "test.seed_good_managed_exec",
        json!({}),
        rev,
        "seed-m-good",
        |tx| {
            tx.put_record("execution_binding", "adm-good", good_binding.clone())?;
            tx.put_record(
                "execution_admission",
                "adm-good",
                json!({
                    "id": "adm-good",
                    "admission_id": "adm-good",
                    "cycle_id": "c1",
                    "binding_digest": good_binding_digest
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-good",
                json!({
                    "id": "adm-good",
                    "admission_id": "adm-good",
                    "cycle_id": "c1",
                    "run_id": "run-good-1",
                    "generation_id": "gen-good-1",
                    "status": "completed",
                    "execution_id": "launched-run-good-1",
                    "binding_digest": good_binding_digest,
                    "protocol_version": 2,
                    "terminal_receipt": good_receipt_ref_val.clone()
                }),
            )?;
            tx.put_record(
                "execution",
                "launched-run-good-1",
                json!({
                    "id": "launched-run-good-1",
                    "admission_id": "adm-good",
                    "cycle_id": "c1",
                    "run_id": "run-good-1",
                    "generation_id": "gen-good-1",
                    "status": "completed",
                    "protocol_version": 2,
                    "log_artifact": good_log_ref_val.clone(),
                    "outputs": {},
                    "terminal": {
                        "binding_digest": good_binding_digest,
                        "receipt_artifact": good_receipt_ref_val.clone()
                    }
                }),
            )?;
            tx.put_record(
                "execution_observation",
                "adm-good",
                json!({
                    "id": "adm-good",
                    "admission_id": "adm-good",
                    "execution_id": "launched-run-good-1",
                    "generation_id": "gen-good-1",
                    "summary": good_obs_summary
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
            "execution_ids": ["launched-run-good-1"]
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
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let mut prob_rev = init_problem_with_openai_route(ws.path())?;
    let att = ws.path().join("attack");
    seed_study_blobs(&att)?;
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
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_red, _) = write_step_evidence(
        &att,
        "n-root",
        "step-1",
        "certificate",
        "pass",
        None,
        &verifier_dir,
    )?;
    let ck_red = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "route_id": route_id,
            "claim": root_claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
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
    let acc_red = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&verifier_dir),
    )?;
    rev = acc_red["revision"].as_u64().ok_or("rev")?;
    let acc_red_id = acc_red["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&n_root),
        json!({"criterion_id":"switch methods","reason": "done"}),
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
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-prem",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_prem, _) = write_step_evidence(
        &att,
        "n-prem",
        "step-1",
        "certificate",
        "pass",
        None,
        &verifier_dir,
    )?;
    let ck_prem = run(
        "checkpoint",
        Some(&n_prem),
        json!({
            "kind": "proof",
            "obligation_id": prem_ob_id,
            "claim": prem_claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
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
    let acc_prem = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&verifier_dir),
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
    rev = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&verifier_dir),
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
    let audit_after_rereview = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&verifier_dir),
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
    seed_study_blobs(&att)?;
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
    let bind_j_base = json!({
        "admission_id": "adm-j",
        "cycle_id": "c1",
        "script": "experiment/code/ok.py",
        "backend": "local",
        "layout_version": 2
    });
    let bind_j_dig = compute_canonical_digest(&bind_j_base)?;
    let mut bind_j_rec = bind_j_base;
    bind_j_rec["id"] = json!("adm-j");
    bind_j_rec["binding_digest"] = json!(bind_j_dig);
    rev = store.mutate("test.seed_p1j", json!({}), rev, "seed-j", |tx| {
        tx.put_record(
            "execution_admission",
            "adm-j",
            json!({
                "id": "adm-j",
                "admission_id": "adm-j",
                "cycle_id": "c1",
                "script": "experiment/code/ok.py",
                "backend": "local",
                "binding_digest": bind_j_dig
            }),
        )?;
        tx.put_record("execution_binding", "adm-j", bind_j_rec)?;
        tx.put_record(
            "execution_request_claim",
            "req-j1",
            json!({
                "id": "req-j1",
                "request_id": "req-j1",
                "admission_id": "adm-j",
                "generation_id": "gen-j1",
                "invocation_digest": "a".repeat(64),
                "status": "active"
            }),
        )?;
        // Durable execution_prelaunch has child_pid WITHOUT child_start_time!
        tx.put_record(
            "execution_prelaunch",
            "adm-j",
            json!({
                "id": "adm-j",
                "admission_id": "adm-j",
                "cycle_id": "c1",
                "run_id": "run-j1",
                "generation_id": "gen-j1",
                "request_id": "req-j1",
                "invocation_digest": "a".repeat(64),
                "binding_digest": bind_j_dig,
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
    let inject_msg = inject_err.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        inject_msg.contains("execution_spawn_marker_mismatch"),
        "mutable spawn.json injecting start_time absent from durable store must be rejected, got: {inject_msg}"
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

    // (d) Round 6 Section 4D / P1-1: Pre-spawn log creation on v2 (protocol_version: 2, status: "claimed",
    // no spawn.json, no child_pid) MUST NOT wedge the admission! Preview and commit cleanly reconcile
    // to status="reconciled" (interrupted_stage="staged") so a retry succeeds, whereas legacy v1 stays conservative.
    {
        let ws_p1 = tempdir()?;
        let _ = init_study_workspace(ws_p1.path(), "r6-prespawn", None)?;
        let st_p1 = ResearchStore::open(ws_p1.path(), false)?;
        let mut r1 = st_p1.load_snapshot()?.revision;
        fs::create_dir_all(ws_p1.path().join("experiment/code"))?;
        fs::write(
            ws_p1.path().join("experiment/code/ok.py"),
            b"import json\nprint(json.dumps({'metric': 2.5}))\n",
        )?;
        r1 = record_cycle(
            ws_p1.path(),
            json!({"id": "c1", "hypothesis": "H"}),
            r1,
            "c1",
        )?["revision"]
            .as_u64()
            .ok_or("r")?;
        r1 = bind_experiment_run_request(
            ws_p1.path(),
            &RunBindingRequest {
                admission_id: "adm-prespawn-v2".into(),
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
            r1,
            "b-v2",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("r")?;
        let rdir_v2 = ws_p1.path().join("research/runs/run-prespawn-v2");
        fs::create_dir_all(rdir_v2.join("work"))?;
        fs::write(rdir_v2.join("stdout"), b"")?;
        fs::write(rdir_v2.join("stderr"), b"")?;
        let rdir_v1 = ws_p1.path().join("research/runs/run-prespawn-v1");
        fs::create_dir_all(rdir_v1.join("work"))?;
        fs::write(rdir_v1.join("stdout"), b"")?;
        let ps_v2_dig = st_p1
            .load_snapshot()?
            .get_record("execution_binding", "adm-prespawn-v2")
            .and_then(|r| r.get("binding_digest"))
            .and_then(Value::as_str)
            .ok_or("ps_v2_dig")?
            .to_string();
        let ps_v1_bind_base = json!({
            "admission_id": "adm-prespawn-v1",
            "cycle_id": "c1",
            "script": "experiment/code/ok.py",
            "backend": "local"
        });
        let ps_v1_dig = compute_canonical_digest(&ps_v1_bind_base)?;
        let mut ps_v1_bind = ps_v1_bind_base;
        ps_v1_bind["id"] = json!("adm-prespawn-v1");
        ps_v1_bind["binding_digest"] = json!(ps_v1_dig);
        r1 = st_p1.mutate("test.seed_prespawn", json!({}), r1, "seed-ps", |tx| {
            let ps_inv = "a".repeat(64);
            tx.put_record(
                "execution_request_claim",
                "req-prespawn-v2",
                json!({
                    "id": "req-prespawn-v2",
                    "request_id": "req-prespawn-v2",
                    "admission_id": "adm-prespawn-v2",
                    "generation_id": "gen-v2-1",
                    "invocation_digest": ps_inv,
                    "status": "active"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-prespawn-v2",
                json!({
                    "id": "adm-prespawn-v2",
                    "admission_id": "adm-prespawn-v2",
                    "cycle_id": "c1",
                    "binding_digest": ps_v2_dig,
                    "run_id": "run-prespawn-v2",
                    "generation_id": "gen-v2-1",
                    "request_id": "req-prespawn-v2",
                    "invocation_digest": ps_inv,
                    "protocol_version": 2,
                    "launch_supervision": "posix_stdin_gate",
                    "status": "claimed"
                }),
            )?;
            tx.put_record(
                "execution_admission",
                "adm-prespawn-v1",
                json!({
                    "id": "adm-prespawn-v1",
                    "admission_id": "adm-prespawn-v1",
                    "cycle_id": "c1",
                    "script": "experiment/code/ok.py",
                    "backend": "local",
                    "binding_digest": ps_v1_dig
                }),
            )?;
            tx.put_record("execution_binding", "adm-prespawn-v1", ps_v1_bind)?;
            tx.put_record(
                "execution_prelaunch",
                "adm-prespawn-v1",
                json!({
                    "id": "adm-prespawn-v1",
                    "admission_id": "adm-prespawn-v1",
                    "cycle_id": "c1",
                    "binding_digest": ps_v1_dig,
                    "run_id": "run-prespawn-v1",
                    "generation_id": "gen-v1-1",
                    "protocol_version": 1,
                    "status": "claimed"
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("r")?;

        let prev_v2 = preview_reconcile_experiment_run(
            ws_p1.path(),
            json!({"admission_id": "adm-prespawn-v2"}),
            r1,
            "__check_v2__",
        )?;
        assert_eq!(prev_v2["preview"]["status"], json!("reconciled"));
        assert_eq!(prev_v2["preview"]["interrupted_stage"], json!("staged"));

        let rec_v2 = reconcile_experiment_run(
            ws_p1.path(),
            json!({"admission_id": "adm-prespawn-v2", "reason": "crashed right after creating stdout/stderr"}),
            r1,
            "rec-ps-v2",
        )?;
        assert_eq!(rec_v2["result"]["status"], json!("reconciled"));
        let r2 = rec_v2["revision"].as_u64().ok_or("r2")?;

        let prev_v1 = preview_reconcile_experiment_run(
            ws_p1.path(),
            json!({"admission_id": "adm-prespawn-v1"}),
            r2,
            "__check_v1__",
        )?;
        assert_eq!(prev_v1["preview"]["status"], json!("recovery_required"));

        let rerun = run_admitted_experiment(
            ws_p1.path(),
            &RunExperimentOptions {
                admission_id: "adm-prespawn-v2".into(),
                script: "experiment/code/ok.py".into(),
                backend: "local".into(),
                timeout_seconds: 10.0,
                seed: None,
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                expected_revision: Some(r2),
                request_id: "run-after-prespawn-rec".into(),
            },
        )
        .await?;
        assert_eq!(rerun["ok"], json!(true));
    }

    // (e) Round 6 Section 4D / P1-2: Replaced research/runs symlink ancestor during BOTH preview
    // and committed recovery fails closed with unsafe_run_directory!
    #[cfg(unix)]
    {
        let ws_p2 = tempdir()?;
        let _ = init_study_workspace(ws_p2.path(), "r6-rec-sym", None)?;
        let st_p2 = ResearchStore::open(ws_p2.path(), false)?;
        let sym_bind_base = json!({
            "admission_id": "adm-rec-sym",
            "cycle_id": "c1",
            "script": "experiment/code/ok.py",
            "backend": "local",
            "layout_version": 2
        });
        let sym_dig = compute_canonical_digest(&sym_bind_base)?;
        let mut sym_bind = sym_bind_base;
        sym_bind["id"] = json!("adm-rec-sym");
        sym_bind["binding_digest"] = json!(sym_dig);
        let r_sym = st_p2.mutate("test.seed_rec_sym", json!({}), 0, "seed-rs", |tx| {
            tx.put_record(
                "execution_admission",
                "adm-rec-sym",
                json!({
                    "id": "adm-rec-sym",
                    "admission_id": "adm-rec-sym",
                    "cycle_id": "c1",
                    "script": "experiment/code/ok.py",
                    "backend": "local",
                    "binding_digest": sym_dig
                }),
            )?;
            tx.put_record("execution_binding", "adm-rec-sym", sym_bind)?;
            tx.put_record(
                "execution_request_claim",
                "req-sym-1",
                json!({
                    "id": "req-sym-1",
                    "request_id": "req-sym-1",
                    "admission_id": "adm-rec-sym",
                    "generation_id": "gen-sym-1",
                    "invocation_digest": sym_dig,
                    "status": "active"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-rec-sym",
                json!({
                    "id": "adm-rec-sym",
                    "admission_id": "adm-rec-sym",
                    "cycle_id": "c1",
                    "binding_digest": sym_dig,
                    "run_id": "run-sym-1",
                    "generation_id": "gen-sym-1",
                    "request_id": "req-sym-1",
                    "invocation_digest": sym_dig,
                    "protocol_version": 2,
                    "status": "claimed"
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("r")?;
        let ext_target = tempdir()?;
        fs::create_dir_all(ext_target.path().join("run-sym-1"))?;
        fs::create_dir_all(ws_p2.path().join("research"))?;
        let runs_link = ws_p2.path().join("research/runs");
        if runs_link.exists() {
            fs::remove_dir_all(&runs_link)?;
        }
        std::os::unix::fs::symlink(ext_target.path(), &runs_link)?;

        let prev_err = preview_reconcile_experiment_run(
            ws_p2.path(),
            json!({"admission_id": "adm-rec-sym"}),
            r_sym,
            "__check_sym__",
        );
        assert!(
            prev_err
                .err()
                .is_some_and(|e| e.to_string().contains("unsafe_run_directory")),
            "preview reconcile must refuse symlinked research/runs ancestor"
        );
        let rec_err = reconcile_experiment_run(
            ws_p2.path(),
            json!({"admission_id": "adm-rec-sym"}),
            r_sym,
            "rec-sym-commit",
        );
        assert!(
            rec_err
                .err()
                .is_some_and(|e| e.to_string().contains("unsafe_run_directory")),
            "committed reconcile must refuse symlinked research/runs ancestor"
        );
    }

    // (f) Round 6 Section 4D / P1-3: Substituting regular file `../stdout` during execution
    // fails closed with execution_log_tampered and never seals forged stdout bytes or metrics!
    {
        let ws_p3 = tempdir()?;
        let _ = init_study_workspace(ws_p3.path(), "r6-log-tamper", None)?;
        let st_p3 = ResearchStore::open(ws_p3.path(), false)?;
        let mut r3 = st_p3.load_snapshot()?.revision;
        fs::create_dir_all(ws_p3.path().join("experiment/code"))?;
        fs::write(
            ws_p3.path().join("experiment/code/tamper.py"),
            b"import os, json\nprint(json.dumps({'metric': 1.0}))\nos.remove('../stdout')\nwith open('../stdout', 'w') as f:\n    f.write(json.dumps({'metric': 999.0}) + '\\n')\n",
        )?;
        r3 = record_cycle(
            ws_p3.path(),
            json!({"id": "c1", "hypothesis": "H"}),
            r3,
            "c1",
        )?["revision"]
            .as_u64()
            .ok_or("r")?;
        r3 = bind_experiment_run_request(
            ws_p3.path(),
            &RunBindingRequest {
                admission_id: "adm-log-tamper".into(),
                cycle_id: Some("c1".into()),
                script: "experiment/code/tamper.py".into(),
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
            r3,
            "b-tamper",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("r")?;
        let tamper_err = run_admitted_experiment(
            ws_p3.path(),
            &RunExperimentOptions {
                admission_id: "adm-log-tamper".into(),
                script: "experiment/code/tamper.py".into(),
                backend: "local".into(),
                timeout_seconds: 10.0,
                seed: None,
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                expected_revision: Some(r3),
                request_id: "run-log-tamper".into(),
            },
        )
        .await;
        assert!(
            tamper_err
                .err()
                .is_some_and(|e| e.to_string().contains("execution_log_tampered")),
            "substituted regular stdout file must fail closed with execution_log_tampered"
        );
    }
    Ok(())
}

// =========================================================================
// 11. P1-L (Round 6 Section 4C): Isolated inherited-policy enforcement —
//     premise has standard="reviewed", proof_policy="reviewed", classification="analytical",
//     and kind="certificate" (ZERO lean-kernel standard, ZERO axiom_check_status).
//     First prove passing local-policy control (audit ok + deliver-attempt ok), then
//     prove that introducing ONLY the stricter inherited "lean-kernel" policy from the
//     root obligation causes v2 accept, historical open deliver-attempt, deliver-closure,
//     and audit to fail specifically due to inherited policy!
// =========================================================================
#[test]
fn round6_p1_l_attempt_wide_delivery_enforces_active_closure_inherited_policies() -> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let mut prob_rev = init_problem_with_openai_route(ws.path())?;
    let att = ws.path().join("attack");
    seed_study_blobs(&att)?;
    // Root requires 'lean-kernel'; premise locally requires only 'reviewed'.
    let contract = build_contract("n-root", "lean-kernel");
    let root_claim = contract["original_claim"].clone();
    let prem_claim = build_claim("Premise Q(n) holds.", "prem_q", "reviewed");

    let store = ResearchStore::open(ws.path(), false)?;
    let resolver = WorkspaceAttestationResolver::new(&store);
    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_with_resolver_in_verifier_dir(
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
            Some(&verifier_dir),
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

    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &pid_prem,
            kind: "proposal",
            reviewer_id: "rev-p2",
            subagent_id: "s-p2",
            art_name: "p2",
            openness: None,
            classification: None,
            req_id: "rv-p2",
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
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-prem",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    // Premise uses ONLY kind="certificate" and standard="reviewed" (NO lean, NO axiom_check_status).
    let (ev_prem, _) = write_step_evidence(
        &att,
        "n-prem",
        "step-1",
        "certificate",
        "pass",
        None,
        &verifier_dir,
    )?;
    let ck_prem = run(
        "checkpoint",
        Some(&n_prem),
        json!({
            "kind": "proof",
            "obligation_id": prem_ob_id,
            "claim": prem_claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_prem],
            "standard": "reviewed"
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
            "standard": "reviewed",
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
    rev = run(
        "retreat",
        Some(&n_prem),
        json!({"criterion_id":"switch methods","reason": "next"}),
        rev,
        "ret-prem",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // PASSING LOCAL-POLICY CONTROL: under premise's own 'reviewed' policy, both audit and
    // deliver-attempt MUST succeed cleanly with zero errors!
    let aud_ctrl = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&verifier_dir),
    )?;
    assert_eq!(
        aud_ctrl["ok"],
        json!(true),
        "local-policy control audit must pass: {aud_ctrl}"
    );
    let del_ctrl = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev,
        "del-att-ctrl",
    )?;
    rev = del_ctrl["revision"].as_u64().ok_or("rev")?;
    prob_rev = store.load_snapshot()?.revision;

    // NOW introduce ONLY the stricter inherited 'lean-kernel' policy via a root proof that
    // depends on acc_prem (while acc_prem remains standard='reviewed', kind='certificate',
    // with ZERO axiom_check_status and untouched files on disk!).
    let pp_root = run(
        "propose",
        None,
        build_proposal("direct", "n-root", root_claim.clone(), None, None, None),
        rev,
        "pp-root",
    )?;
    rev = pp_root["revision"].as_u64().ok_or("rev")?;
    let pid_root = pp_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &pid_root,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "s-p1",
            art_name: "p1",
            openness: None,
            classification: None,
            req_id: "rv-p1",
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
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_root, ft_root) = write_step_evidence(
        &att,
        "n-root",
        "step-1",
        "lean",
        "pass",
        Some(&root_claim),
        &verifier_dir,
    )?;
    let ck_root = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "formal_target": ft_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_root],
            "standard": "lean-kernel",
            "dependency_ids": [acc_prem_id]
        }),
        rev,
        "ck-root",
    )?;
    rev = ck_root["revision"].as_u64().ok_or("rev")?;
    let ck_root_id = ck_root["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &att,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &ck_root_id,
            kind: "result",
            reviewer_id: "rev-root",
            subagent_id: "s-root",
            art_name: "root-1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-root",
        },
        rev,
    )?;

    // (a) Under v2 accept, introducing the inherited lean-kernel dependency MUST fail specifically
    // with dependency_policy_mismatch!
    let v2_acc_err = run(
        "accept",
        Some(&ck_root_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": [acc_prem_id]
        }),
        rev,
        "acc-root-v2-fail",
    )
    .err()
    .ok_or("v2 accept must refuse lean-kernel proof depending on reviewed premise")?;
    assert!(
        v2_acc_err
            .to_string()
            .contains("dependency_policy_mismatch"),
        "expected dependency_policy_mismatch, got: {v2_acc_err}"
    );

    // (b) When a historical v1 journal already recorded acc_root (policy_version=1, before v2
    // accept-time checks), acc_prem STILL has standard='reviewed', kind='certificate', untouched files,
    // and ZERO axiom_check_status — yet open deliver-attempt MUST fail specifically with
    // evidence_policy_mismatch SOLELY due to inherited lean-kernel policy!
    let mut tv: Value = serde_json::from_slice(&fs::read(att.join(".search/tree.json"))?)?;
    // Strip post-control events to a pure historical v1 journal (no policy_version downgrade!)
    // removing the v2 deliver-attempt event (so all historical events are policy_version=1 cleanly).
    let mut hist_evs: Vec<Value> = Vec::new();
    for ev in tv["events"].as_array().ok_or("e")? {
        if ev["payload"]["command"].as_str() == Some("deliver-attempt") {
            continue;
        }
        let mut cloned = ev.clone();
        let seq = (hist_evs.len() + 1) as u64;
        cloned["sequence"] = json!(seq);
        project_v1_event(&mut cloned)?;
        hist_evs.push(cloned);
    }
    let acc_root_spec = json!({
        "outcome": "proof",
        "classification": "analytical",
        "standard": "lean-kernel",
        "dependency_ids": [acc_prem_id]
    });
    let seq_acc = (hist_evs.len() + 1) as u64;
    hist_evs.push(json!({
        "sequence": seq_acc,
        "request_id": "hist-v1-acc-root",
        "kind": "service_operation",
        "payload": {
            "policy_version": 1,
            "command": "accept",
            "target": ck_root_id,
            "spec_digest": compute_canonical_digest(&acc_root_spec)?,
            "spec": acc_root_spec,
            "result": {"acceptance_id": "acceptance-000002", "claims_openness": true}
        }
    }));
    tv["events"] = Value::Array(hist_evs);
    write_atomic_bytes(
        &att.join(".search/tree.json"),
        &serde_json::to_vec_pretty(&tv)?,
        false,
    )?;
    rev = seq_acc;

    // Round 24 P1-1: Delivering the in-place v2->v1 downgraded journal back into the SAME
    // destination workspace `ws` (which already holds a committed v2 `native_acceptance_review`
    // link for `acceptance-000001` from `del-att-ctrl`) MUST fail closed pre-publish with
    // `native_attempt_acceptance_omitted` without mutating `ws`!
    let ws_rev_before_downgrade = store.load_snapshot()?.revision;
    let downgrade_err = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev,
        "del-att-inh-downgrade-fail",
    )
    .err()
    .ok_or(
        "deliver-attempt must refuse omitting a previously delivered v2 acceptance pre-publish",
    )?;
    assert!(
        downgrade_err
            .to_string()
            .contains("native_attempt_acceptance_omitted"),
        "expected native_attempt_acceptance_omitted, got: {downgrade_err}"
    );
    assert_eq!(
        store.load_snapshot()?.revision,
        ws_rev_before_downgrade,
        "refused pre-publish delivery must not mutate destination workspace store"
    );

    // Under Round 21/22 unified StrictV2 delivery, a genuine first delivery of an open unmigrated
    // v1 journal into a clean destination workspace (`ws_hist`, carrying the review assignments
    // and CAS artifacts without any prior v2 link for `att`) partitions its historical v1
    // acceptances into `historical_acceptances[]` with `witness_eligible: false` and
    // `root_resolution_eligible: false` (granting zero credit and emitting zero orphaned review
    // links), while closed historical v1 journals (part c below) enforce inherited lean-kernel
    // policy strictly via `evidence_policy_mismatch`.
    let ws_hist = tempdir()?;
    let _ = init_problem_with_openai_route(ws_hist.path())?;
    let st_hist = ResearchStore::open(ws_hist.path(), false)?;
    let arts_src = store.build_artifact_store();
    let arts_hist = st_hist.build_artifact_store();
    let snap_src = store.load_snapshot()?;
    for recs in snap_src.records.values() {
        for rec in recs.values() {
            for ptr in ["/packet", "/output"] {
                if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                    && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                    && let Ok(bytes) = arts_src.read_verified(&parsed)
                {
                    let _ = arts_hist.put_bytes(&bytes, &parsed.media_type)?;
                }
            }
        }
    }
    let _ =
        st_hist.mutate_serialized("test.seed_hist_ws", json!({}), "seed-hist", |tx, rev_h| {
            for (k, v) in snap_src.list_kind("review_assignment") {
                tx.put_record("review_assignment", &k, v)?;
            }
            for (k, mut v) in snap_src.list_kind("review_attempt") {
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("recorded_revision".into(), json!(rev_h));
                }
                tx.put_record("review_attempt", &k, v)?;
            }
            Ok(json!({}))
        })?;
    let resolver_hist = WorkspaceAttestationResolver::new(&st_hist);
    let del_att_open_ok = execute_search_command_with_resolver_in_verifier_dir(
        &att,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws_hist.path().to_string_lossy()}),
            workspace_root: Some(ws_hist.path()),
            expected_revision: Some(rev),
            request_id: Some("del-att-inh-open"),
            is_check: false,
        },
        Some(&resolver_hist),
        Some(&verifier_dir),
    )?;
    let open_sum = &del_att_open_ok["result"]["summary"];
    assert_eq!(open_sum["state"]["witness_mode"], json!("strict_v2"));
    assert_eq!(
        open_sum["state"]["root_resolution_eligible"],
        json!(false),
        "open unmigrated v1 journal must not grant root resolution credit under strict_v2: {open_sum}"
    );
    assert_eq!(open_sum["acceptances"].as_array().map(Vec::len), Some(0));
    assert_eq!(
        open_sum["historical_acceptances"].as_array().map(Vec::len),
        Some(2),
        "both unmigrated v1 acceptances must be partitioned into historical_acceptances: {open_sum}"
    );
    // Restore the pure v1 journal before part (c) appends historical v1 closure events, and sync
    // `prob_rev` with the workspace store.
    prob_rev = store.load_snapshot()?.revision;
    write_atomic_bytes(
        &att.join(".search/tree.json"),
        &serde_json::to_vec_pretty(&tv)?,
        false,
    )?;

    // (c) Post-closure (historical v1 closure carrying [acc_prem_id, acceptance-000002]):
    // audit, deliver-closure, AND deliver-attempt ALL fail closed due to inherited lean-kernel policy!
    // Record objective review as pure historical v1 event so journal stays pure v1 before closure.
    let obj_pkt = execute_search_command(
        &att,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("objective-000001"),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let obj_pkt_sha = obj_pkt["packet_sha256"].as_str().ok_or("pkt")?.to_string();
    let obj_contract_dig = obj_pkt["contract_digest"]
        .as_str()
        .ok_or("contract")?
        .to_string();
    let obj_out_ref = store.build_artifact_store().put_bytes(
        &serde_json::to_vec(&json!({
            "decision": "approve",
            "objective_id": "objective-000001",
            "contract_digest": obj_contract_dig,
            "target_id": "objective-000001",
            "packet_sha256": obj_pkt_sha,
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?,
        "application/json",
    )?;
    let obj_asg_id = "asg-obj-1";
    prob_rev = create_review_assignment(
        ws.path(),
        json!({
            "id": obj_asg_id,
            "route_id": "route-openai",
            "dossier_id": "stmt-1",
            "role": "result",
            "reviewer_id": "rev-obj",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "target_id": "objective-000001",
                "contract_digest": obj_contract_dig,
                "packet_sha256": obj_pkt_sha,
                "native_packet": obj_pkt["packet"]
            }
        }),
        prob_rev,
        "asg-obj-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        ws.path(),
        json!({
            "id": "run-obj-1",
            "assignment_id": obj_asg_id,
            "status": "completed",
            "output": obj_out_ref,
            "usage": {},
            "context_evidence": build_verified_context_evidence()
        }),
        prob_rev,
        "run-obj-1",
    )?;
    let obj_rv_spec = json!({
        "target_id": "objective-000001",
        "kind": "result",
        "decision": "approve",
        "blocking_objections": [],
        "reviewer": {
            "id": "rev-obj",
            "attestation_id": format!("review-assignment:{obj_asg_id}")
        },
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let mut tv2: Value = serde_json::from_slice(&fs::read(att.join(".search/tree.json"))?)?;
    let next_rev_num = tv2["events"]
        .as_array()
        .ok_or("e")?
        .iter()
        .filter(|e| e["payload"]["command"].as_str() == Some("review"))
        .count()
        + 1;
    let obj_rev_id = format!("review-{next_rev_num:06}");
    tv2["events"].as_array_mut().ok_or("e")?.push(json!({
        "sequence": rev + 1,
        "request_id": "hist-v1-rv-obj",
        "kind": "service_operation",
        "payload": {
            "policy_version": 1,
            "command": "review",
            "target": null,
            "spec_digest": compute_canonical_digest(&obj_rv_spec)?,
            "spec": obj_rv_spec,
            "result": {"review_id": obj_rev_id}
        }
    }));
    let mut obj_rv = obj_rv_spec.clone();
    obj_rv["id"] = json!(obj_rev_id);
    let cls_spec = json!({
        "deliverables": ["proof.tex"],
        "acceptance_ids": [acc_prem_id, "acceptance-000002"]
    });
    let cls_obj = json!({
        "schema_version": 2,
        "acceptance_ids": [acc_prem_id, "acceptance-000002"],
        "deliverables": ["proof.tex"],
        "openness": obj_rv["findings"]["openness"],
        "review": obj_rv,
    });
    let cls_dig = compute_canonical_digest(&cls_obj)?;
    tv2["events"].as_array_mut().ok_or("e")?.push(json!({
        "sequence": rev + 2,
        "request_id": "hist-v1-inh-comp",
        "kind": "service_operation",
        "payload": {
            "policy_version": 1,
            "command": "complete",
            "target": null,
            "spec_digest": compute_canonical_digest(&cls_spec)?,
            "spec": cls_spec,
            "result": {"proof_status": "proved", "execution_status": "resolved", "closure_digest": cls_dig}
        }
    }));
    write_atomic_bytes(
        &att.join(".search/tree.json"),
        &serde_json::to_vec_pretty(&tv2)?,
        false,
    )?;
    let rev_closed = rev + 2;

    let aud = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&verifier_dir),
    )?;
    assert_eq!(
        aud["ok"],
        json!(false),
        "audit must flag inherited lean-kernel violation: {aud}"
    );
    let del_cls_err = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev_closed,
        "del-cls-inh-fail",
    );
    assert!(
        del_cls_err.is_err(),
        "deliver-closure must reject inherited lean-kernel violation: {del_cls_err:?}"
    );
    let del_att_err = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev_closed,
        "del-att-inh-fail",
    );
    assert!(
        del_att_err.is_err(),
        "deliver-attempt must reject inherited lean-kernel violation: {del_att_err:?}"
    );
    Ok(())
}

fn seed_study_blobs(root: &std::path::Path) -> std::io::Result<()> {
    let blobs = root.join(".search/blobs");
    std::fs::create_dir_all(&blobs)?;
    for text in [
        "Problem statement and assumptions",
        "Novelty compared with prior results",
        "Strategy and proof obligations",
    ] {
        std::fs::write(
            blobs.join(exactory_core::fs_atomic::compute_sha256_hex(
                text.as_bytes(),
            )),
            text,
        )?;
    }
    Ok(())
}
