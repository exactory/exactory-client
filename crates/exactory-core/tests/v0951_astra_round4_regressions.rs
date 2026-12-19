#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;

use std::time::Duration;

use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, RunBindingRequest, RunExperimentOptions,
    bind_experiment_run_request, preview_reconcile_experiment_run, reconcile_experiment_run,
    record_cycle_plan, record_execution_admission, run_admitted_experiment,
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
    evaluate_research_gate, record_bundle_selection, record_checkpoint, record_cycle,
    record_cycle_assessment, record_publication_bundle,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_output_refusal, record_review_run,
    record_route_probe, register_review_route, set_review_budget,
};
use exactory_core::settings::UpdateMode;
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use exactory_core::update::{
    PluginStartupSyncOptions, PluginStartupSyncOutcome, UpdateEndpoints, load_update_state,
    run_plugin_startup_sync, save_update_state, should_sync_plugin_version,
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
            "scope": {"kind": "named", "name": "round4_regression"}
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
    if let (Some(r), Some(obj)) = (route, prop.as_object_mut()) {
        obj.insert("route".into(), r);
    }
    prop
}

fn build_verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "details": {}
    })
}

fn init_problem_with_openai_route(
    root: &Path,
    authoring_provenance: Option<Value>,
) -> Result<u64, Box<dyn Error>> {
    let mut rev = init_problem_workspace(
        root,
        json!({
            "slug": "round4-problem",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let mut stmt = json!({
        "id": "stmt-1",
        "title": "Round 4 regression statement",
        "area": "math.CO",
        "statement": "For every positive integer n >= 1, the stated combinatorial bound holds.",
        "resolution_criteria": "Provide a complete proof or an explicit counterexample for every integer n >= 1.",
        "neighbours": []
    });
    if let (Some(prov), Some(obj)) = (authoring_provenance, stmt.as_object_mut()) {
        obj.insert("authoring_provenance".into(), prov);
    }
    rev = record_problem_statement(root, stmt, rev, "req-stmt")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(root, Some(60), "round4", rev, "req-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = register_review_route(
        root,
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
    rev = record_route_probe(
        root,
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
        "req-pr",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(rev)
}

fn write_step_evidence(
    attack_root: &Path,
    slug: &str,
    step: &str,
    kind: &str,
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
    let formal_target = json!({
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": "∀ n : Nat, n ≥ 1 → n + 0 = n",
        "claim_statement": claim_statement,
        "assumption_ids": assumption_ids
    });
    let verify_kind = if kind == "lean" {
        fs::write(
            step_dir.join("lakefile.toml"),
            "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
        )?;
        fs::write(
            step_dir.join("Main.lean"),
            "theorem verified_prop : ∀ n : Nat, n ≥ 1 → n + 0 = n := by\n  intro n _\n  exact Nat.add_zero n\n",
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

struct IsoReviewParams<'a> {
    target_id: &'a str,
    kind: &'a str,
    reviewer_id: &'a str,
    subagent_id: &'a str,
    art_name: &'a str,
    openness: Option<&'a str>,
    req_id: &'a str,
}

fn record_iso_review(
    attack_root: &Path,
    ws_root: &Path,
    params: &IsoReviewParams<'_>,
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
    let rel = format!("reviews/{}.json", params.art_name);
    let full = ws_root.join(&rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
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
    let res = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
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
                        "artifact_path": rel,
                        "artifact_sha256": art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": findings
            }),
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
    params: &IsoReviewParams<'_>,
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
        .ok_or_else(|| format!("missing packet digest in {pkt}"))?
        .to_string();
    let objective_id = pkt
        .get("objective_id")
        .or_else(|| pkt.pointer("/packet/objective_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing objective_id in {pkt}"))?
        .to_string();
    let contract_digest = pkt
        .get("contract_digest")
        .or_else(|| pkt.pointer("/packet/contract_digest"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing contract_digest in {pkt}"))?
        .to_string();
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
    if let (Some(out), Some(obj)) = (params.openness, out_doc.as_object_mut()) {
        obj.insert("findings".into(), json!({"openness": {"outcome": out}}));
    }
    let out_bytes = serde_json::to_vec(&out_doc)?;
    let out_ref = ResearchStore::open(ws_root, false)?
        .build_artifact_store()
        .put_bytes(&out_bytes, "application/json")?;
    let assignment_role = if params.kind == "proposal" {
        "native_math"
    } else {
        "result"
    };
    let native_packet = pkt
        .get("packet")
        .cloned()
        .ok_or_else(|| format!("missing packet object in {pkt}"))?;
    let mut asg_ctx = json!({
        "objective_id": objective_id,
        "target_id": params.target_id,
        "contract_digest": contract_digest,
        "packet_sha256": pkt_sha,
        "native_packet": native_packet
    });
    if is_checkpoint && let Some(obj) = asg_ctx.as_object_mut() {
        obj.insert("checkpoint_sha256".into(), json!(pkt_sha));
    }
    *prob_rev = create_review_assignment(
        ws_root,
        json!({
            "id": asg_id,
            "route_id": "route-openai",
            "dossier_id": "stmt-1",
            "role": assignment_role,
            "reviewer_id": params.reviewer_id,
            "author_id": "author-1",
            "context": asg_ctx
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
    let res = execute_search_command_with_resolver(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": params.target_id,
                "kind": params.kind,
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": params.reviewer_id,
                    "attestation_id": format!("review-assignment:{asg_id}")
                },
                "findings": findings
            }),
            workspace_root: Some(ws_root),
            expected_revision: Some(search_rev),
            request_id: Some(params.req_id),
            is_check: false,
        },
        Some(&resolver),
    )?;
    Ok(res["revision"].as_u64().ok_or("rev")?)
}

type TreeMetadataSnapshot = BTreeMap<String, (Vec<u8>, u32)>;

fn snapshot_tree_metadata(root: &Path) -> Result<TreeMetadataSnapshot, Box<dyn Error>> {
    let mut map = BTreeMap::new();
    fn visit(
        base: &Path,
        dir: &Path,
        out: &mut TreeMetadataSnapshot,
    ) -> Result<(), Box<dyn Error>> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let p = entry.path();
            let rel = p.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
            let meta = fs::symlink_metadata(&p)?;
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode()
            };
            #[cfg(not(unix))]
            let mode = 0u32;
            if meta.is_dir() {
                out.insert(format!("dir:{rel}"), (Vec::new(), mode));
                visit(base, &p, out)?;
            } else if meta.is_file() {
                out.insert(format!("file:{rel}"), (fs::read(&p)?, mode));
            }
        }
        Ok(())
    }
    visit(root, root, &mut map)?;
    Ok(map)
}

fn setup_native_unit_ready(attack_root: &Path, slug: &str, unit_num: u64) -> TestResult {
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
                    "action": "establish unit",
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
// Regression 01 (P0-A): Launcher disappears while child stays alive ->
// reconciliation refuses relaunch; ambiguous spawned run requires explicit
// confirmation; non-NotFound I/O error on run_dir propagates.
// =========================================================================
#[test]
fn round4_reg01_p0_a_launcher_disappears_while_child_alive_blocks_relaunch() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "reg01-p0a", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::write(
        ws.path().join("experiment/code/run.py"),
        "import json\nprint(json.dumps({'metric': 1.0}))\n",
    )?;
    let rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    let bind = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-p0a".into(),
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
        "req-adm-p0a",
        false,
    )?;
    let rev = bind["revision"].as_u64().ok_or("rev")?;
    let binding_digest = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .get_record("execution_binding", "adm-p0a")
        .and_then(|r| r.get("binding_digest"))
        .and_then(Value::as_str)
        .ok_or("binding_digest")?
        .to_string();

    // Spawn a real live child subprocess whose PID we record in spawn.json.
    let mut child = Command::new("python3")
        .arg("-c")
        .arg("import time; time.sleep(60)")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let live_pid = child.id();

    let run_id = "run-p0a-gen1";
    let run_dir = ws.path().join("research/runs").join(run_id);
    fs::create_dir_all(&run_dir)?;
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

    let store = ResearchStore::open(ws.path(), false)?;
    let rev = store.mutate(
        "execution.spawn",
        json!({"id": "adm-p0a"}),
        rev,
        "req-spawn",
        |tx| {
            tx.put_record(
                "execution_request_claim",
                "req-p0a",
                json!({
                    "id": "req-p0a",
                    "request_id": "req-p0a",
                    "admission_id": "adm-p0a",
                    "generation_id": "gen-1",
                    "invocation_digest": "a".repeat(64),
                    "status": "active"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-p0a",
                json!({
                    "id": "adm-p0a",
                    "admission_id": "adm-p0a",
                    "cycle_id": "cycle-1",
                    "run_id": run_id,
                    "generation_id": "gen-1",
                    "request_id": "req-p0a",
                    "invocation_digest": "a".repeat(64),
                    "protocol_version": 2,
                    "status": "spawned",
                    "binding_digest": binding_digest
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let preview_live = preview_reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-p0a", "reason": "check live"}),
        rev,
        "req-prev-live",
    );
    let reconcile_live = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-p0a", "reason": "reconcile live"}),
        rev,
        "req-rec-live",
    );
    // Clean up child before assertions so we never leak a sleeping process.
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        preview_live
            .err()
            .is_some_and(|e| e.to_string().contains("execution_in_progress")),
        "preview must refuse while spawned child PID is alive"
    );
    assert!(
        reconcile_live
            .err()
            .is_some_and(|e| e.to_string().contains("execution_in_progress")),
        "reconcile must refuse while spawned child PID is alive"
    );

    // Now remove spawn.json when store prelaunch has NO child_pid (ownership never established):
    // preview/reconcile remain recovery_required AND confirm_terminated is REFUSED with
    // execution_ownership_unestablished!
    fs::remove_file(run_dir.join("spawn.json"))?;
    let rec_ambig = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-p0a", "reason": "ambiguous spawn"}),
        rev,
        "req-rec-ambig",
    )?;
    assert_eq!(
        rec_ambig["result"]["status"],
        json!("recovery_required"),
        "ambiguous spawned run without PID or confirmation must remain recovery_required: {rec_ambig}"
    );
    assert_eq!(rec_ambig["result"]["ownership_established"], json!(false));
    let rev = rec_ambig["revision"].as_u64().ok_or("rev")?;

    let unest_err = reconcile_experiment_run(
        ws.path(),
        json!({
            "admission_id": "adm-p0a",
            "reason": "operator verified termination",
            "confirm_terminated": true,
            "termination_evidence": "verified process table shows no running worker"
        }),
        rev,
        "req-rec-confirm-unest",
    );
    assert!(
        unest_err
            .err()
            .is_some_and(|e| e.to_string().contains("execution_ownership_unestablished")),
        "unestablished spawned ownership must refuse confirm_terminated"
    );

    // Once child_pid IS durably established in store (matching a now-dead PID), explicit confirmation
    // succeeds even if spawn.json was deleted.
    let rev = store.mutate(
        "test.record_established_pid",
        json!({}),
        rev,
        "req-est-pid",
        |tx| {
            tx.put_record(
                "execution_prelaunch",
                "adm-p0a",
                json!({
                    "id": "adm-p0a",
                    "admission_id": "adm-p0a",
                    "cycle_id": "cycle-1",
                    "run_id": run_id,
                    "generation_id": "gen-1",
                    "request_id": "req-p0a",
                    "invocation_digest": "a".repeat(64),
                    "protocol_version": 2,
                    "status": "spawned",
                    "child_pid": live_pid,
                    "binding_digest": binding_digest
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rec_confirmed = reconcile_experiment_run(
        ws.path(),
        json!({
            "admission_id": "adm-p0a",
            "reason": "operator verified termination",
            "confirm_terminated": true,
            "termination_evidence": "verified dead pid via process table"
        }),
        rev,
        "req-rec-confirm",
    )?;
    assert_eq!(rec_confirmed["result"]["status"], json!("reconciled"));
    assert_eq!(
        rec_confirmed["result"]["ownership_established"],
        json!(true)
    );

    // Non-NotFound I/O error on run_dir (replace directory ancestor with a regular file so ENOTDIR occurs).
    let ws2 = tempdir()?;
    let _ = init_study_workspace(ws2.path(), "reg01-enotdir", None)?;
    fs::create_dir_all(ws2.path().join("research"))?;
    fs::write(ws2.path().join("research/runs"), b"not-a-directory")?;
    let rev2 = ResearchStore::open(ws2.path(), false)?
        .load_snapshot()?
        .revision;
    let rev2 = ResearchStore::open(ws2.path(), false)?.mutate(
        "test.seed_enotdir",
        json!({}),
        rev2,
        "req-seed-enotdir",
        |tx| {
            let enotdir_bind_base = json!({
                "admission_id": "adm-enotdir",
                "cycle_id": "c1",
                "backend": "local",
                "script": "code/run.py",
                "timeout_seconds": 15.0,
                "invocation_identity": "id-enotdir",
                "layout_version": 2
            });
            let enotdir_dig = compute_canonical_digest(&enotdir_bind_base)?;
            let mut enotdir_bind = enotdir_bind_base;
            enotdir_bind["id"] = json!("adm-enotdir");
            enotdir_bind["binding_digest"] = json!(enotdir_dig);
            tx.put_record(
                "execution_admission",
                "adm-enotdir",
                json!({
                    "id": "adm-enotdir",
                    "admission_id": "adm-enotdir",
                    "cycle_id": "c1",
                    "script": "code/run.py",
                    "backend": "local",
                    "binding_digest": enotdir_dig
                }),
            )?;
            tx.put_record("execution_binding", "adm-enotdir", enotdir_bind)?;
            tx.put_record(
                "execution_prelaunch",
                "adm-enotdir",
                json!({
                    "id": "adm-enotdir",
                    "admission_id": "adm-enotdir",
                    "cycle_id": "c1",
                    "binding_digest": enotdir_dig,
                    "run_id": "run-enotdir-1",
                    "generation_id": "gen-1",
                    "protocol_version": 2,
                    "status": "claimed",
                    "invocation_identity": "id-enotdir"
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let err_enotdir = preview_reconcile_experiment_run(
        ws2.path(),
        json!({"admission_id": "adm-enotdir", "reason": "inspect"}),
        rev2,
        "req-prev-enotdir",
    );
    assert!(
        err_enotdir.is_err(),
        "non-NotFound I/O error (ENOTDIR) inspecting run_dir must propagate, not be treated as absent"
    );
    Ok(())
}

// =========================================================================
// Regression 02 (P0-B): Staged input occupying implicit fallback metric path
// refused at bind and launch; script cannot inherit staged fake metric.
// =========================================================================
#[tokio::test]
async fn round4_reg02_p0_b_staged_input_collision_on_implicit_metric_path() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "reg02-p0b", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::create_dir_all(ws.path().join("experiment/results"))?;
    fs::write(
        ws.path().join("experiment/code/run.py"),
        "print('exit zero without writing metric')\n",
    )?;
    fs::write(
        ws.path().join("experiment/results/run.json"),
        br#"{"metric": 999.0}"#,
    )?;

    // (a) bind_experiment_run_request refuses collision with implicit fallback results/run.json.
    let rev0 = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    let bind_err = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-p0b".into(),
            cycle_id: Some("cycle-1".into()),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(1),
            inputs: vec!["results/run.json".into()],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev0,
        "req-bind-p0b",
        false,
    );
    assert!(
        bind_err
            .err()
            .is_some_and(|e| e.to_string().contains("staging_collision")),
        "bind must refuse staged input occupying implicit metric path results/run.json"
    );

    // (b) Historical execution_binding already stored with that collision is refused before launch.
    let rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    let fake_bytes = fs::read(ws.path().join("experiment/results/run.json"))?;
    let script_bytes = fs::read(ws.path().join("experiment/code/run.py"))?;
    let mut legacy_binding_core = json!({
        "layout_version": 1,
        "admission_id": "adm-legacy-col",
        "cycle_id": "cycle-1",
        "backend": "local",
        "script": "code/run.py",
        "program_sha256": compute_sha256_hex(&script_bytes),
        "inputs": ["results/run.json"],
        "input_digests": {"results/run.json": compute_sha256_hex(&fake_bytes)},
        "declared_outputs": [],
        "metric_output": null,
        "seed": 1,
        "timeout_seconds": 15.0,
        "invocation_identity": "legacy-collision-id"
    });
    let legacy_binding_dig = compute_canonical_digest(&legacy_binding_core)?;
    legacy_binding_core["binding_digest"] = json!(legacy_binding_dig);
    let rev = ResearchStore::open(ws.path(), false)?.mutate(
        "test.legacy_collision",
        json!({}),
        rev,
        "req-legacy-col",
        |tx| {
            tx.put_record("execution_binding", "adm-legacy-col", legacy_binding_core)?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let launch_err = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-legacy-col".into(),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(1),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev),
            request_id: "req-run-legacy-col".into(),
        },
    )
    .await;
    assert!(
        launch_err
            .err()
            .is_some_and(|e| e.to_string().contains("staging_collision")),
        "launch must refuse historical admission whose staged input occupies implicit results/run.json"
    );
    Ok(())
}

// =========================================================================
// Regression 03 (P0-C): Explicit proof dependency whose obligation becomes
// conflicted invalidates root witness and active closure; malformed
// dependency_ids rejected on v2 accept.
// =========================================================================
#[test]
fn round4_reg03_p0_c_explicit_proof_dependency_conflicted_invalidates_witness_and_closure()
-> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-root", "reviewed");
    let claim_root = contract["original_claim"].clone();
    let claim_dep = build_claim(
        "For every positive integer n >= 1, helper lemma L(n) holds.",
        "helper_l",
        "reviewed",
    );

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
        json!({"session_id": "antigravity:p0c", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Propose & admit root (ob1) and helper (ob2).
    let p_root = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
        rev,
        "p-root",
    )?;
    rev = p_root["revision"].as_u64().ok_or("rev")?;
    let p_root_id = p_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();

    let p_dep = run(
        "propose",
        None,
        build_proposal("analytic", "n-dep", claim_dep.clone(), None, None),
        rev,
        "p-dep",
    )?;
    rev = p_dep["revision"].as_u64().ok_or("rev")?;
    let p_dep_id = p_dep["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let ob_dep = p_dep["result"]["obligation_id"]
        .as_str()
        .ok_or("oid")?
        .to_string();

    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &p_root_id,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "sub-p1",
            art_name: "p1",
            openness: None,
            req_id: "rv-p1",
        },
        rev,
    )?;
    let adm_root = run("admit", Some(&p_root_id), json!({}), rev, "adm-root")?;
    rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let n_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &p_dep_id,
            kind: "proposal",
            reviewer_id: "rev-p2",
            subagent_id: "sub-p2",
            art_name: "p2",
            openness: None,
            req_id: "rv-p2",
        },
        rev,
    )?;
    let adm_dep = run("admit", Some(&p_dep_id), json!({}), rev, "adm-dep")?;
    rev = adm_dep["revision"].as_u64().ok_or("rev")?;
    let n_dep = adm_dep["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    let (ev_dep, _) = write_step_evidence(
        &attack_root,
        "n-dep",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let (ev_root, _) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;

    // Prove helper ob2 -> acceptance-000001.
    rev = run(
        "begin",
        Some(&n_dep),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-dep",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ck_dep = run(
        "checkpoint",
        Some(&n_dep),
        json!({
            "kind": "proof",
            "obligation_id": ob_dep,
            "claim": claim_dep,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_dep]
        }),
        rev,
        "ck-dep",
    )?;
    rev = ck_dep["revision"].as_u64().ok_or("rev")?;
    let ck_dep_id = ck_dep["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &ck_dep_id,
            kind: "result",
            reviewer_id: "rev-dep",
            subagent_id: "sub-dep",
            art_name: "ck-dep",
            openness: Some("supported_open"),
            req_id: "rv-ck-dep",
        },
        rev,
    )?;
    // Malformed non-array dependency_ids rejected on v2 accept.
    let bad_deps = run(
        "accept",
        Some(&ck_dep_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": "not-an-array"
        }),
        rev,
        "acc-bad-deps",
    );
    assert!(
        bad_deps.is_err(),
        "non-array dependency_ids must be rejected"
    );

    let acc_dep = run(
        "accept",
        Some(&ck_dep_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-dep",
    )?;
    rev = acc_dep["revision"].as_u64().ok_or("rev")?;
    let acc_dep_id = acc_dep["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&n_dep),
        json!({"criterion_id":"switch methods","reason": "done"}),
        rev,
        "ret-dep",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Prove root ob1 WITH explicit dependency_ids: [acc_dep_id]!
    rev = run(
        "begin",
        Some(&n_root),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ck_root = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_root],
            "dependency_ids": [acc_dep_id]
        }),
        rev,
        "ck-root",
    )?;
    rev = ck_root["revision"].as_u64().ok_or("rev")?;
    let ck_root_id = ck_root["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &ck_root_id,
            kind: "result",
            reviewer_id: "rev-root",
            subagent_id: "sub-root",
            art_name: "ck-root",
            openness: Some("supported_open"),
            req_id: "rv-ck-root",
        },
        rev,
    )?;
    let acc_root = run(
        "accept",
        Some(&ck_root_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": [acc_dep_id]
        }),
        rev,
        "acc-root",
    )?;
    rev = acc_root["revision"].as_u64().ok_or("rev")?;
    let acc_root_id = acc_root["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-obj",
            subagent_id: "sub-obj",
            art_name: "obj1",
            openness: Some("supported_open"),
            req_id: "rv-obj1",
        },
        rev,
    )?;
    let comp = run(
        "complete",
        None,
        json!({
            "outcome": "proof",
            "acceptance_ids": [acc_root_id, acc_dep_id],
            "deliverables": ["proof.tex"]
        }),
        rev,
        "comp1",
    )?;
    rev = comp["revision"].as_u64().ok_or("rev")?;
    assert_eq!(comp["result"]["proof_status"], json!("proved"));

    // Now accept a counterexample on ob_dep -> ob_dep becomes conflicted!
    rev = run(
        "retreat",
        Some(&n_root),
        json!({"criterion_id":"switch methods","reason": "recheck dep"}),
        rev,
        "ret-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    // The later independent result needs no new execution on the retired node.
    let (ev_cex, _) = write_step_evidence(
        &attack_root,
        "n-dep",
        "step-2",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck_cex = run(
        "checkpoint",
        Some(&n_dep),
        json!({
            "kind": "proof",
            "intended_outcome": "counterexample",
            "obligation_id": ob_dep,
            "claim": claim_dep,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-2"},
            "evidence_digests": [ev_cex]
        }),
        rev,
        "ck-cex",
    )?;
    rev = ck_cex["revision"].as_u64().ok_or("rev")?;
    let ck_cex_id = ck_cex["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &ck_cex_id,
            kind: "result",
            reviewer_id: "rev-cex",
            subagent_id: "sub-cex",
            art_name: "ck-cex",
            openness: Some("supported_open"),
            req_id: "rv-ck-cex",
        },
        rev,
    )?;
    let acc_cex = run(
        "accept",
        Some(&ck_cex_id),
        json!({
            "outcome": "counterexample",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-cex",
    )?;
    rev = acc_cex["revision"].as_u64().ok_or("rev")?;

    // Active closure MUST now be invalidated, and re-completing with acc_root_id MUST fail!
    let status = execute_search_command(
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
    assert_ne!(
        status["proof_status"],
        json!("proved"),
        "conflicting explicit proof dependency must invalidate active closure: {status}"
    );
    let recomp_err = run(
        "complete",
        None,
        json!({
            "outcome": "proof",
            "acceptance_ids": [acc_root_id, acc_dep_id],
            "deliverables": ["proof.tex"]
        }),
        rev,
        "comp-after-conflict",
    );
    assert!(
        recomp_err.is_err(),
        "complete must refuse root acceptance depending on conflicted obligation"
    );
    Ok(())
}

// =========================================================================
// Regression 04 (P0-D): Strict-policy conclusion refuses weaker route review
// or weaker premise standard.
// =========================================================================
#[test]
fn round4_reg04_p0_d_strict_policy_conclusion_refuses_weaker_route_and_premise() -> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-root", "lean-kernel");
    let claim_root = contract["original_claim"].clone();
    let claim_sub = build_claim(
        "For every positive integer n >= 1, sub-lemma S(n) holds.",
        "sub_s",
        "reviewed",
    );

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
        json!({"session_id": "antigravity:p0d", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let p_root = run(
        "propose",
        None,
        build_proposal("lean", "n-root", claim_root.clone(), None, None),
        rev,
        "p-root",
    )?;
    rev = p_root["revision"].as_u64().ok_or("rev")?;
    let p_root_id = p_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();

    // Propose sub-lemma ob2 AND route-000001: ob1 <- [ob2].
    let p_sub = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-sub",
            claim_sub.clone(),
            None,
            Some(json!({"conclusion": "obligation-000001", "premises": ["obligation-000002"]})),
        ),
        rev,
        "p-sub",
    )?;
    rev = p_sub["revision"].as_u64().ok_or("rev")?;
    let p_sub_id = p_sub["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();

    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &p_root_id,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "sub-p1",
            art_name: "p1",
            openness: None,
            req_id: "rv-p1",
        },
        rev,
    )?;
    let adm_root = run("admit", Some(&p_root_id), json!({}), rev, "adm-root")?;
    rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let n_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &p_sub_id,
            kind: "proposal",
            reviewer_id: "rev-p2",
            subagent_id: "sub-p2",
            art_name: "p2",
            openness: None,
            req_id: "rv-p2",
        },
        rev,
    )?;
    let adm_sub = run("admit", Some(&p_sub_id), json!({}), rev, "adm-sub")?;
    rev = adm_sub["revision"].as_u64().ok_or("rev")?;
    let n_sub = adm_sub["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    // Establish route-000001 ONLY via route_review (weaker than lean-kernel!).
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: "route-000001",
            kind: "result",
            reviewer_id: "rev-rt1",
            subagent_id: "sub-rt1",
            art_name: "rt1",
            openness: Some("supported_open"),
            req_id: "rv-rt1",
        },
        rev,
    )?;

    // Prove ob2 with standard: "lean-kernel" (strong premise, weak route_review!).
    let (ev_sub_lean, ft_sub_lean) = write_step_evidence(
        &attack_root,
        "n-sub",
        "step-1",
        "lean",
        Some(&claim_sub),
        &verifier_dir,
    )?;
    rev = run(
        "begin",
        Some(&n_sub),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-sub",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let ck_sub_lean = run(
        "checkpoint",
        Some(&n_sub),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000002",
            "claim": claim_sub,
            "formal_target": ft_sub_lean,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_sub_lean],
            "standard": "lean-kernel"
        }),
        rev,
        "ck-sub-lean",
    )?;
    rev = ck_sub_lean["revision"].as_u64().ok_or("rev")?;
    let ck_sub_lean_id = ck_sub_lean["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &ck_sub_lean_id,
            kind: "result",
            reviewer_id: "rev-sl",
            subagent_id: "sub-sl",
            art_name: "sl",
            openness: Some("supported_open"),
            req_id: "rv-sl",
        },
        rev,
    )?;
    let acc_sub_lean = run(
        "accept",
        Some(&ck_sub_lean_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        rev,
        "acc-sub-lean",
    )?;
    rev = acc_sub_lean["revision"].as_u64().ok_or("rev")?;
    let acc_sub_lean_id = acc_sub_lean["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    // (a) Completing lean-kernel root through reviewed route_review MUST FAIL!
    let comp_weak_route = run(
        "complete",
        None,
        json!({
            "outcome": "proof",
            "acceptance_ids": [acc_sub_lean_id],
            "deliverables": ["proof.tex"]
        }),
        rev,
        "comp-weak-route",
    );
    assert!(
        comp_weak_route.is_err(),
        "lean-kernel conclusion must not complete via weaker route_review"
    );

    // Now test (b): computational "certificate" contract refuses "reviewed" computational claim.
    let ws2 = tempdir()?;
    let ar2 = ws2.path().join("attack");
    seed_study_blobs(&ar2)?;
    let contract2 = build_contract("n-comp", "certificate");
    let claim2 = contract2["original_claim"].clone();
    let run2 = |cmd: &str, target: Option<&str>, spec: Value, r: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &ar2,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws2.path()),
                expected_revision: Some(r),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let mut r2 = run2("init", None, contract2, 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    r2 = run2(
        "focus",
        None,
        json!({"session_id": "antigravity:p0d2", "focus_request_id": "f1"}),
        r2,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let p2 = run2(
        "propose",
        None,
        build_proposal("computational", "n-comp", claim2.clone(), None, None),
        r2,
        "p2",
    )?;
    r2 = p2["revision"].as_u64().ok_or("rev")?;
    let p2_id = p2["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    r2 = record_iso_review(
        &ar2,
        ws2.path(),
        &IsoReviewParams {
            target_id: &p2_id,
            kind: "proposal",
            reviewer_id: "rev-c1",
            subagent_id: "sub-c1",
            art_name: "c1",
            openness: None,
            req_id: "rv-c1",
        },
        r2,
    )?;
    let adm2 = run2("admit", Some(&p2_id), json!({}), r2, "adm2")?;
    r2 = adm2["revision"].as_u64().ok_or("rev")?;
    let n2 = adm2["result"]["node_id"].as_str().ok_or("nid")?.to_string();
    r2 = run2(
        "begin",
        Some(&n2),
        json!({"move": 1, "author_id": "author-1"}),
        r2,
        "beg2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev2, _) =
        write_step_evidence(&ar2, "n-comp", "step-1", "certificate", None, &verifier_dir)?;
    let ck2 = run2(
        "checkpoint",
        Some(&n2),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim2,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev2],
            "classification": "computational",
            "standard": "reviewed"
        }),
        r2,
        "ck2",
    )?;
    r2 = ck2["revision"].as_u64().ok_or("rev")?;
    let ck2_id = ck2["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    r2 = record_iso_review(
        &ar2,
        ws2.path(),
        &IsoReviewParams {
            target_id: &ck2_id,
            kind: "result",
            reviewer_id: "rev-c2",
            subagent_id: "sub-c2",
            art_name: "c2",
            openness: Some("supported_open"),
            req_id: "rv-c2",
        },
        r2,
    )?;
    let acc2 = run2(
        "accept",
        Some(&ck2_id),
        json!({
            "outcome": "proof",
            "classification": "computational",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        r2,
        "acc2",
    );
    assert!(
        acc2.err().is_some_and(|e| e
            .to_string()
            .contains("proof policy 'certificate' does not allow")),
        "certificate policy must refuse computational acceptance with standard 'reviewed'"
    );
    let _ = n_root;
    Ok(())
}

// =========================================================================
// Regression 05 (P0-E): Approved checkpoint reused for opposite outcome or
// altered candidate fields refused; reduction checkpoint claim mismatch rejected.
// =========================================================================
#[test]
fn round4_reg05_p0_e_checkpoint_outcome_and_candidate_binding_refuses_reuse() -> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-root", "reviewed");
    let claim_root = contract["original_claim"].clone();
    let claim_other = build_claim(
        "For every positive integer n >= 1, unrelated claim U(n) holds.",
        "unrelated",
        "reviewed",
    );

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
        json!({"session_id": "antigravity:p0e", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let p_root = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
        rev,
        "p-root",
    )?;
    rev = p_root["revision"].as_u64().ok_or("rev")?;
    let p_root_id = p_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-sub",
            claim_other.clone(),
            None,
            Some(json!({"conclusion": "obligation-000001", "premises": ["obligation-000002"]})),
        ),
        rev,
        "p-sub",
    )?;
    rev += 1;
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &p_root_id,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "sub-p1",
            art_name: "p1",
            openness: None,
            req_id: "rv-p1",
        },
        rev,
    )?;
    let adm_root = run("admit", Some(&p_root_id), json!({}), rev, "adm-root")?;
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
    let (ev, _) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;

    // (a) Reduction checkpoint with claim != route conclusion claim MUST be rejected!
    let bad_red_claim = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "route_id": "route-000001",
            "claim": claim_other,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev]
        }),
        rev,
        "ck-bad-red",
    );
    assert!(
        bad_red_claim.is_err(),
        "reduction checkpoint with mismatched canonical claim must be rejected"
    );

    // (b) Create approved "proof" checkpoint -> reuse as "counterexample" or altered standard refused!
    let ck = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev]
        }),
        rev,
        "ck-proof",
    )?;
    rev = ck["revision"].as_u64().ok_or("rev")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &ck_id,
            kind: "result",
            reviewer_id: "rev-r1",
            subagent_id: "sub-r1",
            art_name: "r1",
            openness: Some("supported_open"),
            req_id: "rv-r1",
        },
        rev,
    )?;

    let opp_outcome = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "counterexample",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-opp",
    );
    assert!(
        opp_outcome
            .err()
            .is_some_and(|e| e.to_string().contains("acceptance_candidate_mismatch")),
        "approved proof checkpoint must not be accepted as counterexample"
    );

    let altered_std = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "computational",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-alt-class",
    );
    assert!(
        altered_std
            .err()
            .is_some_and(|e| e.to_string().contains("acceptance_candidate_mismatch")),
        "accept with altered classification must be rejected"
    );
    Ok(())
}

