#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, RunBindingRequest, RunExperimentOptions,
    bind_experiment_run_request, preview_reconcile_experiment_run, reconcile_experiment_run,
    record_execution_admission, run_admitted_experiment,
};
use exactory_core::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use exactory_core::gates::{
    GateDecision, ToolAction, evaluate_attack_files_gate,
    evaluate_attack_files_gate_with_plugin_root,
};
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest, WorkspaceAttestationResolver,
    check_attack_unit, compute_attack_status, execute_search_command,
    execute_search_command_in_verifier_dir, execute_search_command_with_resolver,
    execute_search_command_with_resolver_in_verifier_dir, finish_attack,
};
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::problem_v7::validate_auxiliary_claims;
use exactory_core::research::{
    evaluate_research_gate, record_checkpoint, record_cycle, record_cycle_assessment,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::settings::UpdateMode;
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use exactory_core::update::{
    PluginStartupSyncOptions, PluginStartupSyncOutcome, UpdateEndpoints, run_plugin_startup_sync,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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
            "scope": {"kind": "named", "name": "round5_regression"}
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
        "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 120, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    });
    if let Some(mut red) = route {
        if let (Some(cls), Some(red_obj)) = (route_classification, red.as_object_mut()) {
            red_obj.insert("classification".into(), Value::String(cls.into()));
        }
        if let Some(map) = prop.as_object_mut() {
            map.insert("route".into(), red);
        }
    }
    prop
}

fn build_verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "details": {
            "excluded_sources": EXCLUDED_SOURCES
        }
    })
}