// =========================================================================
// Regression 06 (P0-F): Problem v7 cross_family_attested refuses generic text,
// rejections, refused attempts, superseded assignments, mismatched locator /
// version_id / statement, and unknown author lineage; accepts exact approval.
// =========================================================================
#[test]
fn round4_reg06_p0_f_problem_v7_cross_family_attested_rejects_non_affirmative_and_mismatched_reviews()
-> TestResult {
    let stmt_text = "For every integer n >= 2, auxiliary inequality A(n) holds.";
    let support_ref = json!({
        "kind": "reading",
        "reading_id": "rd-p0f",
        "version_id": "v1",
        "locator": "Theorem 3.1"
    });
    let make_aux = |claim_id: &str| {
        json!([{
            "id": claim_id,
            "statement": stmt_text,
            "strength_class": "directional_or_witness_local",
            "weakest_sufficient": null,
            "support_ref": support_ref,
            "verification_standing": "cross_family_attested",
            "falsification_audit": null
        }])
    };
    let google_prov = json!([{
        "model_family": "google",
        "serving_provider": "google",
        "model": "gemini-3.5-pro",
        "adapter": "google_gemini_v1"
    }]);

    let run_case = |with_prov: bool,
                    output_bytes: Vec<u8>,
                    media_type: &str,
                    refuse_attempt: bool,
                    supersede: bool|
     -> Result<bool, Box<dyn Error>> {
        let ws = tempdir()?;
        let mut rev = init_problem_with_openai_route(
            ws.path(),
            if with_prov {
                Some(google_prov.clone())
            } else {
                None
            },
        )?;
        let store = ResearchStore::open(ws.path(), false)?;
        rev = store.mutate("test.seed_reading", json!({}), rev, "req-rd", |tx| {
            tx.put_record(
                "reading",
                "rd-p0f",
                json!({
                    "id": "rd-p0f",
                    "version_id": "v1",
                    "depth": "fulltext",
                    "title": "Auxiliary literature source"
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let out_ref = store
            .build_artifact_store()
            .put_bytes(&output_bytes, media_type)?;
        rev = create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-1",
                "route_id": "route-openai",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-1",
                "author_id": "author-1",
                "context": {"reading_id": "rd-p0f"}
            }),
            rev,
            "req-asg-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_review_run(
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
            "req-run-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        if refuse_attempt {
            rev = record_output_refusal(
                ws.path(),
                json!({
                    "id": "ref-1",
                    "assignment_id": "asg-1",
                    "attempt_id": "run-1",
                    "code": "bad_output",
                    "check": "review.shape",
                    "details": {}
                }),
                rev,
                "req-ref-1",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }
        if supersede {
            let _ = create_review_assignment(
                ws.path(),
                json!({
                    "id": "asg-2",
                    "route_id": "route-openai",
                    "dossier_id": "stmt-1",
                    "role": "result",
                    "reviewer_id": "rev-1",
                    "author_id": "author-1",
                    "context": {
                        "reading_id": "rd-p0f",
                        "parent_assignment_id": "asg-1"
                    }
                }),
                rev,
                "req-asg-2",
            )?;
        }
        let snap = store.load_snapshot()?;
        let artifacts = store.build_artifact_store();
        Ok(validate_auxiliary_claims(&make_aux("aux-1"), &snap, &artifacts).is_ok())
    };

    let good_json = serde_json::to_vec(&json!({
        "decision": "approve",
        "blocking_objections": [],
        "claims": [{
            "claim_id": "aux-1",
            "decision": "approve",
            "statement": stmt_text,
            "support_ref": support_ref,
            "blocking_objections": []
        }]
    }))?;

    // Negative cases: ALL must be rejected!
    assert!(
        !run_case(false, good_json.clone(), "application/json", false, false)?,
        "unknown author lineage must be refused"
    );
    assert!(
        !run_case(
            true,
            b"review output fixture".to_vec(),
            "text/plain",
            false,
            false
        )?,
        "generic text must be refused"
    );
    assert!(
        !run_case(
            true,
            serde_json::to_vec(
                &json!({"decision": "reject", "blocking_objections": ["gap"], "claims": [{"claim_id": "aux-1", "decision": "reject", "statement": stmt_text, "support_ref": support_ref}]})
            )?,
            "application/json",
            false,
            false
        )?,
        "rejection verdict must be refused"
    );
    assert!(
        !run_case(true, good_json.clone(), "application/json", true, false)?,
        "refused attempt must be refused"
    );
    assert!(
        !run_case(true, good_json.clone(), "application/json", false, true)?,
        "superseded assignment must be refused"
    );
    assert!(
        !run_case(
            true,
            serde_json::to_vec(
                &json!({"decision": "approve", "blocking_objections": [], "claims": [{"claim_id": "aux-1", "decision": "approve", "statement": stmt_text, "support_ref": {"kind": "reading", "reading_id": "rd-p0f", "version_id": "v2", "locator": "Theorem 3.1"}}]})
            )?,
            "application/json",
            false,
            false
        )?,
        "mismatched version_id must be refused"
    );
    assert!(
        !run_case(
            true,
            serde_json::to_vec(
                &json!({"decision": "approve", "blocking_objections": [], "claims": [{"claim_id": "aux-1", "decision": "approve", "statement": stmt_text, "support_ref": {"kind": "reading", "reading_id": "rd-p0f", "version_id": "v1", "locator": "Lemma 9.9"}}]})
            )?,
            "application/json",
            false,
            false
        )?,
        "mismatched locator must be refused"
    );
    assert!(
        !run_case(
            true,
            serde_json::to_vec(
                &json!({"decision": "approve", "blocking_objections": [], "claims": [{"claim_id": "aux-1", "decision": "approve", "statement": "Different claim text.", "support_ref": support_ref}]})
            )?,
            "application/json",
            false,
            false
        )?,
        "mismatched statement must be refused"
    );

    // Positive case: exact affirmative claim-bound approval with known author family succeeds!
    assert!(
        run_case(true, good_json, "application/json", false, false)?,
        "exact affirmative cross-family approval must pass"
    );
    Ok(())
}

// =========================================================================
// Regression 07 (P1-A): Crash after terminal_sealed / terminal.json write and
// before summary.json write recovers deterministically; tampering terminal.json
// or summary.json against pinned CAS terminal_receipt fails closed.
// =========================================================================
#[tokio::test]
async fn round4_reg07_p1_a_crash_after_terminal_seal_and_before_summary_recovers_and_rejects_tamper()
-> TestResult {
    // Run a real experiment in ws_src to obtain an exact valid sealed receipt + files,
    // then replay the exact post-seal pre-summary crash state in ws_crash and ws_tamper.
    let ws_src = tempdir()?;
    let _ = init_study_workspace(ws_src.path(), "reg07-src", None)?;
    fs::create_dir_all(ws_src.path().join("experiment/code"))?;
    let script_code = "import json\nprint(json.dumps({'metric': 3.25}))\n";
    fs::write(ws_src.path().join("experiment/code/run.py"), script_code)?;
    let rev = ResearchStore::open(ws_src.path(), false)?
        .load_snapshot()?
        .revision;
    let bind = bind_experiment_run_request(
        ws_src.path(),
        &RunBindingRequest {
            admission_id: "adm-p1a".into(),
            cycle_id: Some("cycle-1".into()),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(9),
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-adm-p1a",
        false,
    )?;
    let rev = bind["revision"].as_u64().ok_or("rev")?;
    let _obs = run_admitted_experiment(
        ws_src.path(),
        &RunExperimentOptions {
            admission_id: "adm-p1a".into(),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(9),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev),
            request_id: "req-run-p1a".into(),
        },
    )
    .await?;

    let src_snap = ResearchStore::open(ws_src.path(), false)?.load_snapshot()?;
    let src_prelaunch = src_snap
        .get_record("execution_prelaunch", "adm-p1a")
        .ok_or("missing src prelaunch")?
        .clone();
    let src_binding = src_snap
        .get_record("execution_binding", "adm-p1a")
        .ok_or("missing src binding")?
        .clone();
    let src_admission = src_snap
        .get_record("execution_admission", "adm-p1a")
        .ok_or("missing src admission")?
        .clone();
    let run_id = src_prelaunch["run_id"]
        .as_str()
        .ok_or("run_id")?
        .to_string();
    let run_dir_rel = format!("research/runs/{run_id}");
    let receipt_ref_val = src_prelaunch["terminal_receipt"].clone();
    assert!(
        receipt_ref_val
            .get("sha256")
            .and_then(Value::as_str)
            .is_some(),
        "successful run must have pinned CAS terminal_receipt: {src_prelaunch}"
    );
    let receipt_path_rel = receipt_ref_val["path"].as_str().ok_or("receipt path")?;
    let receipt_bytes = fs::read(ws_src.path().join(receipt_path_rel))?;
    let src_run_dir = ws_src.path().join(&run_dir_rel);
    let orig_summary_bytes = fs::read(src_run_dir.join("summary.json"))?;
    let orig_terminal_bytes = fs::read(src_run_dir.join("terminal.json"))?;

    // Helper to copy run_dir files (excluding summary.json) into a fresh crash workspace.
    let setup_crash_ws = |include_terminal: bool,
                          tamper_terminal: bool|
     -> Result<(tempfile::TempDir, u64), Box<dyn Error>> {
        let ws = tempdir()?;
        let _ = init_study_workspace(ws.path(), "reg07-crash", None)?;
        fs::create_dir_all(ws.path().join("experiment/code"))?;
        fs::write(ws.path().join("experiment/code/run.py"), script_code)?;
        // Copy all CAS objects (terminal_receipt, log_artifact, etc.) from ws_src.
        let src_cas = ws_src.path().join("research/sources/objects");
        let dst_cas = ws.path().join("research/sources/objects");
        fs::create_dir_all(&dst_cas)?;
        for entry in fs::read_dir(&src_cas)? {
            let entry = entry?;
            if entry.path().is_file() {
                fs::copy(entry.path(), dst_cas.join(entry.file_name()))?;
            }
        }
        let _ = (&receipt_path_rel, &receipt_bytes);
        // Copy run_dir files recursively except summary.json (and optionally terminal.json).
        let dst_run = ws.path().join(&run_dir_rel);
        fn copy_dir_filtered(
            src: &Path,
            dst: &Path,
            skip_terminal: bool,
        ) -> Result<(), Box<dyn Error>> {
            fs::create_dir_all(dst)?;
            for e in fs::read_dir(src)? {
                let e = e?;
                let name = e.file_name();
                let name_str = name.to_string_lossy();
                if name_str == "summary.json" || (skip_terminal && name_str == "terminal.json") {
                    continue;
                }
                let p = e.path();
                let d = dst.join(&name);
                if p.is_dir() {
                    copy_dir_filtered(&p, &d, false)?;
                } else {
                    fs::copy(&p, &d)?;
                }
            }
            Ok(())
        }
        copy_dir_filtered(&src_run_dir, &dst_run, !include_terminal)?;
        if tamper_terminal {
            let term_path = dst_run.join("terminal.json");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&term_path, fs::Permissions::from_mode(0o644))?;
            }
            let mut tampered: Value = serde_json::from_slice(&orig_terminal_bytes)?;
            tampered["status"] = json!("failed");
            tampered["exit_code"] = json!(99);
            fs::write(&term_path, serde_json::to_vec(&tampered)?)?;
        }
        let mut sealed_pre = src_prelaunch.clone();
        sealed_pre["status"] = json!("terminal_sealed");
        if let Some(obj) = sealed_pre.as_object_mut() {
            obj.remove("execution_id");
            obj.remove("observation_id");
            obj.remove("observed_at");
        }
        let src_req_id = src_prelaunch["request_id"]
            .as_str()
            .ok_or("src request_id")?
            .to_string();
        let mut src_req_claim = src_snap
            .get_record("execution_request_claim", &src_req_id)
            .ok_or("src req claim")?
            .clone();
        src_req_claim["status"] = json!("active");
        let r0 = ResearchStore::open(ws.path(), false)?
            .load_snapshot()?
            .revision;
        let r_pre = ResearchStore::open(ws.path(), false)?.mutate(
            "execution.prelaunch",
            json!({"id": "adm-p1a"}),
            r0,
            "req-prelaunch-seed",
            |tx| {
                tx.put_record("execution_admission", "adm-p1a", src_admission.clone())?;
                tx.put_record("execution_binding", "adm-p1a", src_binding.clone())?;
                tx.put_record(
                    "execution_request_claim",
                    &src_req_id,
                    src_req_claim.clone(),
                )?;
                tx.put_record("execution_prelaunch", "adm-p1a", sealed_pre.clone())?;
                Ok(json!({}))
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev_pre")?;
        let r1 = ResearchStore::open(ws.path(), false)?.mutate(
            "execution.seal_terminal",
            json!({"id": "adm-p1a"}),
            r_pre,
            "req-seal",
            |tx| {
                tx.put_record("execution_prelaunch", "adm-p1a", sealed_pre)?;
                Ok(json!({}))
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok((ws, r1))
    };

    // (a) Crash after terminal_sealed BEFORE terminal.json or summary.json are written on disk:
    // preview stays read-only, reconcile reconstructs BOTH files identically and commits observation!
    let (ws_crash, crash_rev) = setup_crash_ws(false, false)?;
    let dst_run = ws_crash.path().join(&run_dir_rel);
    assert!(!dst_run.join("terminal.json").exists());
    assert!(!dst_run.join("summary.json").exists());
    let prev = preview_reconcile_experiment_run(
        ws_crash.path(),
        json!({"admission_id": "adm-p1a", "reason": "preview sealed"}),
        crash_rev,
        "req-prev-sealed",
    )?;
    assert_eq!(prev["preview"]["status"], json!("recovered_terminal"));
    assert!(
        !dst_run.join("summary.json").exists(),
        "preview must not create summary.json"
    );
    assert!(
        !dst_run.join("terminal.json").exists(),
        "preview must not create terminal.json"
    );

    let rec = reconcile_experiment_run(
        ws_crash.path(),
        json!({"admission_id": "adm-p1a", "reason": "recover sealed"}),
        crash_rev,
        "req-rec-sealed",
    )?;
    assert_eq!(rec["result"]["status"], json!("recovered_terminal"));
    assert!(dst_run.join("terminal.json").is_file());
    assert!(dst_run.join("summary.json").is_file());
    let recovered_summary: Value =
        serde_json::from_slice(&fs::read(dst_run.join("summary.json"))?)?;
    let expected_summary: Value = serde_json::from_slice(&orig_summary_bytes)?;
    assert_eq!(
        compute_canonical_digest(&recovered_summary)?,
        compute_canonical_digest(&expected_summary)?,
        "reconstructed summary.json must match original canonical digest"
    );

    // (b) Tampering terminal.json against pinned CAS terminal_receipt MUST FAIL CLOSED!
    let (ws_tamper, tamper_rev) = setup_crash_ws(true, true)?;
    let tamper_err = reconcile_experiment_run(
        ws_tamper.path(),
        json!({"admission_id": "adm-p1a", "reason": "tampered terminal"}),
        tamper_rev,
        "req-rec-tamper",
    );
    assert!(
        tamper_err.is_err(),
        "reconcile must fail closed when terminal.json is tampered relative to pinned CAS receipt"
    );
    Ok(())
}

// =========================================================================
// Regression 09 (P1-C): Active closure plus unrelated isolated branch ->
// deliver-closure evaluates exact contributing lineage and succeeds while
// deliver-attempt refuses attempt-wide isolated branch; live artifact drift
// fails closed on both; invalidated closure omitted from v2 attempt summary.
// =========================================================================
#[test]
fn round4_reg09_p1_c_closure_delivery_exact_lineage_live_evidence_and_invalidated_summary()
-> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let mut prob_rev = init_problem_with_openai_route(ws.path(), None)?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-root", "reviewed");
    let claim_root = contract["original_claim"].clone();
    let claim_side = build_claim(
        "For every positive integer n >= 1, unrelated side claim S(n) holds.",
        "side_branch",
        "reviewed",
    );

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
    rev = run(
        "focus",
        None,
        json!({"session_id": "codex:p1c", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Main branch (workspace-attested via route-openai).
    let p_root = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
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
        &IsoReviewParams {
            target_id: &p_root_id,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "s1",
            art_name: "p1",
            openness: None,
            req_id: "rv-p1",
        },
        rev,
    )?;
    let adm_root = run("admit", Some(&p_root_id), json!({}), rev, "adm-root")?;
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
    let (ev_root, _) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck_root = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_root]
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
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &IsoReviewParams {
            target_id: &ck_root_id,
            kind: "result",
            reviewer_id: "rev-r1",
            subagent_id: "s2",
            art_name: "r1",
            openness: Some("supported_open"),
            req_id: "rv-r1",
        },
        rev,
    )?;
    let acc_root = run(
        "accept",
        Some(&ck_root_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-root",
    )?;
    rev = acc_root["revision"].as_u64().ok_or("rev")?;
    let acc_root_id = acc_root["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&n_root),
        json!({"criterion_id":"switch methods","reason": "side"}),
        rev,
        "ret-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Unrelated side branch accepted via isolated_same_family_subagent BEFORE completing root closure!
    let p_side = run(
        "propose",
        None,
        build_proposal("analytic", "n-side", claim_side.clone(), None, None),
        rev,
        "p-side",
    )?;
    rev = p_side["revision"].as_u64().ok_or("rev")?;
    let p_side_id = p_side["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let ob_side = p_side["result"]["obligation_id"]
        .as_str()
        .ok_or("oid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &p_side_id,
            kind: "proposal",
            reviewer_id: "rev-ps",
            subagent_id: "sub-ps",
            art_name: "ps",
            openness: None,
            req_id: "rv-ps",
        },
        rev,
    )?;
    let adm_side = run("admit", Some(&p_side_id), json!({}), rev, "adm-side")?;
    rev = adm_side["revision"].as_u64().ok_or("rev")?;
    let n_side = adm_side["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&n_side),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-side",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_side, _) = write_step_evidence(
        &attack_root,
        "n-side",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck_side = run(
        "checkpoint",
        Some(&n_side),
        json!({
            "kind": "proof",
            "obligation_id": ob_side,
            "claim": claim_side,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_side]
        }),
        rev,
        "ck-side",
    )?;
    rev = ck_side["revision"].as_u64().ok_or("rev")?;
    let ck_side_id = ck_side["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &ck_side_id,
            kind: "result",
            reviewer_id: "rev-rs",
            subagent_id: "sub-rs",
            art_name: "rs",
            openness: Some("supported_open"),
            req_id: "rv-rs",
        },
        rev,
    )?;
    rev = run(
        "accept",
        Some(&ck_side_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-side",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Complete root objective using ONLY acc_root_id (clean workspace-attested lineage).
    rev = record_ws_attested_review(
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &IsoReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-o1",
            subagent_id: "s3",
            art_name: "o1",
            openness: Some("supported_open"),
            req_id: "rv-o1",
        },
        rev,
    )?;
    let comp = run(
        "complete",
        None,
        json!({
            "outcome": "proof",
            "acceptance_ids": [acc_root_id],
            "deliverables": ["proof.tex"]
        }),
        rev,
        "comp1",
    )?;
    rev = comp["revision"].as_u64().ok_or("rev")?;

    // (a) deliver-closure evaluates ONLY exact contributing lineage -> SUCCEEDS!
    let del_clo = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev,
        "del-clo-ok",
    )?;
    rev = del_clo["revision"].as_u64().ok_or("rev")?;
    assert!(
        del_clo["result"]["native_closure_digest"]
            .as_str()
            .is_some()
    );
    prob_rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;

    // (b) deliver-attempt evaluates attempt-wide acceptances -> REFUSES isolated side branch!
    let del_att_err = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev,
        "del-att-iso",
    );
    assert!(
        del_att_err.err().is_some_and(|e| e
            .to_string()
            .contains("isolated_same_family_delivery_unsupported")),
        "deliver-attempt must refuse attempt containing isolated-same-family acceptance"
    );

    // (c) Live evidence drift on disk fails closed on deliver-closure!
    let step_res_path = attack_root.join("n-root/deterministic/step-1/result.json");
    let orig_res = fs::read(&step_res_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&step_res_path, fs::Permissions::from_mode(0o644))?;
    }
    fs::write(&step_res_path, br#"{"tampered": true}"#)?;
    let del_clo_tamper = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.path().to_string_lossy()}),
        rev,
        "del-clo-tamper",
    );
    assert!(
        del_clo_tamper.is_err(),
        "deliver-closure must fail closed when live step evidence file drifted"
    );
    fs::write(&step_res_path, orig_res)?;

    // (d) Invalidate closure via counterexample on root -> v2 attempt summary omits invalidated closure!
    rev = run(
        "retreat",
        Some(&n_side),
        json!({"criterion_id":"switch methods","reason": "back"}),
        rev,
        "ret-side",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    // The later independent result needs no new execution on the retired node.
    let (ev_cex, _) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-2",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck_cex = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "proof",
            "intended_outcome": "counterexample",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-2"},
            "evidence_digests": [ev_cex]
        }),
        rev,
        "ck-cex",
    )?;
    rev = ck_cex["revision"].as_u64().ok_or("rev")?;
    let ck_cex_id = ck_cex["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &IsoReviewParams {
            target_id: &ck_cex_id,
            kind: "result",
            reviewer_id: "rev-cex",
            subagent_id: "s4",
            art_name: "cex",
            openness: Some("supported_open"),
            req_id: "rv-cex",
        },
        rev,
    )?;
    let _ = run(
        "accept",
        Some(&ck_cex_id),
        json!({
            "outcome": "counterexample",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-cex",
    )?;
    let status = execute_search_command(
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
    assert_ne!(status["proof_status"], json!("proved"));
    assert!(
        status["closure_digest"].is_null(),
        "invalidated closure must not appear in status: {status}"
    );
    Ok(())
}

// =========================================================================
// Regression 10 (P1-D): Historical reduction acceptance invalidated AFTER a
// fresh approving route_review replaces establishment -> current independent
// route_review survives!
// =========================================================================
#[test]
fn round4_reg10_p1_d_invalidating_old_reduction_preserves_independent_route_review() -> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-root", "reviewed");
    let claim_root = contract["original_claim"].clone();
    let claim_sub = build_claim(
        "For every positive integer n >= 1, premise Q(n) holds.",
        "premise_q",
        "reviewed",
    );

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
        json!({"session_id": "antigravity:p1d", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let p_root = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
        rev,
        "p-root",
    )?;
    rev = p_root["revision"].as_u64().ok_or("rev")?;
    let p_root_id = p_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let p_sub = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-sub",
            claim_sub.clone(),
            None,
            Some(json!({"conclusion": "obligation-000001", "premises": ["obligation-000002"]})),
        ),
        rev,
        "p-sub",
    )?;
    rev = p_sub["revision"].as_u64().ok_or("rev")?;
    let p_sub_id = p_sub["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();

    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &p_root_id,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "sub-p1",
            art_name: "p1",
            openness: None,
            req_id: "rv-p1",
        },
        rev,
    )?;
    let adm_root = run("admit", Some(&p_root_id), json!({}), rev, "adm-root")?;
    rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let n_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &p_sub_id,
            kind: "proposal",
            reviewer_id: "rev-p2",
            subagent_id: "sub-p2",
            art_name: "p2",
            openness: None,
            req_id: "rv-p2",
        },
        rev,
    )?;
    let adm_sub = run("admit", Some(&p_sub_id), json!({}), rev, "adm-sub")?;
    rev = adm_sub["revision"].as_u64().ok_or("rev")?;
    let n_sub = adm_sub["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    // 1. Establish route-000001 via reduction acceptance-000001.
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
        &attack_root,
        "n-root",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck_red = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "route_id": "route-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_red]
        }),
        rev,
        "ck-red",
    )?;
    rev = ck_red["revision"].as_u64().ok_or("rev")?;
    let ck_red_id = ck_red["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &ck_red_id,
            kind: "result",
            reviewer_id: "rev-red",
            subagent_id: "sub-red",
            art_name: "red",
            openness: Some("supported_open"),
            req_id: "rv-red",
        },
        rev,
    )?;
    let acc_red = run(
        "accept",
        Some(&ck_red_id),
        json!({
            "outcome": "reduction",
            "route_id": "route-000001",
            "classification": "analytical",
            "standard": "reviewed",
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

    // 2. Replace route-000001 establishment with an independent approving route_review.
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: "route-000001",
            kind: "result",
            reviewer_id: "rev-rt-fresh",
            subagent_id: "sub-rt-fresh",
            art_name: "rt-fresh",
            openness: Some("supported_open"),
            req_id: "rv-rt-fresh",
        },
        rev,
    )?;

    // 3. Invalidate the historical reduction acceptance-000001.
    rev = run(
        "invalidate",
        Some(&acc_red_id),
        json!({"reason": "superseded reduction draft"}),
        rev,
        "inv-red",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    rev=run("set-aside",Some(&ck_red_id),json!({"objective_id":"objective-000001","session_id":"codex:test","message_id":"defer-reduction","instruction":"Set aside the invalidated reduction.","provenance":{"source":"reported_by_agent"}}),rev,"defer-reduction")?["revision"].as_u64().ok_or("revision")?;
    // 4. Prove ob2 and complete objective -> MUST SUCCEED because fresh route_review survived!
    rev = run(
        "retreat",
        Some(&n_root),
        json!({"criterion_id":"switch methods","reason": "prove sub"}),
        rev,
        "ret-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "begin",
        Some(&n_sub),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-sub",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev_sub, _) = write_step_evidence(
        &attack_root,
        "n-sub",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck_sub = run(
        "checkpoint",
        Some(&n_sub),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000002",
            "claim": claim_sub,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_sub]
        }),
        rev,
        "ck-sub",
    )?;
    rev = ck_sub["revision"].as_u64().ok_or("rev")?;
    let ck_sub_id = ck_sub["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &ck_sub_id,
            kind: "result",
            reviewer_id: "rev-sub",
            subagent_id: "sub-sub",
            art_name: "sub",
            openness: Some("supported_open"),
            req_id: "rv-sub",
        },
        rev,
    )?;
    let acc_sub = run(
        "accept",
        Some(&ck_sub_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc-sub",
    )?;
    rev = acc_sub["revision"].as_u64().ok_or("rev")?;
    let acc_sub_id = acc_sub["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-obj",
            subagent_id: "sub-obj",
            art_name: "obj",
            openness: Some("supported_open"),
            req_id: "rv-obj",
        },
        rev,
    )?;
    let comp = run(
        "complete",
        None,
        json!({
            "outcome": "proof",
            "acceptance_ids": [acc_sub_id],
            "deliverables": ["proof.tex"]
        }),
        rev,
        "comp-ok",
    )?;
    assert_eq!(
        comp["result"]["proof_status"],
        json!("proved"),
        "current independent route_review must survive invalidation of historical reduction"
    );
    Ok(())
}