fn init_problem_with_openai_route(
    ws_root: &Path,
    authors: Option<Value>,
) -> Result<u64, Box<dyn Error>> {
    let mut init_payload = json!({
        "slug": "round5-prob",
        "area": "math.CO",
        "field": "combinatorics",
        "authors": ["author-1"]
    });
    if let (Some(prov), Some(obj)) = (authors.clone(), init_payload.as_object_mut()) {
        obj.insert("authoring_provenance".into(), prov);
    }
    let mut rev = init_problem_workspace(ws_root, init_payload, 0, "req-init-p")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let mut stmt_payload = json!({
        "id": "stmt-1",
        "title": "Round 5 test problem",
        "area": "math.CO",
        "statement": "For every positive integer n >= 1, property P(n) holds.",
        "resolution_criteria": "Prove P(n) for every positive integer n >= 1 or construct an explicit finite counterexample.",
        "neighbours": []
    });
    if let (Some(prov), Some(obj)) = (authors, stmt_payload.as_object_mut()) {
        obj.insert("authoring_provenance".into(), prov);
    }
    rev = record_problem_statement(ws_root, stmt_payload, rev, "req-stmt-1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = register_review_route(
        ws_root,
        json!({
            "id": "route-openai",
            "adapter": "openai_responses_v1",
            "model": "gpt-6.3-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "req-rt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(ws_root, Some(200), "round5", rev, "req-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws_root,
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
        "req-probe",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(rev)
}

fn write_step_evidence_for_outcome(
    attack_root: &Path,
    slug: &str,
    step: &str,
    kind: &str,
    outcome: &str,
    claim_opt: Option<&Value>,
    verifier_dir: &Path,
) -> Result<(String, Value), Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step);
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
    let (formal_target, main_lean) = if outcome == "reduction" {
        let prem_stmt = "∀ n : Nat, n ≥ 1 → 0 + n = n";
        (
            json!({
                "outcome": "reduction",
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
                "premise_targets": [{
                    "obligation_id": "obligation-000002",
                    "claim_statement": prem_stmt,
                    "assumption_ids": assumption_ids.clone(),
                    "proposition": prem_stmt
                }],
                "claim_statement": claim_statement,
                "assumption_ids": assumption_ids
            }),
            "theorem verified_prop : (∀ n : Nat, n ≥ 1 → 0 + n = n) → (∀ n : Nat, n ≥ 1 → n + 0 = n) := by\n  intro _ n _\n  exact Nat.add_zero n\n",
        )
    } else if claim_statement == "∀ n : Nat, n ≥ 1 → 0 + n = n" {
        (
            json!({
                "outcome": outcome,
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∀ n : Nat, n ≥ 1 → 0 + n = n",
                "claim_statement": claim_statement,
                "assumption_ids": assumption_ids
            }),
            "theorem verified_prop : ∀ n : Nat, n ≥ 1 → 0 + n = n := by\n  intro n _\n  exact Nat.zero_add n\n",
        )
    } else {
        (
            json!({
                "outcome": outcome,
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
                "claim_statement": claim_statement,
                "assumption_ids": assumption_ids
            }),
            "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
        )
    };
    let verify_kind = if kind == "lean" {
        fs::write(
            step_dir.join("lakefile.toml"),
            "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
        )?;
        fs::write(step_dir.join("Main.lean"), main_lean)?;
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
    let step_owned = step.to_string();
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

fn write_step_evidence(
    attack_root: &Path,
    slug: &str,
    step: &str,
    kind: &str,
    claim_opt: Option<&Value>,
    verifier_dir: &Path,
) -> Result<(String, Value), Box<dyn Error>> {
    write_step_evidence_for_outcome(
        attack_root,
        slug,
        step,
        kind,
        "proof",
        claim_opt,
        verifier_dir,
    )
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

fn record_iso_review(
    attack_root: &Path,
    ws_root: &Path,
    params: &ReviewParams<'_>,
    rev: u64,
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
    let art_dir = ws_root.join("iso");
    fs::create_dir_all(&art_dir)?;
    let mut art_doc = json!({
        "decision": "approve",
        "target_id": params.target_id,
        "packet_sha256": pkt_sha,
        "reviewer_id": params.reviewer_id,
        "subagent_id": params.subagent_id,
        "blocking_objections": []
    });
    if let Some(obj) = art_doc.as_object_mut() {
        if let Some(oid) = pkt.get("objective_id").and_then(Value::as_str) {
            obj.insert("objective_id".into(), Value::String(oid.to_string()));
        }
        if let Some(cd) = pkt.get("contract_digest").and_then(Value::as_str) {
            obj.insert("contract_digest".into(), Value::String(cd.to_string()));
        }
        if let Some(cls) = params.classification {
            obj.insert("classification".into(), Value::String(cls.into()));
        }
        if let Some(out) = params.openness {
            obj.insert("findings".into(), json!({"openness": {"outcome": out}}));
        }
    }
    let art_bytes = serde_json::to_vec(&art_doc)?;
    let rel_path = format!("iso/{}.json", params.art_name);
    fs::write(ws_root.join(&rel_path), &art_bytes)?;
    let art_sha = compute_sha256_hex(&art_bytes);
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
            "attestation_id": format!("isolated-same-family:{}", params.art_name),
            "isolated_subagent": {
                "host": "antigravity",
                "model_family": "google",
                "subagent_id": params.subagent_id,
                "blind_packet_sha256": pkt_sha,
                "artifact_path": rel_path,
                "artifact_sha256": art_sha,
                "author_context_excluded": true
            }
        },
        "findings": findings
    });
    if let (Some(cls), Some(obj)) = (params.classification, spec.as_object_mut()) {
        obj.insert("classification".into(), Value::String(cls.into()));
    }
    let res = execute_search_command(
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
    )?;
    Ok(res["revision"].as_u64().ok_or("rev")?)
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
    *prob_rev = create_review_assignment(
        ws_root,
        json!({
            "id": asg_id,
            "route_id": "route-openai",
            "dossier_id": "stmt-1",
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

fn setup_valid_native_unit(attack_root: &Path, slug: &str, unit_num: u64) -> TestResult {
    let attack_dir = attack_root.join(slug);
    let unit_dir = attack_dir.join("units").join(unit_num.to_string());
    fs::create_dir_all(&unit_dir)?;
    fs::write(
        attack_dir.join("units").join("INVENTORY.md"),
        format!("# Inventory\n- Unit {unit_num}\n"),
    )?;
    let journal_path = attack_dir.join("journal.jsonl");
    if !journal_path.is_file() || fs::read_to_string(&journal_path)?.trim().is_empty() {
        fs::write(
            &journal_path,
            format!(
                "{}\n",
                serde_json::to_string(&json!({
                    "move": 1,
                    "pass": 1,
                    "walk": "analytic",
                    "step_cites": [],
                    "costs_paid": [],
                    "strategy": "analytic",
                    "entry": "e1",
                    "trigger_features": ["f1"],
                    "action": "prove unit",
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
// 1. P0-1 & P0-2: Unsealed forged terminal/summary refused for v2 (both live
//    and dead); spawn.json identity mismatches rejected; store child_pid
//    blocks relaunch even if spawn.json is deleted; unestablished ownership
//    refuses confirm_terminated.
// =========================================================================
#[test]
fn round5_p0_1_p0_2_unsealed_terminal_refused_and_spawn_marker_identity_enforced() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "r5-p01-p02", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    let script_path = ws.path().join("experiment/code/run.py");
    fs::write(
        &script_path,
        "import json\nprint(json.dumps({'metric': 1.0}))\n",
    )?;
    let prog_sha = compute_sha256_hex(&fs::read(&script_path)?);
    let rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    let bind = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-r5-p01".into(),
            cycle_id: Some("cycle-1".into()),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(7),
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-r5-p01",
        false,
    )?;
    let rev = bind["revision"].as_u64().ok_or("rev")?;
    let store = ResearchStore::open(ws.path(), false)?;
    let binding_digest = store
        .load_snapshot()?
        .get_record("execution_binding", "adm-r5-p01")
        .and_then(|r| r.get("binding_digest"))
        .and_then(Value::as_str)
        .ok_or("binding_digest")?
        .to_string();

    let run_id = "run-r5-p01-g1";
    let run_dir = ws.path().join("research/runs").join(run_id);
    fs::create_dir_all(&run_dir)?;
    let config_doc = json!({"admission_id": "adm-r5-p01", "seed": 7});
    let config_bytes = serde_json::to_vec(&config_doc)?;
    fs::write(run_dir.join("config.json"), &config_bytes)?;
    let config_sha = compute_sha256_hex(&config_bytes);

    // Spawn a real live child process.
    let mut child = Command::new("python3")
        .args(["-c", "import time; time.sleep(60)"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let live_pid = child.id();

    // Write valid spawn.json PLUS an internally consistent UNSEALED forged terminal.json & summary.json.
    fs::write(
        run_dir.join("spawn.json"),
        serde_json::to_vec(&json!({
            "protocol_version": 2,
            "run_id": run_id,
            "generation_id": "gen-1",
            "status": "spawned",
            "pid": live_pid
        }))?,
    )?;
    fs::write(
        run_dir.join("terminal.json"),
        serde_json::to_vec(&json!({
            "admission_id": "adm-r5-p01",
            "run_id": run_id,
            "generation_id": "gen-1",
            "status": "completed",
            "exit_code": 0
        }))?,
    )?;
    fs::write(
        run_dir.join("summary.json"),
        serde_json::to_vec(&json!({
            "admission_id": "adm-r5-p01",
            "run_id": run_id,
            "ok": true,
            "metric": 999.0
        }))?,
    )?;

    let rev = store.mutate("execution.spawn", json!({}), rev, "req-sp-p01", |tx| {
        tx.put_record(
            "execution_request_claim",
            "req-run-1",
            json!({
                "id": "req-run-1",
                "request_id": "req-run-1",
                "admission_id": "adm-r5-p01",
                "generation_id": "gen-1",
                "invocation_digest": "a".repeat(64),
                "status": "active"
            }),
        )?;
        tx.put_record(
            "execution_prelaunch",
            "adm-r5-p01",
            json!({
                "protocol_version": 2,
                "id": "adm-r5-p01",
                "admission_id": "adm-r5-p01",
                "cycle_id": "cycle-1",
                "node": "run",
                "run_id": run_id,
                "generation_id": "gen-1",
                "request_id": "req-run-1",
                "invocation_digest": "a".repeat(64),
                "config_sha256": config_sha,
                "binding_digest": binding_digest,
                "program_sha256": prog_sha,
                "backend": "local",
                "timeout_seconds": 15.0,
                "seed": 7,
                "status": "spawned",
                "child_pid": live_pid
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // (a) While child is ALIVE: forged terminal.json MUST NOT recover; liveness check fails closed.
    let prev_live = preview_reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-r5-p01", "reason": "check"}),
        rev,
        "req-prev-live",
    );
    let rec_live = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-r5-p01", "reason": "check"}),
        rev,
        "req-rec-live",
    );

    // (b) Deleting spawn.json while child is ALIVE STILL fails closed via store child_pid!
    fs::remove_file(run_dir.join("spawn.json"))?;
    let rec_live_no_marker = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-r5-p01", "reason": "no marker"}),
        rev,
        "req-rec-live-nomarker",
    );

    // Clean up live child before assertions.
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        prev_live
            .err()
            .is_some_and(|e| e.to_string().contains("execution_in_progress")),
        "live v2 run with unsealed terminal.json must report execution_in_progress in preview"
    );
    assert!(
        rec_live
            .err()
            .is_some_and(|e| e.to_string().contains("execution_in_progress")),
        "live v2 run with unsealed terminal.json must report execution_in_progress in reconcile"
    );
    assert!(
        rec_live_no_marker
            .err()
            .is_some_and(|e| e.to_string().contains("execution_in_progress")),
        "live v2 run must remain blocked via store child_pid even if spawn.json is deleted"
    );

    // (c) After child exits: v2 run WITHOUT terminal_sealed + store-pinned terminal_receipt
    // MUST transition to recovery_required and NEVER recovered_terminal!
    let rec_dead = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-r5-p01", "reason": "after exit"}),
        rev,
        "req-rec-dead",
    )?;
    assert_eq!(
        rec_dead["result"]["status"],
        json!("recovery_required"),
        "dead v2 run with unsealed terminal.json must NOT recover terminal: {rec_dead}"
    );
    let rev = rec_dead["revision"].as_u64().ok_or("rev")?;

    // (d) Mismatched spawn.json run_id, generation_id, status, or pid -> execution_spawn_marker_mismatch!
    for bad_marker in [
        json!({"run_id": "wrong-run", "generation_id": "gen-1", "status": "spawned", "pid": live_pid}),
        json!({"run_id": run_id, "generation_id": "wrong-gen", "status": "spawned", "pid": live_pid}),
        json!({"run_id": run_id, "generation_id": "gen-1", "status": "completed", "pid": live_pid}),
        json!({"run_id": run_id, "generation_id": "gen-1", "status": "spawned", "pid": live_pid + 1}),
    ] {
        fs::write(run_dir.join("spawn.json"), serde_json::to_vec(&bad_marker)?)?;
        let err = preview_reconcile_experiment_run(
            ws.path(),
            json!({"admission_id": "adm-r5-p01", "reason": "bad marker"}),
            rev,
            "req-bad-marker",
        );
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains("execution_spawn_marker_mismatch")),
            "bad spawn.json {bad_marker} must fail with execution_spawn_marker_mismatch"
        );
    }
    Ok(())
}

// =========================================================================
// 2. P0-3: Transitive policy propagation across 4-level chain and shared
//    weak/strong diamond, plus isolated accept-triggered closure invalidation.
// =========================================================================
#[test]
fn round5_p0_3_transitive_policy_four_level_chain_diamond_and_isolated_accept_invalidation()
-> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    // Root obligation A is "reviewed", B is "lean-kernel", C is "reviewed", D is "reviewed".
    let contract = build_contract("n-a", "reviewed");
    let claim_a = contract["original_claim"].clone();
    let claim_b = build_claim("Lemma B(n) holds.", "claim_b", "lean-kernel");
    let claim_c = build_claim("Lemma C(n) holds.", "claim_c", "reviewed");
    let claim_d = build_claim("Lemma D(n) holds.", "claim_d", "reviewed");
    let claim_e = build_claim("Lemma E(n) holds.", "claim_e", "lean-kernel");
    let claim_f = build_claim("Lemma F(n) holds.", "claim_f", "reviewed");

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let mut rev = run("init", None, contract, 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "focus",
        None,
        json!({"session_id": "antigravity:p03", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Admit nodes for D, C, B, E, F, A.
    let mut nodes = Vec::new();
    let mut obligations = Vec::new();
    for (idx, (slug, claim)) in [
        ("n-a", claim_a.clone()),
        ("n-b", claim_b.clone()),
        ("n-c", claim_c.clone()),
        ("n-d", claim_d.clone()),
        ("n-e", claim_e.clone()),
        ("n-f", claim_f.clone()),
    ]
    .into_iter()
    .enumerate()
    {
        let p = run(
            "propose",
            None,
            build_proposal("analytic", slug, claim, None, None, None),
            rev,
            &format!("prop-{idx}"),
        )?;
        rev = p["revision"].as_u64().ok_or("rev")?;
        let pid = p["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let oid = p["result"]["obligation_id"]
            .as_str()
            .ok_or("oid")?
            .to_string();
        rev = record_iso_review(
            &attack_root,
            ws.path(),
            &ReviewParams {
                target_id: &pid,
                kind: "proposal",
                reviewer_id: "r-prop",
                subagent_id: &format!("sp-{idx}"),
                art_name: &format!("p-{idx}"),
                openness: None,
                classification: None,
                req_id: &format!("rvp-{idx}"),
            },
            rev,
        )?;
        let adm = run("admit", Some(&pid), json!({}), rev, &format!("adm-{idx}"))?;
        rev = adm["revision"].as_u64().ok_or("rev")?;
        let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        nodes.push(nid);
        obligations.push(oid);
    }

    // Helper: create checkpoint + review + accept on node_idx with given standard and deps.
    let accept_node = |node_idx: usize,
                       slug: &str,
                       claim: Value,
                       step_kind: &str,
                       std_name: &str,
                       deps: Vec<String>,
                       tag: &str,
                       rev_cur: &mut u64|
     -> Result<Result<String, String>, Box<dyn Error>> {
        if tag != "c-lean-bad" {
            *rev_cur = run(
                "begin",
                Some(&nodes[node_idx]),
                json!({"move": 1, "author_id": "author-1"}),
                *rev_cur,
                &format!("beg-{tag}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }
        let (ev, ft) = write_step_evidence(
            &attack_root,
            slug,
            &format!("step-{tag}"),
            step_kind,
            Some(&claim),
            &verifier_dir,
        )?;
        let mut ck_spec = json!({
            "kind": "proof",
            "standard": std_name,
            "dependency_ids": deps,
            "obligation_id": obligations[node_idx],
            "claim": claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev]
        });
        if std_name == "lean-kernel" {
            ck_spec["formal_target"] = ft;
        }
        let ck = run(
            "checkpoint",
            Some(&nodes[node_idx]),
            ck_spec,
            *rev_cur,
            &format!("ck-{tag}"),
        )?;
        *rev_cur = ck["revision"].as_u64().ok_or("rev")?;
        let cid = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        *rev_cur = record_iso_review(
            &attack_root,
            ws.path(),
            &ReviewParams {
                target_id: &cid,
                kind: "result",
                reviewer_id: "r-res",
                subagent_id: &format!("sr-{tag}"),
                art_name: &format!("r-{tag}"),
                openness: Some("supported_open"),
                classification: None,
                req_id: &format!("rvr-{tag}"),
            },
            *rev_cur,
        )?;
        let acc = run(
            "accept",
            Some(&cid),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": std_name,
                "dependency_ids": deps
            }),
            *rev_cur,
            &format!("acc-{tag}"),
        );
        match acc {
            Ok(val) => {
                *rev_cur = val["revision"].as_u64().ok_or("rev")?;
                let aid = val["result"]["acceptance_id"]
                    .as_str()
                    .ok_or("aid")?
                    .to_string();
                *rev_cur = run(
                    "retreat",
                    Some(&nodes[node_idx]),
                    json!({"criterion_id":"switch methods","reason": "next"}),
                    *rev_cur,
                    &format!("ret-{tag}"),
                )?["revision"]
                    .as_u64()
                    .ok_or("rev")?;
                Ok(Ok(aid))
            }
            Err(e) => {
                *rev_cur=run("set-aside",Some(&cid),json!({"objective_id":"objective-000001","session_id":"codex:test","message_id":format!("defer-{tag}"),"instruction":"Set aside the rejected candidate.","provenance":{"source":"reported_by_agent"}}),*rev_cur,&format!("defer-{tag}"))?["revision"].as_u64().ok_or("revision")?;
                if tag == "c-lean-bad" {
                    return Ok(Err(e.to_string()));
                }
                *rev_cur = run(
                    "retreat",
                    Some(&nodes[node_idx]),
                    json!({"criterion_id":"switch methods","reason": "failed"}),
                    *rev_cur,
                    &format!("ret-{tag}"),
                )?["revision"]
                    .as_u64()
                    .ok_or("rev")?;
                Ok(Err(e.to_string()))
            }
        }
    };

    // D (reviewed, standard=reviewed).
    let acc_d = accept_node(
        3,
        "n-d",
        claim_d,
        "certificate",
        "reviewed",
        vec![],
        "d",
        &mut rev,
    )?
    .map_err(|e| format!("D should accept: {e}"))?;
    // Attempting C with standard=lean-kernel on reviewed obligation depending on reviewed D MUST FAIL
    // because max(obligation_policy, acceptance_standard) propagates lean-kernel to dependencies (P0-C).
    let c_lean_err = accept_node(
        2,
        "n-c",
        claim_c.clone(),
        "lean",
        "lean-kernel",
        vec![acc_d.clone()],
        "c-lean-bad",
        &mut rev,
    )?;
    assert!(
        c_lean_err.is_err(),
        "C(standard=lean-kernel) depending on reviewed D must be rejected at accept time"
    );
    // C (reviewed, standard=reviewed, depends on D) succeeds under matching reviewed policy.
    let acc_c = accept_node(
        2,
        "n-c",
        claim_c,
        "certificate",
        "reviewed",
        vec![acc_d.clone()],
        "c",
        &mut rev,
    )?
    .map_err(|e| format!("C should accept under reviewed claim policy and standard: {e}"))?;

    // (a) 4-level chain: B (lean-kernel) depends on C (reviewed) which depends on D (reviewed)!
    // Must FAIL because B's lean-kernel policy propagates transitively through C to D!
    let b_err = accept_node(
        1,
        "n-b",
        claim_b,
        "lean",
        "lean-kernel",
        vec![acc_c.clone()],
        "b",
        &mut rev,
    )?;
    assert!(
        b_err.is_err(),
        "B(lean-kernel) -> C(lean-kernel) -> D(reviewed) must be rejected by transitive policy propagation"
    );

    // (b) Shared diamond: F(reviewed, std=reviewed) depends on D; E(lean-kernel) depends on [F, C]
    // where D is reached FIRST via weak F(reviewed) and SECOND via strict C(lean-kernel) under E(lean-kernel)!
    let acc_f = accept_node(
        5,
        "n-f",
        claim_f,
        "certificate",
        "reviewed",
        vec![acc_d.clone()],
        "f",
        &mut rev,
    )?
    .map_err(|e| format!("F should accept: {e}"))?;
    let e_err = accept_node(
        4,
        "n-e",
        claim_e,
        "lean",
        "lean-kernel",
        vec![acc_f.clone(), acc_c.clone()],
        "e",
        &mut rev,
    )?;
    assert!(
        e_err.is_err(),
        "shared diamond reaching weak leaf D under strict E(lean-kernel) must be rejected"
    );

    // (c) Isolate accept-triggered closure invalidation (Reg 03):
    // Create and review a counterexample checkpoint on obligation_f BEFORE closing root A, so
    // no checkpoint event runs after complete. Verify root is "proved" right before accept, then
    // accept the counterexample and verify accept ALONE transitions proof_status to "invalidated"!
    let acc_a = accept_node(
        0,
        "n-a",
        claim_a,
        "certificate",
        "reviewed",
        vec![acc_f.clone()],
        "a",
        &mut rev,
    )?
    .map_err(|e| format!("A should accept: {e}"))?;

    let (ev_f_cex, _) = write_step_evidence(
        &attack_root,
        "n-f",
        "step-f-cex",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck_f_cex = run(
        "checkpoint",
        Some(&nodes[5]),
        json!({
            "kind": "proof",
            "intended_outcome": "counterexample",
            "obligation_id": obligations[5],
            "claim": build_claim("Lemma F(n) holds.", "claim_f", "reviewed"),
            "origin": {"kind": "external_result", "source_id": "deterministic-step-2"},
            "evidence_digests": [ev_f_cex]
        }),
        rev,
        "ck-f-cex",
    )?;
    rev = ck_f_cex["revision"].as_u64().ok_or("rev")?;
    let ck_f_cex_id = ck_f_cex["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &ReviewParams {
            target_id: &ck_f_cex_id,
            kind: "result",
            reviewer_id: "r-f-cex",
            subagent_id: "sf-cex",
            art_name: "f-cex",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-f-cex",
        },
        rev,
    )?;

    rev=run("set-aside",Some(&ck_f_cex_id),json!({"objective_id":"objective-000001","session_id":"codex:test","message_id":"defer-counterexample","instruction":"Defer counterexample acceptance.","provenance":{"source":"reported_by_agent"}}),rev,"defer-counterexample")?["revision"].as_u64().ok_or("revision")?;
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &ReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "r-obj",
            subagent_id: "so-1",
            art_name: "obj-1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-obj-1",
        },
        rev,
    )?;
    let comp = run(
        "complete",
        None,
        json!({"outcome": "proof", "acceptance_ids": [acc_d, acc_f, acc_a], "deliverables": ["proof.tex"]}),
        rev,
        "comp-1",
    )?;
    rev = comp["revision"].as_u64().ok_or("rev")?;
    assert_eq!(comp["result"]["proof_status"], json!("proved"));

    // Verify closure is STILL proved immediately BEFORE accept (no checkpoint ran after complete)!
    let status_before = execute_search_command(
        &attack_root,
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
        status_before["proof_status"],
        json!("proved"),
        "root closure must be proved immediately before accept: {status_before}"
    );
    // Now accept the conflicting counterexample on obligation_f -> MUST invalidate root closure inside accept!
    let acc_f_cex = run(
        "accept",
        Some(&ck_f_cex_id),
        json!({
            "outcome": "counterexample",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-f-cex",
    )?;
    let _ = acc_f_cex["revision"].as_u64().ok_or("rev")?;
    let status_after = execute_search_command(
        &attack_root,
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
        status_after["proof_status"],
        json!("invalidated"),
        "accepting a conflicting counterexample on a contributing dependency must immediately invalidate active closure: {status_after}"
    );
    Ok(())
}

// =========================================================================
// 3. P0-4: Mixed-version migration from genuine 0.95.0 golden fixture
//    refuses accepting a legacy v1 checkpoint without result_candidate until
//    re-checkpointed under v2.
// =========================================================================
#[test]
fn round5_p0_4_mixed_version_migration_from_genuine_v0950_golden_refuses_legacy_accept()
-> TestResult {
    let fixture: Value = serde_json::from_str(GOLDEN_V0950_FIXTURE)?;
    let td = tempdir()?;
    let ws = fs::canonicalize(td.path())?.join("ws");
    let attack_root = fs::canonicalize(td.path())?.join("attack");
    fs::create_dir_all(ws.join(".exactory"))?;
    fs::create_dir_all(attack_root.join(".search"))?;

    // Hydrate workspace store + CAS + step-1 evidence from genuine 0.95.0 fixture.
    fs::write(
        ws.join(".exactory/store-v2.json"),
        serde_json::to_string_pretty(&fixture["problem_store_v2_before_deliver"])?,
    )?;
    if let Some(cas) = fixture["problem_cas_artifacts"].as_object() {
        for (rel, body) in cas {
            let p = ws.join(rel);
            if let Some(par) = p.parent() {
                fs::create_dir_all(par)?;
            }
            fs::write(&p, body.as_str().ok_or("cas")?)?;
        }
    }
    let step_dir = attack_root.join("root-v1/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("inspection.log"),
        fixture["step_evidence_log_utf8"].as_str().ok_or("log")?,
    )?;
    fs::write(
        step_dir.join("result.json"),
        fixture["step_evidence_result_json_raw"]
            .as_str()
            .ok_or("res")?,
    )?;

    // Truncate genuine 0.95.0 tree_before_deliver right AFTER event 10 (reviewed v1 checkpoint-000001, BEFORE v1 accept!).
    let mut tree = fixture["tree_before_deliver"].clone();
    tree["events"].as_array_mut().ok_or("events")?.truncate(10);
    fs::write(
        attack_root.join(".search/tree.json"),
        serde_json::to_vec_pretty(&tree)?,
    )?;

    let store = ResearchStore::open(&ws, false)?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let resolver = WorkspaceAttestationResolver::new(&store);
    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_with_resolver_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&resolver),
            Some(&verifier_dir),
        )
    };

    // Append a v2 focus event to migrate the tree to v2, then attempt accepting legacy checkpoint-000001.
    let rev = run(
        "focus",
        None,
        json!({"session_id": "codex:migrated-v2", "focus_request_id": "f-v2"}),
        10,
        "req-v2-focus",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    for outcome in ["proof", "counterexample"] {
        let err = run(
            "accept",
            Some("checkpoint-000001"),
            json!({
                "outcome": outcome,
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            rev,
            &format!("req-legacy-acc-{outcome}"),
        );
        assert!(
            err.err().is_some_and(|e| e
                .to_string()
                .contains("legacy_checkpoint_recheckpoint_required")),
            "v2 accept({outcome}) on legacy v1 checkpoint must fail with legacy_checkpoint_recheckpoint_required"
        );
    }

    // Re-checkpointing under v2 with authentic v2 step evidence (exit_code: 0 + verification-receipt.json),
    // reviewing, and accepting SUCCEEDS!
    let (step2_sha, _) = write_step_evidence(
        &attack_root,
        "root-v1",
        "step-2",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck2 = run(
        "checkpoint",
        Some("node-000001"),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": fixture["tree_before_deliver"]["contract"]["original_claim"],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [step2_sha]
        }),
        rev,
        "req-v2-ck2",
    )?;
    let rev = ck2["revision"].as_u64().ok_or("rev")?;
    let ck2_id = ck2["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let rev = record_iso_review(
        &attack_root,
        &ws,
        &ReviewParams {
            target_id: &ck2_id,
            kind: "result",
            reviewer_id: "rev-v2",
            subagent_id: "sub-v2",
            art_name: "v2-ck2",
            openness: Some("supported_open"),
            classification: None,
            req_id: "req-v2-rv",
        },
        rev,
    )?;
    let acc2 = run(
        "accept",
        Some(&ck2_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "req-v2-acc",
    )?;
    assert_eq!(acc2["result"]["acceptance_id"], json!("acceptance-000001"));
    Ok(())
}

// =========================================================================
// 4. P0-6: problem_v7 rejects mixed known/unknown authors, historical author
//    masking current missing provenance, missing/null blocking_objections,
//    duplicate conflicting claim decisions, and mismatched/counterexample
//    native results.
// =========================================================================
#[test]
fn round5_p0_6_problem_v7_strict_author_lineage_blocking_objections_duplicates_and_native_claim_binding()
-> TestResult {
    let stmt_text = "For every positive integer n >= 1, bound B(n) <= 2n holds.";
    let make_cas_aux = |support_ref: Value, probe_ref: Value| {
        json!([{
            "id": "aux-1",
            "statement": stmt_text,
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": stmt_text, "surplus_justification": null},
            "support_ref": support_ref,
            "verification_standing": "cross_family_attested",
            "falsification_audit": {
                "reverse_direction_check": "checked",
                "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": probe_ref, "result": "survived"}],
                "performer_independence": "independent_route",
                "outcome": "survived"
            }
        }])
    };

    // Helper: creates a workspace with given current statement provenance and review output JSON.
    let eval_case = |init_prov: Option<Value>,
                     stmt1_prov: Option<Value>,
                     stmt2_prov: Option<Value>,
                     review_output: Value|
     -> Result<bool, Box<dyn Error>> {
        let ws = tempdir()?;
        let mut rev = init_problem_with_openai_route(ws.path(), init_prov)?;
        if let Some(p1) = stmt1_prov {
            rev = record_problem_statement(
                ws.path(),
                json!({
                    "id": "stmt-hist",
                    "title": "Round 5 historical statement S1",
                    "area": "math.CO",
                    "statement": stmt_text,
                    "resolution_criteria": "Prove B(n) <= 2n for all n >= 1 or construct a counterexample.",
                    "neighbours": [],
                    "authoring_provenance": p1
                }),
                rev,
                "req-s1-upd",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }
        let target_stmt = if stmt2_prov.is_some() {
            let mut s2 = json!({
                "id": "stmt-2",
                "title": "S2 current without provenance",
                "area": "math.CO",
                "statement": stmt_text,
                "resolution_criteria": "Prove B(n) <= 2n for all n >= 1 or construct a counterexample.",
                "neighbours": []
            });
            if let Some(p2) = stmt2_prov
                && !p2.is_null()
            {
                s2["authoring_provenance"] = p2;
            }
            rev = record_problem_statement(ws.path(), s2, rev, "req-s2")?["revision"]
                .as_u64()
                .ok_or("rev")?;
            "stmt-2"
        } else {
            "stmt-1"
        };
        let store = ResearchStore::open(ws.path(), false)?;
        let artifacts = store.build_artifact_store();
        let out_ref =
            artifacts.put_bytes(&serde_json::to_vec(&review_output)?, "application/json")?;
        rev = store.mutate("test.seed_rd_and_sel", json!({}), rev, "req-seed", |tx| {
            tx.put_record(
                "reading",
                "rd-1",
                json!({"id": "rd-1", "version_id": "v1", "depth": "fulltext", "title": "Ref"}),
            )?;
            tx.put_record(
                "problem_selection",
                "current",
                json!({"statement_id": target_stmt}),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-1",
                "route_id": "route-openai",
                "dossier_id": target_stmt,
                "role": "result",
                "reviewer_id": "rev-1",
                "author_id": "author-1",
                "context": {"reading_id": "rd-1"}
            }),
            rev,
            "req-asg",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_review_run(
            ws.path(),
            json!({
                "id": "run-1",
                "assignment_id": "asg-1",
                "status": "completed",
                "output": out_ref,
                "usage": {},
                "context_evidence": build_verified_context_evidence()
            }),
            rev,
            "req-run",
        )?;
        let snap = store.load_snapshot()?;
        let support =
            json!({"kind": "reading", "reading_id": "rd-1", "version_id": "v1", "locator": "p. 1"});
        let probe_art = artifacts.put_bytes(b"probe-bytes", "text/plain")?;
        let probe_ref = json!({
            "kind": "cas_artifact",
            "sha256": probe_art.sha256,
            "path": probe_art.path,
            "size": probe_art.size,
            "media_type": probe_art.media_type
        });
        Ok(validate_auxiliary_claims(&make_cas_aux(support, probe_ref), &snap, &artifacts).is_ok())
    };

    let clean_google_prov = json!([{"model_family": "google", "serving_provider": "google"}]);
    let mixed_unknown_prov = json!([
        {"model_family": "google", "serving_provider": "google"},
        {"model_family": "unknown", "serving_provider": "unknown"}
    ]);
    let reading_ref =
        json!({"kind": "reading", "reading_id": "rd-1", "version_id": "v1", "locator": "p. 1"});
    let clean_review = json!({
        "decision": "approve",
        "blocking_objections": [],
        "claims": [{
            "claim_id": "aux-1",
            "decision": "approve",
            "statement": stmt_text,
            "support_ref": reading_ref,
            "blocking_objections": []
        }]
    });

    // Baseline clean case passes.
    assert!(
        eval_case(
            Some(clean_google_prov.clone()),
            None,
            None,
            clean_review.clone()
        )?,
        "baseline valid cross-family auxiliary claim must pass"
    );
    // (a) Mixed known + unknown author provenance fails closed.
    assert!(
        !eval_case(Some(mixed_unknown_prov), None, None, clean_review.clone())?,
        "mixed known + unknown authoring_provenance must fail closed"
    );
    // (b) Historical stmt-1 with known provenance must NOT mask current stmt-2 lacking provenance!
    assert!(
        !eval_case(
            None,
            Some(clean_google_prov.clone()),
            Some(Value::Null),
            clean_review.clone()
        )?,
        "historical known statement must not mask current statement missing authoring_provenance"
    );
    // (c) Missing or null blocking_objections at top level or claim level fails closed.
    let no_top_bo = json!({
        "decision": "approve",
        "claims": [{
            "claim_id": "aux-1",
            "decision": "approve",
            "statement": stmt_text,
            "support_ref": reading_ref,
            "blocking_objections": []
        }]
    });
    let null_claim_bo = json!({
        "decision": "approve",
        "blocking_objections": [],
        "claims": [{
            "claim_id": "aux-1",
            "decision": "approve",
            "statement": stmt_text,
            "support_ref": reading_ref,
            "blocking_objections": Value::Null
        }]
    });
    assert!(!eval_case(
        Some(clean_google_prov.clone()),
        None,
        None,
        no_top_bo
    )?);
    assert!(!eval_case(
        Some(clean_google_prov.clone()),
        None,
        None,
        null_claim_bo
    )?);

    // (d) Duplicate/conflicting claim decisions for the same claim_id fail closed!
    let dup_conflict = json!({
        "decision": "approve",
        "blocking_objections": [],
        "claims": [
            {
                "claim_id": "aux-1",
                "decision": "approve",
                "statement": stmt_text,
                "support_ref": reading_ref,
                "blocking_objections": []
            },
            {
                "claim_id": "aux-1",
                "decision": "reject",
                "statement": stmt_text,
                "support_ref": reading_ref,
                "blocking_objections": ["gap in step 2"]
            }
        ]
    });
    assert!(
        !eval_case(Some(clean_google_prov.clone()), None, None, dup_conflict)?,
        "duplicate/conflicting claim review entries must fail closed"
    );

    // (e) Native result support_ref binding: mismatched statement, counterexample outcome, AND
    // linkless v2 cross-family acceptance refused; exact proved statement WITH authenticated
    // review lineage accepted! (Astra Round 19 P0-1)
    let ws2 = tempdir()?;
    let mut rev2 = init_problem_with_openai_route(ws2.path(), Some(clean_google_prov))?;
    let store2 = ResearchStore::open(ws2.path(), false)?;
    let artifacts2 = store2.build_artifact_store();
    let cur_key = compute_canonical_digest(&json!({"attack_root": "/a", "objective_id": "obj-1"}))?;
    let cur_key_linkless =
        compute_canonical_digest(&json!({"attack_root": "/a-linkless", "objective_id": "obj-ll"}))?;
    let mk_v2_item = |ob_id: &str,
                      ck_id: &str,
                      acc_id: &str,
                      statement: &str,
                      outcome: &str|
     -> Result<(Value, Value, Value), Box<dyn std::error::Error>> {
        let claim = json!({
            "statement": statement,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "round5_p06"}
        });
        let cid = exactory_core::math_search::compute_claim_identity(&claim)?;
        let cand = json!({
            "outcome": outcome,
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        });
        let cdig = compute_canonical_digest(&cand)?;
        let ck_sha = compute_canonical_digest(&json!({"id": ck_id, "cdig": cdig}))?;
        Ok((
            json!({"id": ob_id, "status": "accepted", "proof_policy": "reviewed", "claim": claim}),
            json!({
                "id": ck_id,
                "obligation_id": ob_id,
                "kind": "proof",
                "claim": claim,
                "claim_identity": cid,
                "checkpoint_sha256": ck_sha,
                "result_candidate": cand,
                "result_candidate_digest": cdig
            }),
            json!({
                "id": acc_id,
                "obligation_id": ob_id,
                "checkpoint_id": ck_id,
                "status": "accepted",
                "outcome": outcome,
                "classification": "analytical",
                "standard": "reviewed",
                "witness_eligible": true,
                "dependency_ids": [],
                "claim": claim,
                "claim_identity": cid,
                "checkpoint_sha256": ck_sha,
                "result_candidate_digest": cdig,
                "independence_standing": "cross_family_attested",
                "isolation_assurance_tier": "harness_constructed_http_wire"
            }),
        ))
    };
    let (ob_exact, mut ck_exact, mut acc_exact) = mk_v2_item(
        "obligation-000001",
        "checkpoint-exact",
        "acc-exact",
        stmt_text,
        "proof",
    )?;
    let (ob_diff, ck_diff, acc_diff) = mk_v2_item(
        "obligation-000002",
        "checkpoint-diff",
        "acc-diff",
        "Completely unrelated theorem Z.",
        "proof",
    )?;
    let (ob_cex, ck_cex, acc_cex) = mk_v2_item(
        "obligation-000003",
        "checkpoint-cex",
        "acc-cex",
        stmt_text,
        "counterexample",
    )?;
    let (ob_ll, ck_ll, acc_ll) = mk_v2_item(
        "obligation-000001",
        "checkpoint-linkless",
        "acc-linkless",
        stmt_text,
        "proof",
    )?;
    // Genuine authenticated review lineage for acc-exact via real create_review_assignment + record_review_run.
    let contract_na1 = json!({
        "root_obligation": "obligation-000001",
        "proof_policy": "reviewed",
        "original_claim": ob_exact["claim"]
    });
    let contract_na1_dig = compute_canonical_digest(&contract_na1)?;
    let pkt_exact = json!({
        "id": "checkpoint-exact",
        "obligation_id": "obligation-000001",
        "kind": "proof",
        "claim": ob_exact["claim"],
        "result_candidate": ck_exact["result_candidate"]
    });
    let ck_exact_sha = compute_canonical_digest(&pkt_exact)?;
    let out_exact = json!({
        "decision": "approve",
        "objective_id": "obj-1",
        "contract_digest": contract_na1_dig,
        "target_id": "checkpoint-exact",
        "packet_sha256": ck_exact_sha,
        "checkpoint_sha256": ck_exact_sha,
        "reviewer_id": "rev-r5-exact",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let out_exact_ref = artifacts2.put_bytes(
        exactory_core::store::encode_canonical_json(&out_exact)?.as_bytes(),
        "application/json",
    )?;
    rev2 = create_review_assignment(
        ws2.path(),
        json!({
            "id": "asg-r5-exact",
            "dossier_id": "checkpoint-exact",
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": "rev-r5-exact",
            "author_id": "author-1",
            "context": {
                "objective_id": "obj-1",
                "contract_digest": contract_na1_dig,
                "target_id": "checkpoint-exact",
                "packet_sha256": ck_exact_sha,
                "checkpoint_sha256": ck_exact_sha,
                "native_packet": pkt_exact
            }
        }),
        rev2,
        "req-asg-r5-exact",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev2 = record_review_run(
        ws2.path(),
        json!({
            "id": "run-r5-exact",
            "assignment_id": "asg-r5-exact",
            "route_id": "route-openai",
            "status": "completed",
            "output": out_exact_ref,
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
        rev2,
        "req-run-r5-exact",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ck_exact["checkpoint_sha256"] = json!(ck_exact_sha);
    acc_exact["checkpoint_sha256"] = json!(ck_exact_sha);
    acc_exact["review_assignment_id"] = json!("asg-r5-exact");
    acc_exact["acceptance_policy_version"] = json!(2);
    acc_exact["attestation_invocation_id"] = json!("run-r5-exact");
    acc_exact["attestation_output_digest"] = json!(out_exact_ref.sha256);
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
        if let Some(val) = acc_exact.get(key)
            && !val.is_null()
        {
            deliv_proj.insert(key.to_string(), val.clone());
        }
    }
    let exact_deliv_dig = compute_canonical_digest(&Value::Object(deliv_proj))?;
    let exact_link_key = compute_canonical_digest(&json!({
        "attack_root": "/a",
        "objective_id": "obj-1",
        "acceptance_id": "acc-exact"
    }))?;
    let _ = store2.mutate("test.seed_native_claims", json!({}), rev2, "req-sn", |tx| {
        tx.put_record(
            "native_acceptance_review",
            &exact_link_key,
            json!({
                "attack_root": "/a",
                "objective_id": "obj-1",
                "acceptance_id": "acc-exact",
                "checkpoint_id": "checkpoint-exact",
                "delivered_acceptance_digest": exact_deliv_dig,
                "review": {
                    "assignment_id": "asg-r5-exact",
                    "invocation_id": "run-r5-exact",
                    "output_digest": out_exact_ref.sha256,
                    "reviewer_id": "rev-r5-exact",
                    "checkpoint_sha256": ck_exact_sha,
                    "contract_digest": contract_na1_dig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        )?;
        let na1_doc = json!({
            "id": "na-1",
            "schema_version": 1,
            "summary_policy_version": 2,
            "attack_root": "/a",
            "objective_id": "obj-1",
            "contract": contract_na1,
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
            "obligations": [ob_exact, ob_diff, ob_cex],
            "routes": [],
            "checkpoints": [ck_diff, ck_cex, ck_exact],
            "acceptances": [acc_diff, acc_cex, acc_exact]
        });
        let na1_dig = compute_canonical_digest(&na1_doc)?;
        tx.put_record("native_attempt", &na1_dig, na1_doc)?;
        tx.put_record(
            "native_attempt_current",
            &cur_key,
            json!({
                "attack_root": "/a",
                "objective_id": "obj-1",
                "native_attempt_digest": na1_dig
            }),
        )?;
        // Negative control retained from Round 19 P0-1: linkless v2 cross-family native attempt
        // without authenticated review lineage MUST fail closed.
        let na_ll_doc = json!({
            "id": "na-linkless",
            "schema_version": 1,
            "summary_policy_version": 2,
            "attack_root": "/a-linkless",
            "objective_id": "obj-ll",
            "contract": {
                "root_obligation": "obligation-000001",
                "proof_policy": "reviewed",
                "original_claim": ob_ll["claim"]
            },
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
            "obligations": [ob_ll],
            "routes": [],
            "checkpoints": [ck_ll],
            "acceptances": [acc_ll]
        });
        let na_ll_dig = compute_canonical_digest(&na_ll_doc)?;
        tx.put_record("native_attempt", &na_ll_dig, na_ll_doc)?;
        tx.put_record(
            "native_attempt_current",
            &cur_key_linkless,
            json!({
                "attack_root": "/a-linkless",
                "objective_id": "obj-ll",
                "native_attempt_digest": na_ll_dig
            }),
        )?;
        Ok(json!({}))
    })?;
    let snap2 = store2.load_snapshot()?;
    let cas_ref = artifacts2.put_bytes(b"probe", "text/plain")?;
    let cas_val = json!({
        "kind": "cas_artifact",
        "sha256": cas_ref.sha256,
        "path": cas_ref.path,
        "size": cas_ref.size,
        "media_type": cas_ref.media_type
    });
    let make_res_aux = |res_id: &str| {
        json!([{
            "id": "aux-res",
            "statement": stmt_text,
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": stmt_text, "surplus_justification": null},
            "support_ref": {"kind": "result", "id": res_id},
            "verification_standing": "cross_family_attested",
            "falsification_audit": {
                "reverse_direction_check": "checked",
                "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": cas_val, "result": "survived"}],
                "performer_independence": "independent_route",
                "outcome": "survived"
            }
        }])
    };
    assert!(
        validate_auxiliary_claims(&make_res_aux("acc-diff"), &snap2, &artifacts2).is_err(),
        "unrelated native acceptance statement must be refused"
    );
    assert!(
        validate_auxiliary_claims(&make_res_aux("acc-cex"), &snap2, &artifacts2).is_err(),
        "counterexample native acceptance must be refused as proof support"
    );
    let err_ll = validate_auxiliary_claims(&make_res_aux("acc-linkless"), &snap2, &artifacts2)
        .err()
        .ok_or("linkless v2 cross-family acceptance must fail closed")?;
    assert!(
        err_ll.to_string().contains("native_review_link_missing"),
        "expected native_review_link_missing for linkless v2 cross-family fixture, got: {err_ll}"
    );
    validate_auxiliary_claims(&make_res_aux("acc-exact"), &snap2, &artifacts2)?;
    Ok(())
}

// =========================================================================
// 5. P1-1 & P1-2: Computational or unclassified route review refused under
//    certificate policy (analytical succeeds); approving route_review after
//    closure invalidates active closure established via reduction_acceptance.
// =========================================================================
#[test]
fn round5_p1_1_p1_2_computational_route_classification_and_post_closure_route_replacement()
-> TestResult {
    // Part A (P1-1): Under "certificate" policy, unclassified and computational routes refused; analytical accepted.
    for (route_cls, review_cls, expect_ok) in [
        (None, None, false),
        (Some("computational"), Some("computational"), false),
        (Some("analytical"), Some("analytical"), true),
    ] {
        let ws = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let attack_root = ws.path().join("attack");
        seed_study_blobs(&attack_root)?;
        let contract = build_contract("n-root", "certificate");
        let claim_sub = build_claim("Sublemma Q(n) holds.", "sub_q", "certificate");
        let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(ws.path()),
                    expected_revision: Some(rev),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };
        let mut rev = run("init", None, contract, 0, "init")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = run(
            "focus",
            None,
            json!({"session_id": "antigravity:p11", "focus_request_id": "f1"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let p_sub = run(
            "propose",
            None,
            build_proposal(
                "analytic",
                "n-sub",
                claim_sub.clone(),
                None,
                Some(json!({"conclusion": "obligation-000001", "premises": ["obligation-000002"]})),
                route_cls,
            ),
            rev,
            "p-sub",
        )?;
        rev = p_sub["revision"].as_u64().ok_or("rev")?;
        let pid = p_sub["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        rev = record_iso_review(
            &attack_root,
            ws.path(),
            &ReviewParams {
                target_id: &pid,
                kind: "proposal",
                reviewer_id: "r1",
                subagent_id: "s1",
                art_name: "p1",
                openness: None,
                classification: None,
                req_id: "rv1",
            },
            rev,
        )?;
        let adm = run("admit", Some(&pid), json!({}), rev, "adm")?;
        rev = adm["revision"].as_u64().ok_or("rev")?;
        let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        rev = run(
            "begin",
            Some(&nid),
            json!({"move": 1, "author_id": "author-1"}),
            rev,
            "beg",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let (ev, _) = write_step_evidence(
            &attack_root,
            "n-sub",
            "step-1",
            "certificate",
            None,
            &verifier_dir,
        )?;
        let ck = run(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "obligation_id": "obligation-000002",
                "claim": claim_sub,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev]
            }),
            rev,
            "ck",
        )?;
        rev = ck["revision"].as_u64().ok_or("rev")?;
        let cid = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        rev = record_iso_review(
            &attack_root,
            ws.path(),
            &ReviewParams {
                target_id: &cid,
                kind: "result",
                reviewer_id: "r2",
                subagent_id: "s2",
                art_name: "r2",
                openness: Some("supported_open"),
                classification: None,
                req_id: "rv2",
            },
            rev,
        )?;
        let acc = run(
            "accept",
            Some(&cid),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "certificate",
                "dependency_ids": []
            }),
            rev,
            "acc",
        )?;
        rev = acc["revision"].as_u64().ok_or("rev")?;
        let aid = acc["result"]["acceptance_id"]
            .as_str()
            .ok_or("aid")?
            .to_string();
        rev = record_iso_review(
            &attack_root,
            ws.path(),
            &ReviewParams {
                target_id: "route-000001",
                kind: "result",
                reviewer_id: "r3",
                subagent_id: "s3",
                art_name: "rt1",
                openness: Some("supported_open"),
                classification: review_cls,
                req_id: "rv-rt",
            },
            rev,
        )?;
        rev = record_iso_review(
            &attack_root,
            ws.path(),
            &ReviewParams {
                target_id: "objective-000001",
                kind: "result",
                reviewer_id: "r4",
                subagent_id: "s4",
                art_name: "obj1",
                openness: Some("supported_open"),
                classification: None,
                req_id: "rv-obj",
            },
            rev,
        )?;
        let comp = run(
            "complete",
            None,
            json!({"outcome": "proof", "acceptance_ids": [aid], "deliverables": ["proof.tex"]}),
            rev,
            "comp",
        );
        assert_eq!(
            comp.is_ok(),
            expect_ok,
            "certificate policy route_cls={route_cls:?} review_cls={review_cls:?} got {comp:?}"
        );
    }

    // Part B (P1-2): Closing via reduction_acceptance, then adding an approving route_review
    // changes route authorization and MUST immediately invalidate active closure!
    let ws2 = tempdir()?;
    let verifier2_td = tempdir()?;
    let verifier2_dir = verifier2_td.path().join("verifier");
    let attack_root2 = ws2.path().join("attack");
    seed_study_blobs(&attack_root2)?;
    let mut contract2 = build_contract("n-root", "reviewed");
    contract2["original_claim"]["statement"] = json!("∀ n : Nat, n ≥ 1 → n + 0 = n");
    let claim_root2 = contract2["original_claim"].clone();
    let claim_sub2 = build_claim("∀ n : Nat, n ≥ 1 → 0 + n = n", "sub_r", "reviewed");
    let run2 = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &attack_root2,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws2.path()),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier2_dir),
        )
    };
    let mut rev2 = run2("init", None, contract2, 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev2 = run2(
        "focus",
        None,
        json!({"session_id": "antigravity:p12", "focus_request_id": "f1"}),
        rev2,
        "foc2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let p_r = run2(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root2.clone(), None, None, None),
        rev2,
        "p-r",
    )?;
    rev2 = p_r["revision"].as_u64().ok_or("rev")?;
    let p_r_id = p_r["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let p_s = run2(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-sub",
            claim_sub2.clone(),
            None,
            Some(json!({"conclusion": "obligation-000001", "premises": ["obligation-000002"]})),
            Some("analytical"),
        ),
        rev2,
        "p-s",
    )?;
    rev2 = p_s["revision"].as_u64().ok_or("rev")?;
    let p_s_id = p_s["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    for (idx, pid) in [&p_r_id, &p_s_id].into_iter().enumerate() {
        rev2 = record_iso_review(
            &attack_root2,
            ws2.path(),
            &ReviewParams {
                target_id: pid,
                kind: "proposal",
                reviewer_id: "rp",
                subagent_id: &format!("sp-{idx}"),
                art_name: &format!("pr-{idx}"),
                openness: None,
                classification: None,
                req_id: &format!("rvp-{idx}"),
            },
            rev2,
        )?;
    }
    let nr = run2("admit", Some(&p_r_id), json!({}), rev2, "adm-r")?;
    rev2 = nr["revision"].as_u64().ok_or("rev")?;
    let nr_id = nr["result"]["node_id"].as_str().ok_or("nid")?.to_string();
    let ns = run2("admit", Some(&p_s_id), json!({}), rev2, "adm-s")?;
    rev2 = ns["revision"].as_u64().ok_or("rev")?;
    let ns_id = ns["result"]["node_id"].as_str().ok_or("nid")?.to_string();

    rev2 = run2(
        "begin",
        Some(&nr_id),
        json!({"move": 1, "author_id": "author-1"}),
        rev2,
        "b-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_r, ft_r) = write_step_evidence_for_outcome(
        &attack_root2,
        "n-root",
        "step-1",
        "lean",
        "reduction",
        Some(&claim_root2),
        &verifier2_dir,
    )?;
    let ck_r = run2(
        "checkpoint",
        Some(&nr_id),
        json!({
            "kind": "reduction",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000001",
            "route_id": "route-000001",
            "claim": claim_root2,
            "formal_target": ft_r,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_r]
        }),
        rev2,
        "ck-r",
    )?;
    rev2 = ck_r["revision"].as_u64().ok_or("rev")?;
    let ck_r_id = ck_r["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev2 = run2(
        "retreat",
        Some(&nr_id),
        json!({"criterion_id":"switch methods","reason": "sub"}),
        rev2,
        "ret-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_s, ft_s) = write_step_evidence(
        &attack_root2,
        "n-sub",
        "step-1",
        "lean",
        Some(&claim_sub2),
        &verifier2_dir,
    )?;
    let ck_s = run2(
        "checkpoint",
        Some(&ns_id),
        json!({
            "kind": "proof",
            "standard": "lean-kernel",
            "obligation_id": "obligation-000002",
            "claim": claim_sub2,
            "formal_target": ft_s,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_s]
        }),
        rev2,
        "ck-s",
    )?;
    rev2 = ck_s["revision"].as_u64().ok_or("rev")?;
    let ck_s_id = ck_s["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    for (idx, cid) in [&ck_r_id, &ck_s_id].into_iter().enumerate() {
        rev2 = record_iso_review(
            &attack_root2,
            ws2.path(),
            &ReviewParams {
                target_id: cid,
                kind: "result",
                reviewer_id: "rr",
                subagent_id: &format!("sr-{idx}"),
                art_name: &format!("cr-{idx}"),
                openness: Some("supported_open"),
                classification: None,
                req_id: &format!("rvr-{idx}"),
            },
            rev2,
        )?;
    }
    let acc_r = run2(
        "accept",
        Some(&ck_r_id),
        json!({
            "outcome": "reduction",
            "route_id": "route-000001",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        rev2,
        "acc-r",
    )?;
    rev2 = acc_r["revision"].as_u64().ok_or("rev")?;
    let acc_r_id = acc_r["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    let acc_s = run2(
        "accept",
        Some(&ck_s_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        rev2,
        "acc-s",
    )?;
    rev2 = acc_s["revision"].as_u64().ok_or("rev")?;
    let acc_s_id = acc_s["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev2 = record_iso_review(
        &attack_root2,
        ws2.path(),
        &ReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "ro",
            subagent_id: "so-2",
            art_name: "obj-2",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rv-obj2",
        },
        rev2,
    )?;
    let comp2 = run2(
        "complete",
        None,
        json!({"outcome": "proof", "acceptance_ids": [acc_s_id, acc_r_id], "deliverables": ["proof.tex"]}),
        rev2,
        "comp2",
    )?;
    rev2 = comp2["revision"].as_u64().ok_or("rev")?;
    assert_eq!(comp2["result"]["proof_status"], json!("proved"));

    // Now record an approving route_review replacing route-000001's active authorization!
    rev2 = record_iso_review(
        &attack_root2,
        ws2.path(),
        &ReviewParams {
            target_id: "route-000001",
            kind: "result",
            reviewer_id: "r-replace",
            subagent_id: "s-replace",
            art_name: "rt-replace",
            openness: Some("supported_open"),
            classification: Some("analytical"),
            req_id: "rv-rt-replace",
        },
        rev2,
    )?;
    let _ = rev2;
    let st_after = execute_search_command(
        &attack_root2,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws2.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        st_after["proof_status"],
        json!("invalidated"),
        "replacing route authorization via approving route_review must invalidate active closure: {st_after}"
    );
    Ok(())
}

// =========================================================================
// 6. P1-3: Proposal-only isolated node alongside clean acceptance refused by
//    deliver-attempt; live step evidence drift on genuine 0.95.0 v1 acceptance
//    refused on new delivery.
// =========================================================================
#[test]
fn round5_p1_3_proposal_only_isolated_node_and_historical_v1_live_evidence_drift() -> TestResult {
    // Part A: Clean workspace-attested root acceptance + proposal-only isolated side node -> deliver-attempt refuses!
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let mut prob_rev = init_problem_with_openai_route(ws.path(), None)?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-root", "reviewed");
    let claim_root = contract["original_claim"].clone();
    let claim_side = build_claim("Side proposal S(n).", "side_s", "reviewed");
    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        let store = ResearchStore::open(ws.path(), false)?;
        let resolver = WorkspaceAttestationResolver::new(&store);
        execute_search_command_with_resolver_in_verifier_dir(
            &attack_root,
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
    let p_root = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None, None),
        rev,
        "p-root",
    )?;
    rev = p_root["revision"].as_u64().ok_or("rev")?;
    let p_root_id = p_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    rev = record_ws_attested_review(
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &p_root_id,
            kind: "proposal",
            reviewer_id: "rp1",
            subagent_id: "s1",
            art_name: "p1",
            openness: None,
            classification: None,
            req_id: "rvp1",
        },
        rev,
    )?;
    let n_root = run("admit", Some(&p_root_id), json!({}), rev, "adm-r")?;
    rev = n_root["revision"].as_u64().ok_or("rev")?;
    let n_root_id = n_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&n_root_id),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev, _) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck = run(
        "checkpoint",
        Some(&n_root_id),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev]
        }),
        rev,
        "ck-r",
    )?;
    rev = ck["revision"].as_u64().ok_or("rev")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &ReviewParams {
            target_id: &ck_id,
            kind: "result",
            reviewer_id: "rr1",
            subagent_id: "s2",
            art_name: "r1",
            openness: Some("supported_open"),
            classification: None,
            req_id: "rvr1",
        },
        rev,
    )?;
    let acc = run(
        "accept",
        Some(&ck_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        rev,
        "acc-r",
    )?;
    rev = acc["revision"].as_u64().ok_or("rev")?;
    let _acc_id = acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    // Admit a proposal-only side node via isolated-same-family review (NO checkpoint, NO acceptance!).
    let p_side = run(
        "propose",
        None,
        build_proposal("analytic", "n-side", claim_side, None, None, None),
        rev,
        "p-side",
    )?;
    rev = p_side["revision"].as_u64().ok_or("rev")?;
    let p_side_id = p_side["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &ReviewParams {
            target_id: &p_side_id,
            kind: "proposal",
            reviewer_id: "r-iso-side",
            subagent_id: "s-iso-side",
            art_name: "iso-side",
            openness: None,
            classification: None,
            req_id: "rv-iso-side",
        },
        rev,
    )?;
    rev = run("admit", Some(&p_side_id), json!({}), rev, "adm-side")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let del_att = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev,
        "del-att-iso-prop",
    );
    assert!(
        del_att.err().is_some_and(|e| e
            .to_string()
            .contains("isolated_same_family_delivery_unsupported")),
        "deliver-attempt must refuse proposal-only isolated node alongside clean acceptance"
    );

    // Part B: Genuine 0.95.0 v1 tree with tampered live step evidence on disk -> new deliver-attempt MUST refuse!
    let fixture: Value = serde_json::from_str(GOLDEN_V0950_FIXTURE)?;
    let td = tempdir()?;
    let ws1 = fs::canonicalize(td.path())?.join("ws1");
    let att1 = fs::canonicalize(td.path())?.join("att1");
    fs::create_dir_all(ws1.join(".exactory"))?;
    fs::create_dir_all(att1.join(".search"))?;
    fs::write(
        ws1.join(".exactory/store-v2.json"),
        serde_json::to_string_pretty(&fixture["problem_store_v2_before_deliver"])?,
    )?;
    if let Some(cas) = fixture["problem_cas_artifacts"].as_object() {
        for (rel, body) in cas {
            let p = ws1.join(rel);
            if let Some(par) = p.parent() {
                fs::create_dir_all(par)?;
            }
            fs::write(&p, body.as_str().ok_or("cas")?)?;
        }
    }
    let step_dir = att1.join("root-v1/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("inspection.log"),
        fixture["step_evidence_log_utf8"].as_str().ok_or("log")?,
    )?;
    // Tamper live result.json on disk!
    fs::write(step_dir.join("result.json"), br#"{"tampered":true}"#)?;
    fs::write(
        att1.join(".search/tree.json"),
        serde_json::to_vec_pretty(&fixture["tree_before_deliver"])?,
    )?;
    let store1 = ResearchStore::open(&ws1, false)?;
    let resolver1 = WorkspaceAttestationResolver::new(&store1);
    let tree_rev = fixture["tree_before_deliver"]["events"]
        .as_array()
        .ok_or("events")?
        .len() as u64;
    let v1_drift = execute_search_command_with_resolver(
        &att1,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws1.to_string_lossy()}),
            workspace_root: Some(&ws1),
            expected_revision: Some(tree_rev),
            request_id: Some("v1-del-drift"),
            is_check: false,
        },
        Some(&resolver1),
    );
    assert!(
        v1_drift.is_err(),
        "new deliver-attempt on historical v1 acceptance must fail closed on live evidence drift"
    );
    Ok(())
}

// =========================================================================
// 7. P1-4 & P1-5: Empty journal, non-init first event, duplicate init,
//    tampered stored payload.result, missing/mismatched v2 reviewed_packet_sha256,
//    and tampered historical isolated review digest all fail closed.
// =========================================================================
#[test]
fn round5_p1_4_p1_5_journal_structure_tampered_retry_result_and_historical_packet_digests()
-> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-root", "reviewed");
    let claim_root = contract["original_claim"].clone();
    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command(
            &attack_root,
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
    let mut rev = run("init", None, contract.clone(), 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let p1 = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root, None, None, None),
        rev,
        "p1",
    )?;
    rev = p1["revision"].as_u64().ok_or("rev")?;
    let pid = p1["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_iso_review(
        &attack_root,
        ws.path(),
        &ReviewParams {
            target_id: &pid,
            kind: "proposal",
            reviewer_id: "r1",
            subagent_id: "s1",
            art_name: "p1",
            openness: None,
            classification: None,
            req_id: "rv1",
        },
        rev,
    )?;

    let tree_path = attack_root.join(".search/tree.json");
    let clean = fs::read(&tree_path)?;
    let status_with = |mutated: &Value| -> Result<Value, String> {
        let _ = write_atomic_bytes(
            &tree_path,
            &serde_json::to_vec_pretty(mutated).unwrap_or_default(),
            false,
        );
        let res = execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        );
        let _ = write_atomic_bytes(&tree_path, &clean, false);
        res.map_err(|e| e.to_string())
    };

    // (a) Empty events array rejected.
    let mut empty_doc: Value = serde_json::from_slice(&clean)?;
    empty_doc["events"] = json!([]);
    assert!(
        status_with(&empty_doc)
            .err()
            .is_some_and(|e| e.contains("tree_journal_empty"))
    );

    // (b) Non-init first event rejected.
    let mut non_init: Value = serde_json::from_slice(&clean)?;
    non_init["events"].as_array_mut().ok_or("ev")?.remove(0);
    for (idx, ev) in non_init["events"]
        .as_array_mut()
        .ok_or("ev")?
        .iter_mut()
        .enumerate()
    {
        ev["sequence"] = json!((idx + 1) as u64);
    }
    assert!(
        status_with(&non_init)
            .err()
            .is_some_and(|e| e.contains("tree_journal_init_missing"))
    );

    // (c) Duplicate init event rejected.
    let mut dup_init: Value = serde_json::from_slice(&clean)?;
    let mut second_init = dup_init["events"][0].clone();
    second_init["sequence"] = json!(4);
    second_init["request_id"] = json!("init-2");
    dup_init["events"]
        .as_array_mut()
        .ok_or("ev")?
        .push(second_init);
    assert!(
        status_with(&dup_init)
            .err()
            .is_some_and(|e| e.contains("tree_journal_duplicate_init"))
    );

    // (d) Tampered stored payload.result on committed request_id rejected on BOTH replay AND idempotent retry!
    let mut bad_res: Value = serde_json::from_slice(&clean)?;
    bad_res["events"][1]["payload"]["result"]["proposal_id"] = json!("proposal-999999");
    assert!(
        status_with(&bad_res)
            .err()
            .is_some_and(|e| e.contains("tree_event_result_mismatch"))
    );
    write_atomic_bytes(&tree_path, &serde_json::to_vec_pretty(&bad_res)?, false)?;
    let retry_bad = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-root",
            contract["original_claim"].clone(),
            None,
            None,
            None,
        ),
        1,
        "p1",
    );
    write_atomic_bytes(&tree_path, &clean, false)?;
    assert!(
        retry_bad
            .err()
            .is_some_and(|e| e.to_string().contains("tree_event_result_mismatch")),
        "idempotent retry must reject tampered stored payload.result"
    );

    // (e) Missing or mismatched v2 reviewed_packet_sha256 fails closed during replay!
    let mut no_rpkt: Value = serde_json::from_slice(&clean)?;
    no_rpkt["events"][2]["payload"]["admission"]
        .as_object_mut()
        .ok_or("adm")?
        .remove("reviewed_packet_sha256");
    assert!(
        status_with(&no_rpkt)
            .err()
            .is_some_and(|e| e.contains("review_packet_digest_missing"))
    );
    let mut wrong_rpkt: Value = serde_json::from_slice(&clean)?;
    wrong_rpkt["events"][2]["payload"]["admission"]["reviewed_packet_sha256"] =
        json!("f".repeat(64));
    assert!(
        status_with(&wrong_rpkt)
            .err()
            .is_some_and(|e| e.contains("review_packet_digest_mismatch"))
    );

    // (f) Tampered isolated review blind_packet_sha256 caught against replay-reconstructed historical packet!
    let mut bad_iso_pkt: Value = serde_json::from_slice(&clean)?;
    bad_iso_pkt["events"][2]["payload"]["spec"]["reviewer"]["isolated_subagent"]["blind_packet_sha256"] =
        json!("e".repeat(64));
    bad_iso_pkt["events"][2]["payload"]["spec_digest"] = json!(compute_canonical_digest(
        &bad_iso_pkt["events"][2]["payload"]["spec"]
    )?);
    write_atomic_bytes(&tree_path, &serde_json::to_vec_pretty(&bad_iso_pkt)?, false)?;
    let audit_iso = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    write_atomic_bytes(&tree_path, &clean, false)?;
    assert_eq!(
        audit_iso["ok"],
        json!(false),
        "tampered historical isolated review packet digest must fail audit: {audit_iso}"
    );
    Ok(())
}