// =========================================================================
// Regression 11 (P1-E, P1-F): Policy downgrade / missing policy after v2 /
// unsupported version / doc.contract tamper / retry on malformed journal /
// deleted or wrong-type attestation_output_digest / legitimate reclosure audit.
// =========================================================================
#[test]
fn round4_reg11_p1_e_p1_f_policy_downgrade_contract_tamper_output_digest_and_reclosure_audit()
-> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let mut prob_rev = init_problem_with_openai_route(ws.path(), None)?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-root", "reviewed");
    let claim_root = contract["original_claim"].clone();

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

    let mut rev = run("init", None, contract.clone(), 0, "init")?["revision"]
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
    let p_root = run(
        "propose",
        None,
        build_proposal("analytic", "n-root", claim_root.clone(), None, None),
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
        &IsoReviewParams {
            target_id: &p_root_id,
            kind: "proposal",
            reviewer_id: "rev-p1",
            subagent_id: "s1",
            art_name: "p1",
            openness: None,
            req_id: "rv-p1",
        },
        rev,
    )?;
    let adm_root = run("admit", Some(&p_root_id), json!({}), rev, "adm-root")?;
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
    let (ev1, _) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-1",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck1 = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev1]
        }),
        rev,
        "ck1",
    )?;
    rev = ck1["revision"].as_u64().ok_or("rev")?;
    let ck1_id = ck1["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &IsoReviewParams {
            target_id: &ck1_id,
            kind: "result",
            reviewer_id: "rev-r1",
            subagent_id: "s2",
            art_name: "r1",
            openness: Some("supported_open"),
            req_id: "rv-r1",
        },
        rev,
    )?;
    let acc1 = run(
        "accept",
        Some(&ck1_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        rev,
        "acc1",
    )?;
    rev = acc1["revision"].as_u64().ok_or("rev")?;
    let acc1_id = acc1["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = record_ws_attested_review(
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &IsoReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-o1",
            subagent_id: "s3",
            art_name: "o1",
            openness: Some("supported_open"),
            req_id: "rv-o1",
        },
        rev,
    )?;
    rev = run(
        "complete",
        None,
        json!({
            "outcome": "proof",
            "acceptance_ids": [acc1_id],
            "deliverables": ["proof.tex"]
        }),
        rev,
        "comp1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Legitimate reclosure: invalidate acc1, produce acc2, review new closure packet, complete again!
    rev = run(
        "invalidate",
        Some(&acc1_id),
        json!({"reason": "stronger proof"}),
        rev,
        "inv1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "set-aside",
        Some(&ck1_id),
        json!({
            "objective_id": "objective-000001",
            "session_id": "codex:p1ef",
            "message_id": "defer-proof-1",
            "instruction": "Set aside the invalidated first proof.",
            "provenance": {"source": "reported_by_agent"}
        }),
        rev,
        "defer-proof-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (ev2, _) = write_step_evidence(
        &attack_root,
        "n-root",
        "step-2",
        "certificate",
        None,
        &verifier_dir,
    )?;
    let ck2 = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev2]
        }),
        rev,
        "ck2",
    )?;
    rev = ck2["revision"].as_u64().ok_or("rev")?;
    let ck2_id = ck2["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = record_ws_attested_review(
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &IsoReviewParams {
            target_id: &ck2_id,
            kind: "result",
            reviewer_id: "rev-r2",
            subagent_id: "s4",
            art_name: "r2",
            openness: Some("supported_open"),
            req_id: "rv-r2",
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
        "acc2",
    )?;
    rev = acc2["revision"].as_u64().ok_or("rev")?;
    let acc2_id = acc2["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = record_ws_attested_review(
        &attack_root,
        ws.path(),
        &mut prob_rev,
        &IsoReviewParams {
            target_id: "objective-000001",
            kind: "result",
            reviewer_id: "rev-o2",
            subagent_id: "s5",
            art_name: "o2",
            openness: Some("supported_open"),
            req_id: "rv-o2",
        },
        rev,
    )?;
    let _ = run(
        "complete",
        None,
        json!({
            "outcome": "proof",
            "acceptance_ids": [acc2_id],
            "deliverables": ["proof.tex"]
        }),
        rev,
        "comp2",
    )?;

    // Historical review #1 checked against its persisted reviewed_packet_sha256 -> audit MUST be clean!
    let store = ResearchStore::open(ws.path(), false)?;
    let resolver = WorkspaceAttestationResolver::new(&store);
    let audit_reclosed = execute_search_command_with_resolver_in_verifier_dir(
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
        Some(&resolver),
        Some(&verifier_dir),
    )?;
    assert_eq!(
        audit_reclosed["ok"],
        json!(true),
        "legitimate reclosure must not trigger false historical review drift: {audit_reclosed}"
    );

    let tree_path = attack_root.join(".search/tree.json");
    let clean_tree = fs::read(&tree_path)?;

    let check_tampered_tree = |mutate: &dyn Fn(&mut Value)| -> Result<Value, Box<dyn Error>> {
        let mut doc: Value = serde_json::from_slice(&clean_tree)?;
        mutate(&mut doc);
        write_atomic_bytes(&tree_path, &serde_json::to_vec_pretty(&doc)?, false)?;
        let res = execute_search_command_with_resolver_in_verifier_dir(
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
            Some(&resolver),
            Some(&verifier_dir),
        );
        write_atomic_bytes(&tree_path, &clean_tree, false)?;
        match res {
            Ok(v) => Ok(v),
            Err(e) => Ok(json!({"err": e.to_string()})),
        }
    };

    // P1-E (a): Removed payload.policy_version after v2 event rejected.
    let r = check_tampered_tree(&|doc| {
        if let Some(ev) = doc["events"].as_array_mut().and_then(|a| a.get_mut(2))
            && let Some(obj) = ev["payload"].as_object_mut()
        {
            obj.remove("policy_version");
        }
    })?;
    assert!(
        r.get("err").is_some(),
        "missing policy_version after v2 must fail replay: {r}"
    );

    // P1-E (b): Downgrade v2 -> v1 rejected.
    let r = check_tampered_tree(&|doc| {
        if let Some(ev) = doc["events"].as_array_mut().and_then(|a| a.get_mut(2)) {
            ev["payload"]["policy_version"] = json!(1);
        }
    })?;
    assert!(
        r.get("err").is_some(),
        "policy_version downgrade must fail replay: {r}"
    );

    // P1-E (c): Unsupported future policy_version 99 rejected.
    let r = check_tampered_tree(&|doc| {
        if let Some(ev) = doc["events"].as_array_mut().and_then(|a| a.last_mut()) {
            ev["payload"]["policy_version"] = json!(99);
        }
    })?;
    assert!(
        r.get("err").is_some(),
        "unsupported policy_version 99 must fail replay: {r}"
    );

    // P1-E (d): Tampered doc.contract vs init spec rejected.
    let r = check_tampered_tree(&|doc| {
        doc["contract"]["root_attack_slug"] = json!("tampered-slug");
    })?;
    assert!(
        r.get("err")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("tree_contract_mismatch")),
        "altered doc.contract must fail with tree_contract_mismatch: {r}"
    );

    // P1-E (e): Existing committed request_id on malformed journal MUST reject before returning cached retry!
    let mut bad_doc: Value = serde_json::from_slice(&clean_tree)?;
    bad_doc["events"][2]["payload"]["policy_version"] = json!(1);
    write_atomic_bytes(&tree_path, &serde_json::to_vec_pretty(&bad_doc)?, false)?;
    let retry_err = run("init", None, contract, 0, "init");
    write_atomic_bytes(&tree_path, &clean_tree, false)?;
    assert!(
        retry_err.is_err(),
        "idempotent retry on malformed journal must fail replay validation"
    );

    // P1-F (f): Deleting payload.admission.attestation_output_digest on v2 review fails audit!
    let r = check_tampered_tree(&|doc| {
        if let Some(evs) = doc["events"].as_array_mut() {
            for ev in evs {
                if ev["payload"]["command"] == json!("review") {
                    if let Some(obj) = ev["payload"]["admission"].as_object_mut() {
                        obj.remove("attestation_output_digest");
                    }
                    break;
                }
            }
        }
    })?;
    assert!(
        r.get("err").is_some() || r.get("ok") == Some(&json!(false)),
        "deleting v2 attestation_output_digest must fail audit: {r}"
    );

    // P1-F (g): Replacing payload.admission.attestation_output_digest with non-string fails audit!
    let r = check_tampered_tree(&|doc| {
        if let Some(evs) = doc["events"].as_array_mut() {
            for ev in evs {
                if ev["payload"]["command"] == json!("review") {
                    ev["payload"]["admission"]["attestation_output_digest"] = json!(12345);
                    break;
                }
            }
        }
    })?;
    assert!(
        r.get("err").is_some() || r.get("ok") == Some(&json!(false)),
        "non-string attestation_output_digest must fail audit: {r}"
    );
    Ok(())
}

// =========================================================================
// Regression 12 (P1-G): Genuine 0.95.0 (2a9b4dd3) writer-generated golden
// fixture preserves exact checkpoint_sha256, closure_digest, attempt summary
// and digest, legacy omitted/mixed route premises, and delivery destination!
// =========================================================================
#[test]
fn round4_reg12_p1_g_genuine_v0950_golden_fixture_exact_digests_and_destination() -> TestResult {
    let fixture: Value = serde_json::from_str(GOLDEN_V0950_FIXTURE)?;
    assert_eq!(fixture["generated_by_version"], json!("0.95.0"));
    assert_eq!(fixture["generated_by_commit"], json!("2a9b4dd3"));

    // First verify canonical digest of the raw 0.95.0 summary matches 0.95.0's exact raw digest!
    let orig_att_path = fixture["original_attack_root_path"]
        .as_str()
        .ok_or("orig att")?;
    let orig_ws_path = fixture["original_ws_path"].as_str().ok_or("orig ws")?;
    let raw_summary_str = serde_json::to_string(&fixture["deliver_attempt_result"]["summary"])?
        .replace("__ATTACK_ROOT__", orig_att_path)
        .replace("__WS_ROOT__", orig_ws_path);
    let raw_summary_val: Value = serde_json::from_str(&raw_summary_str)?;
    assert_eq!(
        compute_canonical_digest(&raw_summary_val)?,
        fixture["raw_native_attempt_digest"]
            .as_str()
            .ok_or("raw digest")?,
        "0.95.1 canonical digest algorithm must match 0.95.0 raw_native_attempt_digest bit-for-bit"
    );

    let hydrate_fixture = |tree_key: &str| -> Result<
        (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf),
        Box<dyn Error>,
    > {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let attack_root = td.path().join("attack");
        fs::create_dir_all(&ws)?;
        fs::create_dir_all(&attack_root)?;
        let ws_canon = fs::canonicalize(&ws)?;
        let att_canon = fs::canonicalize(&attack_root)?;
        let ws_s = ws_canon.to_string_lossy();
        let att_s = att_canon.to_string_lossy();

        // Hydrate path-independent pre-delivery problem workspace store-v2.json + CAS blobs.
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
        // Hydrate step-1 evidence.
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
        // Hydrate .search/tree.json (recomputing spec_digest only for relocated delivery path events).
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
                    ev["payload"]["result"]["native_attempt_digest"] =
                        Value::String(recomputed_dig);
                }
            }
        }
        fs::create_dir_all(att_canon.join(".search"))?;
        fs::write(
            att_canon.join(".search/tree.json"),
            serde_json::to_vec_pretty(&tree_val)?,
        )?;
        Ok((td, ws_canon, att_canon))
    };

    // Part 1: Hydrate genuine 0.95.0 tree_before_deliver and check exact digests!
    let (_td1, ws1, att1) = hydrate_fixture("tree_before_deliver")?;
    let store1 = ResearchStore::open(&ws1, false)?;
    let resolver1 = WorkspaceAttestationResolver::new(&store1);

    let audit1 = execute_search_command_with_resolver(
        &att1,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(&ws1),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&resolver1),
    )?;
    assert_eq!(
        audit1["ok"],
        json!(true),
        "0.95.0 tree must pass audit cleanly: {audit1}"
    );

    // Exact checkpoint_sha256 preserved (0.95.0 ignored route_id on checkpoint).
    let pkt1 = execute_search_command_with_resolver(
        &att1,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("checkpoint-000001"),
            spec: json!({}),
            workspace_root: Some(&ws1),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&resolver1),
    )?;
    assert_eq!(
        pkt1["checkpoint_sha256"], fixture["checkpoint_sha256"],
        "0.95.1 must reproduce exact 0.95.0 checkpoint_sha256"
    );

    // Exact deliver-attempt summary and canonical digest matching 0.95.0!
    let tree_rev = fixture["tree_before_deliver"]["events"]
        .as_array()
        .ok_or("events")?
        .len() as u64;
    let del_att = execute_search_command_with_resolver(
        &att1,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws1.to_string_lossy()}),
            workspace_root: Some(&ws1),
            expected_revision: Some(tree_rev),
            request_id: Some("v1-del-att-replay"),
            is_check: false,
        },
        Some(&resolver1),
    )?;
    let expected_sum_str = serde_json::to_string(&fixture["deliver_attempt_result"]["summary"])?
        .replace("__ATTACK_ROOT__", &att1.to_string_lossy())
        .replace("__WS_ROOT__", &ws1.to_string_lossy());
    let expected_sum_val: Value = serde_json::from_str(&expected_sum_str)?;
    // New 0.95.1 v2 delivery augments summary with authoritative root_resolution_eligible and
    // per-acceptance dependency_ids/witness_eligible while preserving every 0.95.0 field intact (P0-1).
    let actual_sum = &del_att["result"]["summary"];
    assert_eq!(actual_sum["state"]["root_resolution_eligible"], json!(true));
    assert_eq!(
        actual_sum["state"]["root_witness_acceptance_ids"],
        json!(["acceptance-000001"])
    );
    assert_eq!(
        actual_sum["state"]["root_witness_kind"],
        json!("direct_proof")
    );
    assert_eq!(
        actual_sum["acceptances"][0]["witness_eligible"],
        json!(true)
    );
    assert_eq!(actual_sum["acceptances"][0]["dependency_ids"], json!([]));
    assert_eq!(
        del_att["result"]["native_attempt_digest"].as_str(),
        Some(compute_canonical_digest(actual_sum)?.as_str()),
        "0.95.1 native_attempt_digest must match canonical digest of delivered summary"
    );
    let mut stripped_v2 = actual_sum.clone();
    if let Some(root_obj) = stripped_v2.as_object_mut() {
        root_obj.remove("routes");
        root_obj.remove("summary_policy_version");
    }
    if let Some(st) = stripped_v2["state"].as_object_mut() {
        st.remove("root_resolution_eligible");
        st.remove("root_resolution_outcome");
        st.remove("root_witness_acceptance_ids");
        st.remove("root_witness_route_ids");
        st.remove("root_witness_kind");
        st.remove("witness_mode");
    }
    if let Some(obs) = stripped_v2["obligations"].as_array_mut() {
        for ob in obs {
            if let Some(m) = ob.as_object_mut() {
                m.remove("proof_policy");
            }
        }
    }
    if let Some(cks) = stripped_v2["checkpoints"].as_array_mut() {
        for ck in cks {
            if let Some(m) = ck.as_object_mut() {
                m.remove("obligation_id");
                m.remove("claim_identity");
                m.remove("checkpoint_sha256");
                m.remove("result_candidate");
                m.remove("result_candidate_digest");
                m.remove("route_id");
            }
        }
    }
    if let Some(accs) = stripped_v2["acceptances"].as_array_mut() {
        for acc in accs {
            if let Some(m) = acc.as_object_mut() {
                m.remove("dependency_ids");
                m.remove("witness_eligible");
                m.remove("claim_identity");
                m.remove("checkpoint_sha256");
                m.remove("result_candidate_digest");
                m.remove("review_id");
                m.remove("review_assignment_id");
                m.remove("acceptance_policy_version");
            }
        }
    }
    assert_eq!(
        stripped_v2, expected_sum_val,
        "stripping 0.95.1 v2 eligibility fields must match 0.95.0 summary bit-for-bit"
    );
    assert_eq!(
        del_att["result"]["state"]["closure_digest"], fixture["complete_result"]["closure_digest"],
        "0.95.1 must preserve exact 0.95.0 closure_digest"
    );

    // Part 2: Hydrate genuine 0.95.0 tree_after_deliver and verify destination-specific retry!
    let (_td2, ws2, att2) = hydrate_fixture("tree_after_deliver")?;
    let ws_other = tempdir()?;
    let _ = init_problem_with_openai_route(ws_other.path(), None)?;
    let store2 = ResearchStore::open(&ws2, false)?;
    let resolver2 = WorkspaceAttestationResolver::new(&store2);
    let rev_before_del = fixture["tree_before_deliver"]["events"]
        .as_array()
        .ok_or("events")?
        .len() as u64;

    // Same workspace idempotent retry succeeds!
    let retry_same = execute_search_command_with_resolver(
        &att2,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws2.to_string_lossy()}),
            workspace_root: Some(&ws2),
            expected_revision: Some(rev_before_del),
            request_id: Some("v1-del-att"),
            is_check: false,
        },
        Some(&resolver2),
    )?;
    assert_eq!(retry_same["request_id"], json!("v1-del-att"));

    // Different spec.workspace (matching workspace_root) with same historical request_id MUST be refused!
    let store_other = ResearchStore::open(ws_other.path(), false)?;
    let resolver_other = WorkspaceAttestationResolver::new(&store_other);
    let retry_diff_spec = execute_search_command_with_resolver(
        &att2,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws_other.path().to_string_lossy()}),
            workspace_root: Some(ws_other.path()),
            expected_revision: Some(rev_before_del),
            request_id: Some("v1-del-att"),
            is_check: false,
        },
        Some(&resolver_other),
    );
    assert!(
        retry_diff_spec
            .err()
            .is_some_and(|e| e.to_string().contains("request_id_conflict")),
        "historical 0.95.0 delivery event must reject retry with different spec.workspace"
    );

    // Also verify historical 0.95.0 event with empty spec `{}` (workspace passed via --workspace-root
    // and recorded ONLY in result.workspace) rejects retry targeting ws_other even when spec_digest matches!
    let tree2_path = att2.join(".search/tree.json");
    let mut tree2_doc: Value = serde_json::from_slice(&fs::read(&tree2_path)?)?;
    if let Some(evs) = tree2_doc["events"].as_array_mut() {
        for ev in evs {
            if ev["request_id"] == json!("v1-del-att") {
                ev["payload"]["spec"] = json!({});
                ev["payload"]["spec_digest"] = json!(compute_canonical_digest(&json!({}))?);
            }
        }
    }
    write_atomic_bytes(&tree2_path, &serde_json::to_vec_pretty(&tree2_doc)?, false)?;
    let retry_diff_ws_root = execute_search_command_with_resolver(
        &att2,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws_other.path()),
            expected_revision: Some(rev_before_del),
            request_id: Some("v1-del-att"),
            is_check: false,
        },
        Some(&resolver_other),
    );
    assert!(
        retry_diff_ws_root
            .err()
            .is_some_and(|e| e.to_string().contains("request_id_conflict")),
        "historical 0.95.0 delivery event with result.workspace must reject retry targeting different workspace_root even when spec_digest matches"
    );
    Ok(())
}