// =========================================================================
// 8. P1-6: Complete unit enumeration, unit.json semantic check, symlink
//    confinement, solved-in-literature incompatibility, missing v2
//    finish_receipt_sha256, and unfinished descendant during reconcile.
// =========================================================================
#[test]
fn round5_p1_6_complete_unit_enumeration_semantics_symlinks_literature_and_descendant_reconcile()
-> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-parent", "reviewed");
    let claim_p = contract["original_claim"].clone();
    let claim_c = build_claim("Child subcase C(n).", "child_c", "reviewed");
    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command(
            &attack_root,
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
    let pp = run(
        "propose",
        None,
        build_proposal("analytic", "n-parent", claim_p, None, None, None),
        rev,
        "pp",
    )?;
    rev = pp["revision"].as_u64().ok_or("rev")?;
    let pp_id = pp["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &ReviewParams {
            target_id: &pp_id,
            kind: "proposal",
            reviewer_id: "r1",
            subagent_id: "s1",
            art_name: "p1",
            openness: None,
            classification: None,
            req_id: "rv1",
        },
        rev,
    )?;
    let adm_p = run("admit", Some(&pp_id), json!({}), rev, "ap")?;
    rev = adm_p["revision"].as_u64().ok_or("rev")?;
    let p_nid = adm_p["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    let pc = run(
        "propose",
        None,
        build_proposal("analytic", "n-child", claim_c, Some(&p_nid), None, None),
        rev,
        "pc",
    )?;
    rev = pc["revision"].as_u64().ok_or("rev")?;
    let pc_id = pc["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &ReviewParams {
            target_id: &pc_id,
            kind: "proposal",
            reviewer_id: "r2",
            subagent_id: "s2",
            art_name: "p2",
            openness: None,
            classification: None,
            req_id: "rv2",
        },
        rev,
    )?;
    rev = run("admit", Some(&pc_id), json!({}), rev, "ac")?["revision"]
        .as_u64()
        .ok_or("rev")?;

    setup_valid_native_unit(&attack_root, "n-parent", 1)?;
    setup_valid_native_unit(&attack_root, "n-child", 1)?;
    setup_valid_native_unit(&attack_root, "n-child", 2)?;
    let child_fin = attack_root.join("n-child/units/FINISHED.json");

    // (a) Omitted existing unit 2 (FINISHED.json lists only [1]) rejected everywhere.
    write_atomic_bytes(
        &child_fin,
        &serde_json::to_vec(&json!({"outcome": "cashed-out", "units": [1]}))?,
        false,
    )?;
    assert!(compute_attack_status(&attack_root, "n-child").is_err());
    assert!(finish_attack(&attack_root, "n-parent").is_err());
    assert!(run("reconcile", None, json!({}), rev, "rec-omit").is_err());

    // (b) solved-in-literature with existing unit dirs rejected everywhere.
    write_atomic_bytes(
        &child_fin,
        &serde_json::to_vec(&json!({"outcome": "solved-in-literature", "units": []}))?,
        false,
    )?;
    assert!(compute_attack_status(&attack_root, "n-child").is_err());
    assert!(run("reconcile", None, json!({}), rev, "rec-lit").is_err());

    // (c) Invalid unit.json semantics with matching check-unit.json digest rejected!
    fs::remove_dir_all(attack_root.join("n-child/units/2"))?;
    let bad_u1 = br#"{"kind":"lemma","statement":"missing required form/moves"}"#;
    fs::write(attack_root.join("n-child/units/1/unit.json"), bad_u1)?;
    let chk_u1_path = attack_root.join("n-child/units/1/check-unit.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&chk_u1_path, fs::Permissions::from_mode(0o644))?;
    }
    fs::write(
        &chk_u1_path,
        serde_json::to_vec(&json!({"unit_sha256": compute_sha256_hex(bad_u1)}))?,
    )?;
    write_atomic_bytes(
        &child_fin,
        &serde_json::to_vec(&json!({"outcome": "cashed-out", "units": [1]}))?,
        false,
    )?;
    assert!(compute_attack_status(&attack_root, "n-child").is_err());
    assert!(run("reconcile", None, json!({}), rev, "rec-sem").is_err());

    // (d) Symlinked unit directory rejected (Unix).
    #[cfg(unix)]
    {
        let ext_dir = tempdir()?;
        fs::remove_dir_all(attack_root.join("n-child/units/1"))?;
        std::os::unix::fs::symlink(ext_dir.path(), attack_root.join("n-child/units/1"))?;
        assert!(compute_attack_status(&attack_root, "n-child").is_err());
        assert!(run("reconcile", None, json!({}), rev, "rec-sym").is_err());
        fs::remove_file(attack_root.join("n-child/units/1"))?;
    }

    // (e) Reconciling parent with FINISHED.json while child is unfinished MUST be rejected!
    fs::remove_file(&child_fin)?;
    setup_valid_native_unit(&attack_root, "n-child", 1)?;
    write_atomic_bytes(
        &attack_root.join("n-parent/units/FINISHED.json"),
        &serde_json::to_vec(&json!({"outcome": "cashed-out", "units": [1]}))?,
        false,
    )?;
    assert!(
        run("reconcile", None, json!({}), rev, "rec-unfin-desc").is_err(),
        "reconcile must refuse parent FINISHED.json while descendant n-child is unfinished"
    );

    // (f) Legitimately finish child then reconcile both, then strip finish_receipt_sha256 on v2 node -> audit fails!
    let _ = finish_attack(&attack_root, "n-child")?;
    let rec_ok = run("reconcile", None, json!({}), rev, "rec-ok")?;
    let _ = rec_ok["revision"].as_u64().ok_or("rev")?;
    let tree_path = attack_root.join(".search/tree.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    if let Some(last) = doc["events"].as_array_mut().and_then(|a| a.last_mut())
        && let Some(fns) = last["payload"]["admission"]["finished_nodes"].as_array_mut()
    {
        for entry in fns {
            if let Some(obj) = entry.as_object_mut() {
                obj.remove("finish_receipt_sha256");
            }
        }
    }
    write_atomic_bytes(&tree_path, &serde_json::to_vec_pretty(&doc)?, false)?;
    let audit_missing = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        audit_missing["ok"],
        json!(false),
        "v2 finished node missing finish_receipt_sha256 must fail audit: {audit_missing}"
    );
    Ok(())
}