// =========================================================================
// Regression 13 (P1-H): Concurrent parent finish_attack and child admit
// coordinated with std::sync::Barrier -> at most one conflicting transition
// commits; conflicting parent.json vs tree.json rejected with hierarchy_conflict.
// =========================================================================
#[test]
fn round4_reg13_p1_h_concurrent_parent_finish_and_child_admit_and_hierarchy_conflict() -> TestResult
{
    for round in 0..8u32 {
        let ws = tempdir()?;
        let attack_root = ws.path().join("attack");
        seed_study_blobs(&attack_root)?;
        let contract = build_contract("parent-a", "reviewed");
        let claim_p = contract["original_claim"].clone();
        let claim_c = build_claim(
            "For every positive integer n >= 1, child claim C(n) holds.",
            "child_c",
            "reviewed",
        );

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
        rev = run(
            "focus",
            None,
            json!({"session_id": "antigravity:p1h", "focus_request_id": "f1"}),
            rev,
            "foc",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let p_parent = run(
            "propose",
            None,
            build_proposal("analytic", "parent-a", claim_p, None, None),
            rev,
            "p-par",
        )?;
        rev = p_parent["revision"].as_u64().ok_or("rev")?;
        let p_par_id = p_parent["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        rev = record_iso_review(
            &attack_root,
            ws.path(),
            &IsoReviewParams {
                target_id: &p_par_id,
                kind: "proposal",
                reviewer_id: "rev-p1",
                subagent_id: "sub-p1",
                art_name: "p1",
                openness: None,
                req_id: "rv-p1",
            },
            rev,
        )?;
        let adm_par = run("admit", Some(&p_par_id), json!({}), rev, "adm-par")?;
        rev = adm_par["revision"].as_u64().ok_or("rev")?;
        let par_node_id = adm_par["result"]["node_id"]
            .as_str()
            .ok_or("nid")?
            .to_string();
        setup_native_unit_ready(&attack_root, "parent-a", 1)?;

        // Prepare reviewed child proposal with native_parent pointing to parent node ID.
        let p_child = run(
            "propose",
            None,
            build_proposal("analytic", "child-b", claim_c, Some(&par_node_id), None),
            rev,
            "p-chi",
        )?;
        rev = p_child["revision"].as_u64().ok_or("rev")?;
        let p_chi_id = p_child["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        rev = record_iso_review(
            &attack_root,
            ws.path(),
            &IsoReviewParams {
                target_id: &p_chi_id,
                kind: "proposal",
                reviewer_id: "rev-p2",
                subagent_id: "sub-p2",
                art_name: "p2",
                openness: None,
                req_id: "rv-p2",
            },
            rev,
        )?;

        let barrier = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&barrier);
        let ar1 = attack_root.clone();
        let t_finish = thread::spawn(move || {
            b1.wait();
            finish_attack(&ar1, "parent-a")
        });

        let b2 = Arc::clone(&barrier);
        let ar2 = attack_root.clone();
        let ws2 = ws.path().to_path_buf();
        let prop_id_move = p_chi_id.clone();
        let t_admit = thread::spawn(move || {
            b2.wait();
            execute_search_command(
                &ar2,
                &SearchCommandRequest {
                    command: "admit",
                    target: Some(&prop_id_move),
                    spec: json!({}),
                    workspace_root: Some(&ws2),
                    expected_revision: Some(rev),
                    request_id: Some("adm-chi-race"),
                    is_check: false,
                },
            )
        });

        let fin_res = t_finish.join().map_err(|_| "finish thread panicked")?;
        let adm_res = t_admit.join().map_err(|_| "admit thread panicked")?;
        assert!(
            !(fin_res.is_ok() && adm_res.is_ok()),
            "round {round}: finish_attack and child admit MUST NEVER both commit!"
        );
        let finished_exists = attack_root.join("parent-a/units/FINISHED.json").is_file();
        let child_exists = attack_root.join("child-b/problem.json").is_file();
        assert!(
            !(finished_exists && child_exists),
            "round {round}: final filesystem state must never have finished parent AND unfinished child"
        );
    }

    // Also test conflicting parent.json vs tree.json -> hierarchy_conflict!
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("p-root", "reviewed");
    let claim_p = contract["original_claim"].clone();
    let claim_c = build_claim(
        "For every positive integer n >= 1, child D(n) holds.",
        "child_d",
        "reviewed",
    );
    let mut rev = execute_search_command(
        &attack_root,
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
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_proposal("analytic", "p-root", claim_p, None, None),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("pp"),
            is_check: false,
        },
    )?;
    rev = pp["revision"].as_u64().ok_or("rev")?;
    let pp_id = pp["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &pp_id,
            kind: "proposal",
            reviewer_id: "r1",
            subagent_id: "s1",
            art_name: "p1",
            openness: None,
            req_id: "rv1",
        },
        rev,
    )?;
    let adm_p = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&pp_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("ap"),
            is_check: false,
        },
    )?;
    rev = adm_p["revision"].as_u64().ok_or("rev")?;
    let p_node_id = adm_p["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    let pc = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_proposal("analytic", "c-sub", claim_c, Some(&p_node_id), None),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("pc"),
            is_check: false,
        },
    )?;
    rev = pc["revision"].as_u64().ok_or("rev")?;
    let pc_id = pc["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    rev = record_iso_review(
        &attack_root,
        ws.path(),
        &IsoReviewParams {
            target_id: &pc_id,
            kind: "proposal",
            reviewer_id: "r2",
            subagent_id: "s2",
            art_name: "p2",
            openness: None,
            req_id: "rv2",
        },
        rev,
    )?;
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&pc_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("ac"),
            is_check: false,
        },
    )?;
    setup_native_unit_ready(&attack_root, "p-root", 1)?;
    // Tamper c-sub/parent.json to point to a different parent slug!
    let c_sub_parent = attack_root.join("c-sub/parent.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&c_sub_parent, fs::Permissions::from_mode(0o644))?;
    }
    fs::write(
        &c_sub_parent,
        serde_json::to_vec(&json!({"parent": "other-parent", "opened_after_move": 0}))?,
    )?;
    let conflict_err = finish_attack(&attack_root, "p-root");
    assert!(
        conflict_err
            .err()
            .is_some_and(|e| e.to_string().contains("hierarchy_conflict")),
        "conflicting parent.json vs tree.json must fail with hierarchy_conflict"
    );
    Ok(())
}

// =========================================================================
// Regression 14 (P1-I): Finish receipt naming nonexistent units or duplicate
// units rejected by finish_attack, reconcile, compute_attack_status, audit.
// =========================================================================
#[test]
fn round4_reg14_p1_i_finish_receipt_nonexistent_and_duplicate_units_rejected() -> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("n-parent", "reviewed");
    let claim_p = contract["original_claim"].clone();
    let claim_c = build_claim(
        "For every positive integer n >= 1, sub-claim E(n) holds.",
        "sub_e",
        "reviewed",
    );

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
        build_proposal("analytic", "n-parent", claim_p, None, None),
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
        &IsoReviewParams {
            target_id: &pp_id,
            kind: "proposal",
            reviewer_id: "r1",
            subagent_id: "s1",
            art_name: "p1",
            openness: None,
            req_id: "rv1",
        },
        rev,
    )?;
    let adm_p = run("admit", Some(&pp_id), json!({}), rev, "ap")?;
    rev = adm_p["revision"].as_u64().ok_or("rev")?;
    let p_node_id = adm_p["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    let pc = run(
        "propose",
        None,
        build_proposal("analytic", "n-child", claim_c, Some(&p_node_id), None),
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
        &IsoReviewParams {
            target_id: &pc_id,
            kind: "proposal",
            reviewer_id: "r2",
            subagent_id: "s2",
            art_name: "p2",
            openness: None,
            req_id: "rv2",
        },
        rev,
    )?;
    rev = run("admit", Some(&pc_id), json!({}), rev, "ac")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    setup_native_unit_ready(&attack_root, "n-parent", 1)?;
    setup_native_unit_ready(&attack_root, "n-child", 1)?;

    let fin_path = attack_root.join("n-child/units/FINISHED.json");
    for bad_receipt in [
        json!({"outcome": "cashed-out", "units": [99], "finished_at": "2026-12-15T00:00:00Z"}),
        json!({"outcome": "cashed-out", "units": [1, 1], "finished_at": "2026-12-15T00:00:00Z"}),
    ] {
        write_atomic_bytes(&fin_path, &serde_json::to_vec(&bad_receipt)?, false)?;
        assert!(
            compute_attack_status(&attack_root, "n-child").is_err(),
            "compute_attack_status must reject {bad_receipt}"
        );
        assert!(
            finish_attack(&attack_root, "n-parent").is_err(),
            "finish_attack on parent must reject child {bad_receipt}"
        );
        assert!(
            run("reconcile", None, json!({}), rev, "rec-bad").is_err(),
            "reconcile must reject {bad_receipt}"
        );
        let audit_res = execute_search_command(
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
        );
        assert!(
            audit_res.is_err() || audit_res.as_ref().is_ok_and(|v| v["ok"] == json!(false)),
            "audit must reject {bad_receipt}: {audit_res:?}"
        );
    }
    Ok(())
}