// =========================================================================
// 9. P1-7, P1-10, P2-1: Typed admission rejects empty argv / non-hex plan_digest;
//    explicit null seed rejects non-null bind seed; admitted inputs reject
//    missing/substituted/extra inputs; deleted script (and nested namesake)
//    replays idempotently; metric_output colliding with implicit results/{stem}.json
//    rejected at bind.
// =========================================================================
#[tokio::test]
async fn round5_p1_7_p1_10_p2_1_typed_admission_null_seed_inputs_deleted_script_replay_and_metric_collision()
-> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "r5-exec", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::create_dir_all(ws.path().join("data"))?;
    fs::write(
        ws.path().join("experiment/code/run.py"),
        "import json\nprint(json.dumps({'metric': 3.5}))\n",
    )?;
    fs::write(ws.path().join("data/in1.txt"), b"input-v1")?;
    fs::write(ws.path().join("data/in2.txt"), b"input-v2")?;
    let in1_sha = compute_sha256_hex(b"input-v1");
    let rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;

    // P1-7 (a): Empty command.argv and non-hex plan_digest rejected at admission time!
    let bad_argv = record_execution_admission(
        ws.path(),
        json!({"id": "adm-empty-argv", "cycle_id": "c1", "command": {"argv": []}}),
        rev,
        "req-bad-argv",
    );
    assert!(
        bad_argv.is_err(),
        "empty command.argv must fail at admission"
    );
    let bad_pd = record_execution_admission(
        ws.path(),
        json!({"id": "adm-bad-pd", "cycle_id": "c1", "plan_digest": "not-a-hex-digest"}),
        rev,
        "req-bad-pd",
    );
    assert!(
        bad_pd.is_err(),
        "non-hex plan_digest must fail at admission"
    );

    // P1-7 (b): Explicit null seed + admitted inputs enforced at bind time!
    let rev = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-strict",
            "cycle_id": "c1",
            "seed": Value::Null,
            "inputs": [{"path": "data/in1.txt", "sha256": in1_sha}]
        }),
        rev,
        "req-adm-strict",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Non-null seed rejected against explicit null seed.
    let seed_err = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-strict".into(),
            cycle_id: Some("c1".into()),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(7),
            inputs: vec!["data/in1.txt".into()],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-seed-bad",
        false,
    );
    assert!(
        seed_err
            .err()
            .is_some_and(|e| e.to_string().contains("seed_mismatch")),
        "non-null bind seed must fail against explicit null admission seed"
    );

    // Extra input rejected.
    let extra_in_err = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-strict".into(),
            cycle_id: Some("c1".into()),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            inputs: vec!["data/in1.txt".into(), "data/in2.txt".into()],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-extra-in",
        false,
    );
    assert!(
        extra_in_err
            .err()
            .is_some_and(|e| e.to_string().contains("input_mismatch")),
        "extra input must fail against admitted inputs"
    );

    // Substituted input content rejected.
    fs::write(ws.path().join("data/in1.txt"), b"substituted-bytes")?;
    let sub_in_err = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-strict".into(),
            cycle_id: Some("c1".into()),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            inputs: vec!["data/in1.txt".into()],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-sub-in",
        false,
    );
    assert!(
        sub_in_err
            .err()
            .is_some_and(|e| e.to_string().contains("input_digest_mismatch")),
        "substituted input digest must fail against admitted inputs"
    );
    fs::write(ws.path().join("data/in1.txt"), b"input-v1")?;

    // P2-1: Explicit metric_output colliding by directory prefix with implicit results/run.json rejected at bind!
    let metric_col = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-strict".into(),
            cycle_id: Some("c1".into()),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            inputs: vec!["data/in1.txt".into()],
            declared_outputs: None,
            outputs: None,
            metric_output: Some("results/run.json/sub.json".into()),
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-metric-col",
        false,
    );
    assert!(
        metric_col.is_err(),
        "metric_output prefix-colliding with implicit results/run.json must be rejected at bind"
    );

    // Valid bind + run, then DELETE script and add nested namesake -> idempotent replay MUST succeed (P1-10)!
    let bind_ok = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-strict".into(),
            cycle_id: Some("c1".into()),
            script: "experiment/code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            inputs: vec!["data/in1.txt".into()],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-ok",
        false,
    )?;
    let rev = bind_ok["revision"].as_u64().ok_or("rev")?;
    let run1 = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-strict".into(),
            script: "experiment/code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev),
            request_id: "req-run-p110".into(),
        },
    )
    .await?;
    assert_eq!(run1["status"], json!("completed"));

    // Delete original script AND create a nested namesake under experiment/experiment/code/run.py!
    fs::remove_file(ws.path().join("experiment/code/run.py"))?;
    fs::create_dir_all(ws.path().join("experiment/experiment/code"))?;
    fs::write(
        ws.path().join("experiment/experiment/code/run.py"),
        "import json\nprint(json.dumps({'metric': 999.0}))\n",
    )?;
    let replay = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-strict".into(),
            script: "experiment/code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev),
            request_id: "req-run-p110".into(),
        },
    )
    .await?;
    assert_eq!(
        replay["metric"],
        json!(3.5),
        "completed run must replay idempotently after script deletion and nested namesake creation: {replay}"
    );
    Ok(())
}