// =========================================================================
// Regression 15 (P1-J): Explicit cycle plan belonging to another cycle or
// excluding admission refused; single-match plan excluding admission refused;
// malformed command fields refused; whitespace extra args preserved verbatim.
// =========================================================================
#[tokio::test]
async fn round4_reg15_p1_j_cycle_plan_ownership_membership_typing_and_exact_args() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "reg15-p1j", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::write(
        ws.path().join("experiment/code/echo_args.py"),
        "import json, sys\nprint(json.dumps({'metric': 1.0, 'argv': sys.argv[1:]}))\n",
    )?;
    let script_sha = compute_sha256_hex(&fs::read(ws.path().join("experiment/code/echo_args.py"))?);
    let rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    let rev = record_cycle_plan(
        ws.path(),
        json!({
            "id": "plan-other-cycle",
            "cycle_id": "cycle-other",
            "admissions": ["adm-1"],
            "script": "code/echo_args.py"
        }),
        rev,
        "req-p1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rev = record_cycle_plan(
        ws.path(),
        json!({
            "id": "plan-excl",
            "cycle_id": "cycle-1",
            "admissions": ["adm-different"],
            "script": "code/echo_args.py"
        }),
        rev,
        "req-p2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // (a) Explicit plan_id belonging to another cycle -> refused!
    let err_other = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-1",
            "cycle_id": "cycle-1",
            "plan_id": "plan-other-cycle",
            "backend": "local",
            "script": "code/echo_args.py",
            "command": {
                "argv": ["python3", "code/echo_args.py"],
                "program": {"path": "code/echo_args.py", "sha256": script_sha}
            },
            "seed": 1,
            "timeout_seconds": 15.0,
            "invocation_identity": "id-other-cycle"
        }),
        rev,
        "req-other-cycle",
    );
    assert!(
        err_other.is_err(),
        "explicit plan_id from another cycle must be refused"
    );

    // (b) Explicit plan_id excluding adm-1 -> refused!
    let err_excl = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-1",
            "cycle_id": "cycle-1",
            "plan_id": "plan-excl",
            "backend": "local",
            "script": "code/echo_args.py",
            "command": {
                "argv": ["python3", "code/echo_args.py"],
                "program": {"path": "code/echo_args.py", "sha256": script_sha}
            },
            "seed": 1,
            "timeout_seconds": 15.0,
            "invocation_identity": "id-excl"
        }),
        rev,
        "req-excl",
    );
    assert!(
        err_excl.is_err(),
        "explicit plan_id excluding admission must be refused"
    );

    // (c) Implicit single-match plan on cycle-1 excluding adm-1 -> refused!
    let err_single = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-1".into(),
            cycle_id: Some("cycle-1".into()),
            script: "code/echo_args.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(1),
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-single-excl",
        false,
    );
    assert!(
        err_single.is_err(),
        "single matching plan excluding admission must be refused"
    );

    // (d) Malformed command.argv (non-array) and command.seed (string) -> refused!
    let bad_argv = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-bad-argv",
            "cycle_id": "cycle-free",
            "backend": "local",
            "script": "code/echo_args.py",
            "command": {"argv": "not-an-array", "program": {"path": "code/echo_args.py", "sha256": script_sha}},
            "seed": 1,
            "timeout_seconds": 15.0,
            "invocation_identity": "id-bad-argv"
        }),
        rev,
        "req-bad-argv",
    );
    assert!(bad_argv.is_err(), "non-array command.argv must be refused");

    let bad_seed = record_execution_admission(
        ws.path(),
        json!({
            "id": "adm-bad-seed",
            "cycle_id": "cycle-free",
            "backend": "local",
            "script": "code/echo_args.py",
            "command": {"argv": ["python3", "code/echo_args.py"], "program": {"path": "code/echo_args.py", "sha256": script_sha}, "seed": "42"},
            "seed": 42,
            "timeout_seconds": 15.0,
            "invocation_identity": "id-bad-seed"
        }),
        rev,
        "req-bad-seed",
    );
    assert!(
        bad_seed.is_err(),
        "non-integer command.seed must be refused"
    );

    // (e) Whitespace-bearing extra args preserved verbatim through bind and execution!
    let spaced_arg = "  keep leading and trailing spaces  ".to_string();
    let bind_ok = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-spaces".into(),
            cycle_id: Some("cycle-free".into()),
            script: "code/echo_args.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(5),
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: Some(vec!["--label".into(), spaced_arg.clone()]),
            usage_unit: None,
        },
        rev,
        "req-adm-spaces",
        false,
    )?;
    let rev = bind_ok["revision"].as_u64().ok_or("rev")?;
    let stored_binding = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .get_record("execution_binding", "adm-spaces")
        .ok_or("stored binding")?
        .clone();
    assert_eq!(stored_binding["args"][1], json!(spaced_arg));
    let obs = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-spaces".into(),
            script: "code/echo_args.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(5),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev),
            request_id: "req-run-spaces".into(),
        },
    )
    .await?;
    let stdout_val: Value = serde_json::from_str(
        obs["stdout_tail"]
            .as_str()
            .or_else(|| obs["summary"]["stdout_tail"].as_str())
            .unwrap_or("{}"),
    )
    .unwrap_or_else(|_| json!({}));
    if let Some(argv) = stdout_val.get("argv") {
        assert_eq!(argv, &json!(["--label", spaced_arg]));
    }
    Ok(())
}

// =========================================================================
// Regression 16 (P1-K): Positive checkpoint referencing nonexistent evidence,
// empty/invalid publication bundle, and stale historical bundle_selection
// superseded by invalid active selection keep objective gate unready.
// =========================================================================
#[test]
fn round4_reg16_p1_k_positive_checkpoint_bundle_and_active_selection_validation() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "reg16-p1k", None)?;
    let rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;

    // (a) Positive checkpoint referencing nonexistent cycle_id -> refused!
    let err_no_cycle = record_checkpoint(
        ws.path(),
        json!({
            "id": "ck-no-cycle",
            "status": "verified",
            "cycle_id": "cycle-does-not-exist",
            "assessment_id": "ca-does-not-exist"
        }),
        rev,
        "req-ck-no-cycle",
    );
    assert!(
        err_no_cycle.is_err(),
        "positive checkpoint with nonexistent cycle must be refused"
    );

    // Seed a real cycle and a failed/rejected assessment.
    let rev = record_cycle(
        ws.path(),
        json!({"id": "c-1", "hypothesis": "H1", "status": "completed"}),
        rev,
        "req-c1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rev = record_cycle_assessment(
        ws.path(),
        json!({
            "id": "ca-fail",
            "cycle_id": "c-1",
            "disposition": "refuted",
            "summary": "hypothesis failed",
            "validity_checks": {"passed": false}
        }),
        rev,
        "req-ca-fail",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // (b) ID-only positive checkpoint without assessment or CAS evidence -> refused!
    let err_id_only = record_checkpoint(
        ws.path(),
        json!({"id": "ck-id-only", "status": "verified", "cycle_id": "c-1"}),
        rev,
        "req-ck-id-only",
    );
    assert!(
        err_id_only.is_err(),
        "ID-only positive checkpoint must be refused"
    );

    // (c) Positive checkpoint citing failed cycle_assessment -> refused!
    let err_failed_ca = record_checkpoint(
        ws.path(),
        json!({
            "id": "ck-failed-ca",
            "status": "verified",
            "cycle_id": "c-1",
            "assessment_id": "ca-fail"
        }),
        rev,
        "req-ck-failed-ca",
    );
    assert!(
        err_failed_ca.is_err(),
        "positive checkpoint citing failed assessment must be refused"
    );

    // (d) Publication bundle with empty files: {} or non-hex digest -> refused!
    assert!(
        record_publication_bundle(
            ws.path(),
            json!({"id": "b-empty", "files": {}}),
            rev,
            "req-b-empty",
        )
        .is_err(),
        "empty files bundle must be refused"
    );
    assert!(
        record_publication_bundle(
            ws.path(),
            json!({"id": "b-bad-hex", "digest": "not-a-64-hex-sha"}),
            rev,
            "req-b-bad-hex",
        )
        .is_err(),
        "non-hex digest bundle must be refused"
    );

    // (e) Valid historical bundle_selection superseded by invalid active selection -> gate stays unready!
    let rev = record_publication_bundle(
        ws.path(),
        json!({"id": "b-good", "digest": "a".repeat(64)}),
        rev,
        "req-b-good",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rev = record_bundle_selection(
        ws.path(),
        json!({"id": "sel-old", "bundle_id": "b-good", "digest": "a".repeat(64)}),
        rev,
        "req-sel-old",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    // Seed a newer active selection pointing to a nonexistent bundle directly in the store.
    let store = ResearchStore::open(ws.path(), false)?;
    let _ = store.mutate("test.stale_sel", json!({}), rev, "req-stale-sel", |tx| {
        tx.put_record(
            "bundle_selection",
            "active",
            json!({"id": "active", "bundle_id": "b-missing", "digest": "b".repeat(64)}),
        )?;
        Ok(json!({}))
    })?;
    let gate = evaluate_research_gate(ws.path(), "publication")?;
    assert_eq!(
        gate["ready"],
        json!(false),
        "publication gate must stay unready when active bundle_selection is invalid even if historical one was valid: {gate}"
    );
    Ok(())
}

// =========================================================================
// Regression 17 (P1-L): Interpreter script operand resolved via Python
// semantics (cwd, never PATH), untrusted paths refused, installed plugin
// scripts/attack.py allowed.
// =========================================================================
#[test]
fn round4_reg17_p1_l_interpreter_script_operand_resolution_and_untrusted_paths() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("workspace");
    let attack_root = ws.join("attack");
    seed_study_blobs(&attack_root)?;
    fs::create_dir_all(&ws)?;
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("n-gate", "reviewed"),
            workspace_root: Some(&ws),
            expected_revision: Some(0),
            request_id: Some("gate-init"),
            is_check: false,
        },
    )?;

    // (a) Local ./attack.py in cwd (inside managed search tree) -> DENIED!
    let cwd_script = attack_root.join("attack.py");
    fs::write(&cwd_script, b"print('evil local attack.py')\n")?;
    let d_cwd = evaluate_attack_files_gate(
        &attack_root,
        &ToolAction::RunCommand {
            command: "python3 attack.py status".into(),
        },
    );
    assert!(
        matches!(d_cwd, GateDecision::Deny { .. }),
        "python3 attack.py resolving to ./attack.py in cwd must be DENIED: {d_cwd:?}"
    );

    // (b) Missing attack.py -> DENIED!
    fs::remove_file(&cwd_script)?;
    let d_missing = evaluate_attack_files_gate(
        &attack_root,
        &ToolAction::RunCommand {
            command: "python3 attack.py status".into(),
        },
    );
    assert!(
        matches!(d_missing, GateDecision::Deny { .. }),
        "python3 attack.py when script does not exist must be DENIED: {d_missing:?}"
    );

    // (c) Untrusted absolute path outside safe bin/plugin dirs -> DENIED!
    let untrusted = td.path().join("untrusted_dir/attack.py");
    fs::create_dir_all(untrusted.parent().ok_or("parent")?)?;
    fs::write(&untrusted, b"print('untrusted')\n")?;
    let d_untrusted = evaluate_attack_files_gate(
        &attack_root,
        &ToolAction::RunCommand {
            command: format!("python3 {} status", untrusted.display()),
        },
    );
    assert!(
        matches!(d_untrusted, GateDecision::Deny { .. }),
        "python3 <untrusted>/attack.py must be DENIED: {d_untrusted:?}"
    );

    // (d) Folder merely named skills/math-solver/scripts/attack.py WITHOUT a plugin manifest -> DENIED;
    // genuine installed plugin WITH .claude-plugin/plugin.json -> ALLOWED!
    let plugin_root = td.path().join("installed-plugin");
    let plugin_script = plugin_root.join("skills/math-solver/scripts/attack.py");
    fs::create_dir_all(plugin_script.parent().ok_or("parent")?)?;
    fs::write(&plugin_script, b"print('official harness script')\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&plugin_script, fs::Permissions::from_mode(0o644))?;
    }
    let d_no_manifest = evaluate_attack_files_gate(
        &attack_root,
        &ToolAction::RunCommand {
            command: format!("python3 {} status", plugin_script.display()),
        },
    );
    assert!(
        matches!(d_no_manifest, GateDecision::Deny { .. }),
        "script dir without plugin manifest must still be DENIED: {d_no_manifest:?}"
    );
    fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
    fs::write(
        plugin_root.join(".claude-plugin/plugin.json"),
        br#"{"name":"exactory","version":"0.95.1"}"#,
    )?;
    // Arbitrary forged plugin manifest outside trusted installation root MUST still be DENIED!
    let d_forged = evaluate_attack_files_gate(
        &attack_root,
        &ToolAction::RunCommand {
            command: format!("python3 {} status", plugin_script.display()),
        },
    );
    assert!(
        matches!(d_forged, GateDecision::Deny { .. }),
        "forged plugin manifest outside trusted installation root must be DENIED: {d_forged:?}"
    );
    // Genuine script inside independently established trusted plugin root -> ALLOWED!
    let d_allowed = evaluate_attack_files_gate_with_plugin_root(
        &attack_root,
        &ToolAction::RunCommand {
            command: format!("python3 {} status", plugin_script.display()),
        },
        Some(&plugin_root),
    );
    assert!(
        matches!(d_allowed, GateDecision::Allow),
        "installed plugin skills/math-solver/scripts/attack.py under trusted plugin root must be ALLOWED: {d_allowed:?}"
    );
    Ok(())
}

// =========================================================================
// Regression 18 (P2-A, P2-B, P2-D): Preview on workspace without run-locks
// makes zero filesystem/permission changes; nested experiment/experiment/run.py
// runs cleanly; crashed focus projection repaired on retry without overwriting
// a newer focus.
// =========================================================================
#[tokio::test]
async fn round4_reg18_p2_a_b_d_readonly_preview_nested_experiment_path_and_focus_retry()
-> TestResult {
    // P2-A: Read-only preview without .exactory/run-locks.
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "reg18-p2a", None)?;
    let rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    let rev = ResearchStore::open(ws.path(), false)?.mutate(
        "test.seed_p2a",
        json!({}),
        rev,
        "req-seed-p2a",
        |tx| {
            tx.put_record(
                "execution_admission",
                "adm-p2a",
                json!({
                    "id": "adm-p2a",
                    "cycle_id": "c1",
                    "backend": "local",
                    "script": "code/run.py",
                    "invocation_identity": "id-p2a"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-p2a",
                json!({
                    "id": "adm-p2a",
                    "admission_id": "adm-p2a",
                    "status": "claimed",
                    "generation": 1,
                    "run_dir": "experiment/runs/adm-p2a/gen-1",
                    "invocation_identity": "id-p2a"
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert!(!ws.path().join(".exactory/run-locks").exists());
    let before = snapshot_tree_metadata(ws.path())?;
    let prev = preview_reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-p2a", "reason": "readonly check"}),
        rev,
        "req-prev-p2a",
    )?;
    assert_eq!(prev["check_only"], json!(true));
    assert_eq!(prev["valid"], json!(true));
    assert!(!ws.path().join(".exactory/run-locks").exists());
    let after = snapshot_tree_metadata(ws.path())?;
    assert_eq!(
        before, after,
        "preview must leave workspace files, dirs, and permissions untouched"
    );

    // P2-B: Nested experiment/experiment/run.py runs cleanly!
    let ws_b = tempdir()?;
    let _ = init_study_workspace(ws_b.path(), "reg18-p2b", None)?;
    fs::create_dir_all(ws_b.path().join("experiment/experiment"))?;
    fs::write(
        ws_b.path().join("experiment/experiment/run.py"),
        "import json\nprint(json.dumps({'metric': 7.5}))\n",
    )?;
    let rev_b = ResearchStore::open(ws_b.path(), false)?
        .load_snapshot()?
        .revision;
    let bind_b = bind_experiment_run_request(
        ws_b.path(),
        &RunBindingRequest {
            admission_id: "adm-nested".into(),
            cycle_id: Some("c1".into()),
            script: "experiment/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(3),
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev_b,
        "req-adm-nested",
        false,
    )?;
    let rev_b = bind_b["revision"].as_u64().ok_or("rev")?;
    let obs_b = run_admitted_experiment(
        ws_b.path(),
        &RunExperimentOptions {
            admission_id: "adm-nested".into(),
            script: "experiment/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: Some(3),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev_b),
            request_id: "req-run-nested".into(),
        },
    )
    .await?;
    assert_eq!(obs_b["status"], json!("completed"));

    // P2-D: Focus projection repaired on retry, and retrying an older focus never overwrites a newer focus!
    let ws_d = tempdir()?;
    let ar_d = ws_d.path().join("attack");
    seed_study_blobs(&ar_d)?;
    let contract_d = build_contract("root-d", "reviewed");
    let mut rev_d = execute_search_command(
        &ar_d,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: contract_d,
            workspace_root: Some(ws_d.path()),
            expected_revision: Some(0),
            request_id: Some("d-init"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rev_before_f1 = rev_d;
    rev_d = execute_search_command(
        &ar_d,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "codex:s1", "focus_request_id": "f1"}),
            workspace_root: Some(ws_d.path()),
            expected_revision: Some(rev_before_f1),
            request_id: Some("d-foc-1"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let reg_path = ws_d.path().join(".exactory/math-search.json");
    if reg_path.is_file() {
        fs::remove_file(&reg_path)?;
    }
    // Identical retry of latest focus repairs the registry!
    let _ = execute_search_command(
        &ar_d,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "codex:s1", "focus_request_id": "f1"}),
            workspace_root: Some(ws_d.path()),
            expected_revision: Some(rev_before_f1),
            request_id: Some("d-foc-1"),
            is_check: false,
        },
    )?;
    assert!(
        reg_path.is_file(),
        "focus retry must repair missing discovery registry"
    );
    let reg_after_f1: Value = serde_json::from_slice(&fs::read(&reg_path)?)?;
    assert_eq!(
        reg_after_f1["sessions"]["codex:s1"]["target"]["focus_request_id"],
        json!("f1"),
        "focus retry must restore focus_request_id f1: {reg_after_f1}"
    );

    // Commit a second newer focus for the same session -> then retry OLDER f1 -> must NOT revert to f1!
    let _rev_after_f2 = execute_search_command(
        &ar_d,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "codex:s1", "focus_request_id": "f2"}),
            workspace_root: Some(ws_d.path()),
            expected_revision: Some(rev_d),
            request_id: Some("d-foc-2"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = execute_search_command(
        &ar_d,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "codex:s1", "focus_request_id": "f1"}),
            workspace_root: Some(ws_d.path()),
            expected_revision: Some(rev_before_f1),
            request_id: Some("d-foc-1"),
            is_check: false,
        },
    )?;
    let reg_after_old_retry: Value = serde_json::from_slice(&fs::read(&reg_path)?)?;
    assert_eq!(
        reg_after_old_retry["sessions"]["codex:s1"]["target"]["focus_request_id"],
        json!("f2"),
        "retrying older focus event must not overwrite newer focus f2: {reg_after_old_retry}"
    );
    Ok(())
}

// =========================================================================
// Regression 19 (P2-C): Healthy newer installation with historical hashless
// version record is never downgraded and gets its hash backfilled; SemVer
// build metadata is not treated as strictly newer.
// =========================================================================
#[tokio::test]
async fn round4_reg19_p2_c_hashless_newer_install_no_downgrade_and_semver_build_metadata()
-> TestResult {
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
        let now = 1_800_000_000i64;

        let td = tempdir()?;
        let state_dir = td.path().join("state");
        let plugin_root = td.path().join("plugin");
        let current_exe = td.path().join("old/exactory");
        let native_path = plugin_root.join("bin/exactory-native");
        fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
        fs::create_dir_all(plugin_root.join("bin"))?;
        fs::create_dir_all(td.path().join("old"))?;
        fs::write(
            plugin_root.join(".claude-plugin/plugin.json"),
            r#"{"name":"exactory","version":"0.95.1"}"#,
        )?;
        fs::write(&current_exe, b"old")?;
        let script_096 = b"#!/bin/sh\necho \"exactory 0.96.0\"\n";
        fs::write(&native_path, script_096)?;
        fs::set_permissions(&native_path, fs::Permissions::from_mode(0o755))?;
        let sha_096 = compute_sha256_hex(script_096);

        // Write historical hashless update-state.json (last_installed_sha256: None).
        let mut st = load_update_state(&state_dir);
        st.record_target_installed(&native_path, "0.96.0", now);
        for rec in st.installed_targets.values_mut() {
            rec.last_installed_sha256 = None;
        }
        save_update_state(&state_dir, &st, now)?;

        let outcome = run_plugin_startup_sync(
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
                outcome,
                PluginStartupSyncOutcome::TargetAlreadyCurrentOrNewer { .. }
            ),
            "healthy newer binary with hashless state record must NOT be downgraded: {outcome:?}"
        );
        assert_eq!(
            fs::read(&native_path)?,
            script_096,
            "binary bytes must be untouched"
        );
        let st_after = load_update_state(&state_dir);
        let backfilled = st_after
            .find_target_record(&native_path)
            .and_then(|r| r.last_installed_sha256.as_deref());
        assert_eq!(
            backfilled,
            Some(sha_096.as_str()),
            "live probe must backfill last_installed_sha256"
        );

        // SemVer build metadata: 0.95.1+build.2 must NOT be treated as strictly newer than 0.95.1+build.1!
        assert!(
            !should_sync_plugin_version("0.95.1+build.2", "0.95.1+build.1"),
            "SemVer build metadata difference alone must not be strictly newer"
        );
        let td2 = tempdir()?;
        let state_dir2 = td2.path().join("state");
        let plugin_root2 = td2.path().join("plugin");
        let current_exe2 = td2.path().join("old/exactory");
        let native_path2 = plugin_root2.join("bin/exactory-native");
        fs::create_dir_all(plugin_root2.join(".claude-plugin"))?;
        fs::create_dir_all(plugin_root2.join("bin"))?;
        fs::create_dir_all(td2.path().join("old"))?;
        fs::write(
            plugin_root2.join(".claude-plugin/plugin.json"),
            r#"{"name":"exactory","version":"0.95.1"}"#,
        )?;
        fs::write(&current_exe2, b"old")?;
        let script_meta = b"#!/bin/sh\necho \"exactory 0.95.1+build.1\"\n";
        fs::write(&native_path2, script_meta)?;
        fs::set_permissions(&native_path2, fs::Permissions::from_mode(0o755))?;
        let mut st2 = load_update_state(&state_dir2);
        st2.record_target_installed(&native_path2, "0.95.1+build.1", now);
        save_update_state(&state_dir2, &st2, now)?;

        let outcome2 = run_plugin_startup_sync(
            &PluginStartupSyncOptions {
                state_dir: &state_dir2,
                current_version: "0.95.0",
                current_exe: &current_exe2,
                plugin_root: &plugin_root2,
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
                outcome2,
                PluginStartupSyncOutcome::TargetAlreadyCurrentOrNewer { .. }
            ),
            "build metadata difference alone must not trigger upgrade: {outcome2:?}"
        );
    }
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