// =========================================================================
// 10. P1-8 & P2-4: Empty assessment result, pending disposition, and cited
//     failed execution (resolved via execution -> execution_observation)
//     rejected for validated checkpoints & gate readiness; unresolved
//     status="pending" checkpoint with assessment_id=null allowed without
//     readiness credit.
// =========================================================================
#[test]
fn round5_p1_8_p2_4_positive_assessment_allowlist_cited_execution_failure_and_pending_checkpoint()
-> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "r5-research", None)?;
    let store = ResearchStore::open(ws.path(), false)?;
    let artifacts = store.build_artifact_store();
    let art_ref = artifacts.put_bytes(b"evidence", "text/plain")?;
    let rev = store.load_snapshot()?.revision;
    let rev = record_cycle(
        ws.path(),
        json!({"id": "c1", "hypothesis": "Measure scaling under bounded variance"}),
        rev,
        "req-c1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Seed a FAILED execution ("exec-fail-1") whose observation lives under admission "adm-fail-1".
    let rev = store.mutate("test.seed_failed_exec", json!({}), rev, "req-fe", |tx| {
        tx.put_record(
            "execution",
            "exec-fail-1",
            json!({
                "id": "exec-fail-1",
                "admission_id": "adm-fail-1",
                "cycle_id": "c1",
                "status": "completed"
            }),
        )?;
        tx.put_record(
            "execution_observation",
            "adm-fail-1",
            json!({
                "id": "adm-fail-1",
                "admission_id": "adm-fail-1",
                "execution_id": "exec-fail-1",
                "cycle_id": "c1",
                "summary": {"ok": false, "exit_code": 1}
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Record 3 non-positive assessments: empty result {}, disposition "pending", and failed cited execution.
    let rev = record_cycle_assessment(
        ws.path(),
        json!({
            "id": "asmt-empty",
            "cycle_id": "c1",
            "disposition": "supported",
            "result": {}
        }),
        rev,
        "req-a-empty",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rev = record_cycle_assessment(
        ws.path(),
        json!({
            "id": "asmt-pending",
            "cycle_id": "c1",
            "disposition": "pending",
            "result": {"summary": "still running"}
        }),
        rev,
        "req-a-pend",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rev = record_cycle_assessment(
        ws.path(),
        json!({
            "id": "asmt-failed-exec",
            "cycle_id": "c1",
            "disposition": "supported",
            "execution_ids": ["exec-fail-1"],
            "result": {"summary": "claims success despite failed execution"}
        }),
        rev,
        "req-a-fexec",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    for (asmt_id, label) in [
        ("asmt-empty", "empty result {}"),
        ("asmt-pending", "disposition=pending"),
        ("asmt-failed-exec", "cited failed execution_ids"),
    ] {
        let err = record_checkpoint(
            ws.path(),
            json!({
                "id": format!("ck-{asmt_id}"),
                "cycle_id": "c1",
                "status": "validated",
                "assessment_id": asmt_id,
                "evidence_artifacts": [art_ref]
            }),
            rev,
            &format!("req-ck-{asmt_id}"),
        );
        assert!(
            err.is_err(),
            "validated checkpoint citing {label} must be refused"
        );
    }

    // P2-4: Unresolved pending checkpoint with assessment_id=null succeeds WITHOUT granting readiness credit!
    let ck_pend = record_checkpoint(
        ws.path(),
        json!({
            "id": "ck-pending-1",
            "cycle_id": "c1",
            "status": "pending",
            "assessment_id": Value::Null
        }),
        rev,
        "req-ck-pend",
    )?;
    assert_eq!(ck_pend["result"]["id"], json!("ck-pending-1"));
    let gate = evaluate_research_gate(ws.path(), "readiness")?;
    assert_eq!(
        gate["ready"],
        json!(false),
        "unresolved pending checkpoint must grant zero readiness credit: {gate}"
    );
    Ok(())
}

// =========================================================================
// 11. P1-9, P2-2, P2-3: Trusted plugin root required for attack.py; real
//     multicall env probe clears EXACTORY_INVOKED_AS and refuses overwriting
//     healthy unrecognized binaries; cross-tree focus retry never clobbers
//     later focus in tree B.
// =========================================================================
#[tokio::test]
async fn round5_p1_9_p2_2_p2_3_trusted_plugin_root_multicall_probe_and_cross_tree_focus_retry()
-> TestResult {
    // P1-9: Arbitrary bin/attack.py and forged plugin manifest outside trusted root are DENIED;
    // trusted plugin root skills/math-solver/scripts/attack.py and bin/attack.py are ALLOWED.
    let td = tempdir()?;
    let ws_gate = td.path().join("workspace");
    let attack_root = ws_gate.join("attack");
    seed_study_blobs(&attack_root)?;
    fs::create_dir_all(&ws_gate)?;
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("n-gate", "reviewed"),
            workspace_root: Some(&ws_gate),
            expected_revision: Some(0),
            request_id: Some("gate-init"),
            is_check: false,
        },
    )?;

    let fake_bin = td.path().join("bin/attack.py");
    fs::create_dir_all(fake_bin.parent().ok_or("parent")?)?;
    fs::write(&fake_bin, b"print('fake bin')\n")?;
    assert!(matches!(
        evaluate_attack_files_gate(
            &attack_root,
            &ToolAction::RunCommand {
                command: format!("python3 {} status", fake_bin.display())
            }
        ),
        GateDecision::Deny { .. }
    ));

    let trusted_root = td.path().join("trusted-plugin");
    fs::create_dir_all(trusted_root.join(".claude-plugin"))?;
    fs::write(
        trusted_root.join(".claude-plugin/plugin.json"),
        br#"{"name":"exactory","version":"0.95.1"}"#,
    )?;
    for rel in ["skills/math-solver/scripts/attack.py", "bin/attack.py"] {
        let p = trusted_root.join(rel);
        fs::create_dir_all(p.parent().ok_or("parent")?)?;
        fs::write(&p, b"print('official')\n")?;
        assert!(
            matches!(
                evaluate_attack_files_gate(
                    &attack_root,
                    &ToolAction::RunCommand {
                        command: format!("python3 {} status", p.display())
                    }
                ),
                GateDecision::Deny { .. }
            ),
            "{rel} outside established trusted plugin root must be DENIED"
        );
        assert!(
            matches!(
                evaluate_attack_files_gate_with_plugin_root(
                    &attack_root,
                    &ToolAction::RunCommand {
                        command: format!("python3 {} status", p.display())
                    },
                    Some(&trusted_root)
                ),
                GateDecision::Allow
            ),
            "{rel} inside established trusted plugin root must be ALLOWED"
        );
    }

    // P2-2: Real multicall stub + healthy unrecognized executable under run_plugin_startup_sync.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/exactory--v0.95.1/SHA256SUMS"))
            .respond_with(ResponseTemplate::new(404))
            .expect(0)
            .mount(&server)
            .await;
        let endpoints = UpdateEndpoints::with_custom_bases(
            &server.uri(),
            &server.uri(),
            vec!["127.0.0.1".into(), "localhost".into()],
            false,
        )?;
        let now = 2_000_000i64;

        let sync_td = tempdir()?;
        let state_dir = sync_td.path().join("state");
        let plugin_root = sync_td.path().join("plugin");
        let current_exe = sync_td.path().join("old/exactory");
        let native_path = plugin_root.join("bin/exactory-native");
        fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
        fs::create_dir_all(plugin_root.join("bin"))?;
        fs::create_dir_all(sync_td.path().join("old"))?;
        fs::write(
            plugin_root.join(".claude-plugin/plugin.json"),
            r#"{"name":"exactory","version":"0.95.1"}"#,
        )?;
        fs::write(&current_exe, b"old")?;

        // Multicall-aware stub: emits `exactory-math 0.96.0` (verifies multicall parser AND clears EXACTORY_INVOKED_AS).
        let multicall_script = "#!/bin/sh\nif [ -n \"$EXACTORY_INVOKED_AS\" ]; then echo \"LEAKED_ENV\"; else echo \"exactory-math 0.96.0\"; fi\n";
        fs::write(&native_path, multicall_script)?;
        fs::set_permissions(&native_path, fs::Permissions::from_mode(0o755))?;

        let outcome_newer = run_plugin_startup_sync(
            &PluginStartupSyncOptions {
                state_dir: &state_dir,
                current_version: "0.95.0",
                current_exe: &current_exe,
                plugin_root: &plugin_root,
                path_env: None,
                effective_mode: UpdateMode::Auto,
                endpoints: &endpoints,
                now_unix: now,
                quiet_diagnostics: true,
                is_machine_readable: true,
                is_stdin_tty: false,
                is_stderr_tty: false,
                checksum_timeout: Duration::from_secs(5),
                archive_timeout: Duration::from_secs(5),
            },
            |_| false,
        )
        .await;
        assert!(
            matches!(
                outcome_newer,
                PluginStartupSyncOutcome::TargetAlreadyCurrentOrNewer { .. }
            ),
            "newer multicall binary must not be downgraded: {outcome_newer:?}"
        );

        // Healthy executable outputting an unrecognized version string must NOT be overwritten!
        let sync_td2 = tempdir()?;
        let state_dir2 = sync_td2.path().join("state");
        let plugin_root2 = sync_td2.path().join("plugin");
        let current_exe2 = sync_td2.path().join("old/exactory");
        let native_path2 = plugin_root2.join("bin/exactory-native");
        fs::create_dir_all(plugin_root2.join(".claude-plugin"))?;
        fs::create_dir_all(plugin_root2.join("bin"))?;
        fs::create_dir_all(sync_td2.path().join("old"))?;
        fs::write(
            plugin_root2.join(".claude-plugin/plugin.json"),
            r#"{"name":"exactory","version":"0.95.1"}"#,
        )?;
        fs::write(&current_exe2, b"old")?;
        let unrec_body = "#!/bin/sh\necho \"custom-unrelated-tool 1.0.0\"\n";
        fs::write(&native_path2, unrec_body)?;
        fs::set_permissions(&native_path2, fs::Permissions::from_mode(0o755))?;
        let outcome_unrec = run_plugin_startup_sync(
            &PluginStartupSyncOptions {
                state_dir: &state_dir2,
                current_version: "0.95.0",
                current_exe: &current_exe2,
                plugin_root: &plugin_root2,
                path_env: None,
                effective_mode: UpdateMode::Auto,
                endpoints: &endpoints,
                now_unix: now + 100,
                quiet_diagnostics: true,
                is_machine_readable: true,
                is_stdin_tty: false,
                is_stderr_tty: false,
                checksum_timeout: Duration::from_secs(5),
                archive_timeout: Duration::from_secs(5),
            },
            |_| false,
        )
        .await;
        assert!(
            matches!(outcome_unrec, PluginStartupSyncOutcome::Failed { .. }),
            "healthy unrecognized executable must refuse overwrite with Failed: {outcome_unrec:?}"
        );
        assert_eq!(
            fs::read_to_string(&native_path2)?,
            unrec_body,
            "healthy unrecognized executable must remain untouched on disk"
        );
    }

    // P2-3: Two attack roots A and B sharing one workspace session -> focus A, focus B, retry focus A
    // leaves math-search.json session pointing at B!
    let ws = tempdir()?;
    let tree_a = ws.path().join("attack-a");
    seed_study_blobs(&tree_a)?;
    let tree_b = ws.path().join("attack-b");
    seed_study_blobs(&tree_b)?;
    let rev_a = execute_search_command(
        &tree_a,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("root-a", "reviewed"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("init-a"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rev_b = execute_search_command(
        &tree_b,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("root-b", "reviewed"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("init-b"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = execute_search_command(
        &tree_a,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:shared", "focus_request_id": "fa"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev_a),
            request_id: Some("foc-a"),
            is_check: false,
        },
    )?;
    let _ = execute_search_command(
        &tree_b,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:shared", "focus_request_id": "fb"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev_b),
            request_id: Some("foc-b"),
            is_check: false,
        },
    )?;
    // Idempotently retry focus on tree A -> MUST NOT overwrite tree B in shared session registry!
    let _ = execute_search_command(
        &tree_a,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:shared", "focus_request_id": "fa"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev_a),
            request_id: Some("foc-a"),
            is_check: false,
        },
    )?;
    let reg: Value =
        serde_json::from_slice(&fs::read(ws.path().join(".exactory/math-search.json"))?)?;
    let canon_b = fs::canonicalize(&tree_b)?.to_string_lossy().into_owned();
    assert_eq!(
        reg["sessions"]["antigravity:shared"]["target"]["root"]["path"].as_str(),
        Some(canon_b.as_str()),
        "idempotent retry of focus A must never overwrite later focus B: {reg}"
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
