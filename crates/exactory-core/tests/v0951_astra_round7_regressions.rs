#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use exactory_core::error::CoreError;
use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, RunBindingRequest, RunExperimentOptions,
    bind_experiment_run_request, preview_reconcile_experiment_run, reconcile_experiment_run,
    record_execution_admission, run_admitted_experiment,
};
use exactory_core::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use exactory_core::gates::{GateDecision, ToolAction, evaluate_attack_files_gate_with_plugin_root};
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    AttestationLookup, AttestationResolver, LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest,
    WorkspaceAttestationResolver, execute_search_command, execute_search_command_in_verifier_dir,
    execute_search_command_with_delivery_hook_in_verifier_dir,
    is_native_acceptance_eligible_for_credit, is_native_attempt_resolved,
};
use exactory_core::problem::{
    init_problem_workspace, record_problem_attempt_in_verifier_dir, record_problem_statement,
};
use exactory_core::problem_v7::validate_auxiliary_claims_in_verifier_dir;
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

fn build_contract(root_slug: &str, statement: &str, proof_policy: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": statement,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": proof_policy,
            "scope": {"kind": "named", "name": "round7_regression"}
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
        "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    });
    if let Some(r) = route
        && let Some(obj) = prop.as_object_mut()
    {
        obj.insert("route".into(), r);
    }
    prop
}

fn write_lean_step_evidence_for_outcome(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
    outcome: &str,
    claim: &Value,
    verifier_dir: &Path,
) -> Result<(String, Value), Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step_name);
    fs::create_dir_all(&step_dir)?;
    let claim_statement = claim
        .get("statement")
        .and_then(Value::as_str)
        .or_else(|| claim.as_str())
        .unwrap_or("");
    let assumption_ids = claim
        .get("assumption_ids")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let (formal_target, main_lean) = if outcome == "counterexample" {
        (
            json!({
                "outcome": "counterexample",
                "module": "Main",
                "declaration": "verified_prop",
                "proposition": "∃ n : Nat, n + 1 = 0",
                "claim_statement": claim_statement,
                "assumption_ids": assumption_ids
            }),
            "theorem verified_prop : Not (∃ n : Nat, n + 1 = 0) := by\n  rintro ⟨n, h⟩\n  exact Nat.succ_ne_zero n h\n",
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
                exactory_core::math_search::StepVerifyKind::Lean,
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

fn write_lean_step_evidence(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
    claim: &Value,
    verifier_dir: &Path,
) -> Result<(String, Value), Box<dyn Error>> {
    write_lean_step_evidence_for_outcome(attack_root, slug, step_name, "proof", claim, verifier_dir)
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

fn init_problem_with_openai_route(ws: &Path, statement: &str) -> Result<u64, Box<dyn Error>> {
    let mut rev = init_problem_workspace(
        ws,
        json!({
            "slug": "round7-ws",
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
            "title": "Round 7 target",
            "area": "math.CO",
            "statement": statement,
            "assumption_ids": ["A1"],
            "resolution_criteria": "Prove P(n) for every positive integer n >= 1 or construct an explicit finite counterexample.",
            "neighbours": [],
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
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
    rev = set_review_budget(ws, Some(200), "round7", rev, "p-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(rev)
}

fn init_attack_with_root_node(
    att: &Path,
    ws: Option<&Path>,
    prob_rev: Option<&mut u64>,
    slug: &str,
    statement: &str,
    proof_policy: &str,
) -> Result<(u64, String, Value), Box<dyn Error>> {
    seed_study_blobs(att)?;
    let contract = build_contract(slug, statement, proof_policy);
    let claim = contract["original_claim"].clone();
    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req: &str| {
        execute_search_command(
            att,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: ws,
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
        )
    };
    let mut rev = run("init", None, contract, 0, "init-att")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let prop = run(
        "propose",
        None,
        build_proposal("direct", slug, claim.clone(), None, None),
        rev,
        "prop-root",
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let pid = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    if let (Some(ws_path), Some(prev)) = (ws, prob_rev) {
        let (r_rv, _) = record_ws_attested_review(
            att,
            ws_path,
            prev,
            WsReviewSpec {
                target_id: &pid,
                kind: "proposal",
                tag: "init-prop",
                openness: None,
            },
            rev,
        )?;
        rev = r_rv;
    } else {
        rev = run(
            "review",
            None,
            json!({
                "target_id": pid,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {"id": "local-rev-prop", "subagent_id": "local-sub-prop", "attestation_id": "local-review:prop"},
                "findings": {"statement": "ok"}
            }),
            rev,
            "rv-init-prop",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
    }
    let adm = run("admit", Some(&pid), json!({}), rev, "adm-root")?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
    rev = run(
        "begin",
        Some(&nid),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok((rev, nid, claim))
}

struct WsReviewSpec<'a> {
    target_id: &'a str,
    kind: &'a str,
    tag: &'a str,
    openness: Option<&'a str>,
}

fn record_ws_attested_review(
    att: &Path,
    ws: &Path,
    prob_rev: &mut u64,
    spec: WsReviewSpec<'_>,
    rev: u64,
) -> Result<(u64, String), Box<dyn Error>> {
    let WsReviewSpec {
        target_id,
        kind,
        tag,
        openness,
    } = spec;
    let pkt = execute_search_command(
        att,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(target_id),
            spec: json!({}),
            workspace_root: Some(ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let is_ckpt = target_id.starts_with("checkpoint-");
    let pkt_sha = if is_ckpt {
        pkt["checkpoint_sha256"]
            .as_str()
            .ok_or("ckpt sha")?
            .to_string()
    } else {
        pkt["packet_sha256"].as_str().ok_or("pkt sha")?.to_string()
    };
    let asg_id = format!("asg-{tag}");
    let run_id = format!("run-{tag}");
    let mut ctx = json!({
        "objective_id": "objective-000001",
        "contract_digest": pkt["contract_digest"],
        "target_id": target_id,
        "packet_sha256": pkt_sha,
        "native_packet": pkt["packet"]
    });
    if is_ckpt {
        ctx["checkpoint_sha256"] = json!(pkt_sha);
    }
    let role = if kind == "proposal" {
        "native_math"
    } else {
        "result"
    };
    *prob_rev = create_review_assignment(
        ws,
        json!({
            "id": asg_id,
            "route_id": "route-openai",
            "dossier_id": "stmt-1",
            "role": role,
            "reviewer_id": format!("rev-{tag}"),
            "author_id": "author-1",
            "context": ctx
        }),
        *prob_rev,
        &format!("ca-{tag}"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let store = ResearchStore::open(ws, false)?;
    let mut out_doc = json!({
        "decision": "approve",
        "objective_id": "objective-000001",
        "contract_digest": pkt["contract_digest"],
        "target_id": target_id,
        "packet_sha256": pkt_sha,
        "reviewer_id": format!("rev-{tag}"),
        "blocking_objections": []
    });
    if is_ckpt {
        out_doc["checkpoint_sha256"] = json!(pkt_sha);
        if let Some(ft) = pkt
            .pointer("/packet/result_candidate/formal_target")
            .filter(|v| !v.is_null())
            && let Some(dig) = ft.get("formal_target_digest").and_then(Value::as_str)
        {
            out_doc["formal_correspondence"] = json!({
                "approved": true,
                "formal_target_digest": dig,
                "assumption_ids": ft.get("assumption_ids").cloned().unwrap_or_else(|| json!([]))
            });
        }
    }
    if let Some(op) = openness {
        out_doc["findings"] = json!({"openness": {"outcome": op}});
    }
    let out_ref = store
        .build_artifact_store()
        .put_bytes(&serde_json::to_vec(&out_doc)?, "application/json")?;
    *prob_rev = record_review_run(
        ws,
        json!({
            "id": run_id,
            "assignment_id": asg_id,
            "status": "completed",
            "output": out_ref,
            "usage": {},
            "context_evidence": build_verified_context_evidence()
        }),
        *prob_rev,
        &format!("rr-{tag}"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let mut findings = json!({"statement": "ok"});
    if let Some(op) = openness {
        findings["openness"] = json!({"outcome": op});
    }
    let review_spec = json!({
        "target_id": target_id,
        "kind": kind,
        "decision": "approve",
        "blocking_objections": [],
        "reviewer": {
            "id": format!("rev-{tag}"),
            "subagent_id": format!("sub-{tag}"),
            "attestation_id": format!("review-assignment:{asg_id}")
        },
        "findings": findings
    });
    let rev_out = execute_search_command(
        att,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: review_spec,
            workspace_root: Some(ws),
            expected_revision: Some(rev),
            request_id: Some(&format!("rev-{tag}")),
            is_check: false,
        },
    )?;
    let next_rev = rev_out["revision"].as_u64().ok_or("rev")?;
    let review_id = rev_out["result"]["review_id"]
        .as_str()
        .ok_or("review_id")?
        .to_string();
    Ok((next_rev, review_id))
}

fn write_isolated_review_artifact(
    base_dir: &Path,
    subdir: &str,
    filename: &str,
    payload: &Value,
) -> Result<String, Box<dyn Error>> {
    let dir = base_dir.join(subdir);
    fs::create_dir_all(&dir)?;
    let rel = format!("{subdir}/{filename}");
    write_atomic_bytes(
        &base_dir.join(&rel),
        &serde_json::to_vec_pretty(payload)?,
        false,
    )?;
    Ok(rel)
}

fn make_bind_req(
    admission_id: &str,
    cycle_id: &str,
    script: &str,
    backend: &str,
) -> RunBindingRequest {
    RunBindingRequest {
        admission_id: admission_id.into(),
        cycle_id: Some(cycle_id.into()),
        script: script.into(),
        backend: backend.into(),
        timeout_seconds: 15.0,
        seed: Some(1),
        inputs: Vec::new(),
        declared_outputs: None,
        outputs: None,
        metric_output: None,
        interpreter: None,
        args: None,
        usage_unit: None,
    }
}

fn make_run_opts(
    admission_id: &str,
    script: &str,
    rev: Option<u64>,
    req: &str,
) -> RunExperimentOptions {
    RunExperimentOptions {
        admission_id: admission_id.into(),
        script: script.into(),
        backend: "local".into(),
        timeout_seconds: 15.0,
        seed: Some(1),
        stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        expected_revision: rev,
        request_id: req.into(),
    }
}

// =========================================================================
// 1. P0-1: Open-attempt root conflicts, disproved dependencies, and 2-cycles
//    cannot earn parent resolved / foothold / obstruction / auxiliary credit.
// =========================================================================
#[test]
fn round7_p0_1_open_attempt_conflicts_and_disproved_deps_block_parent_credit() -> TestResult {
    let stmt = "For every positive integer n >= 1, property P(n) holds.";

    // --- Subcase A: Open attempt with opposing root proof + counterexample ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws");
        let att = td.path().join("att");
        seed_study_blobs(&att)?;
        let mut prob_rev = init_problem_with_openai_route(&ws, stmt)?;
        let (mut rev, nid1, root_claim) = init_attack_with_root_node(
            &att,
            Some(&ws),
            Some(&mut prob_rev),
            "root-a",
            stmt,
            "lean-kernel",
        )?;
        let (dig_s1, ft_s1) =
            write_lean_step_evidence(&att, "root-a", "s1", &root_claim, &verifier_dir)?;
        let ck1 = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&nid1),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": "obligation-000001",
                    "claim": root_claim,
                    "formal_target": ft_s1,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "outcome": "proof",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_s1],
                    "summary": "Root Lean proof"
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ck1"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = ck1["revision"].as_u64().ok_or("rev")?;
        let ck1_id = ck1["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck1")?
            .to_string();
        let (r3, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &ck1_id,
                kind: "result",
                tag: "a1",
                openness: None,
            },
            rev,
        )?;
        rev = r3;
        let acc1 = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&ck1_id),
                spec: json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("acc1"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = acc1["revision"].as_u64().ok_or("rev")?;
        let acc1_id = acc1["result"]["acceptance_id"]
            .as_str()
            .ok_or("acc1")?
            .to_string();

        // Passing control BEFORE conflict: deliver open attempt -> eligible for resolved, foothold, and formally_checked!
        let del_ok = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-ok"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = del_ok["revision"].as_u64().ok_or("rev")?;
        let dig_ok = del_ok["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();
        let store = ResearchStore::open(&ws, false)?;
        let snap_ok = store.load_snapshot()?;
        prob_rev = snap_ok.revision;
        let native_ok = snap_ok
            .get_record("native_attempt", &dig_ok)
            .ok_or("native")?;
        assert_eq!(native_ok["state"]["root_resolution_eligible"], json!(true));
        assert_eq!(native_ok["acceptances"][0]["witness_eligible"], json!(true));
        assert!(is_native_attempt_resolved(native_ok));

        prob_rev = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {
                    "native_attempt_digest": dig_ok,
                    "applicability": "direct"
                },
                "outcomes": {
                    "resolved": true,
                    "footholds": [{"claim": "Root proof", "evidence": {"kind": "acceptance", "acceptance_id": acc1_id}}]
                }
            }),
            prob_rev,
            "pa-ok",
            Some(&verifier_dir),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let artifacts = store.build_artifact_store();
        let aux_claim = json!([{
            "id": "aux-root",
            "statement": stmt,
            "assumption_ids": ["A1"],
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
            "support_ref": {"kind": "result", "id": acc1_id},
            "verification_standing": "formally_checked",
            "falsification_audit": null
        }]);
        validate_auxiliary_claims_in_verifier_dir(
            &aux_claim,
            &store.load_snapshot()?,
            &artifacts,
            Some(&verifier_dir),
        )?;

        // Now accept a counterexample on the SAME root obligation -> root is CONFLICTED!
        let (dig_s2, ft_s2) = write_lean_step_evidence_for_outcome(
            &att,
            "root-a",
            "s2",
            "counterexample",
            &root_claim,
            &verifier_dir,
        )?;
        let ck2 = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&nid1),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": "obligation-000001",
                    "claim": root_claim,
                    "formal_target": ft_s2,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-2"},
                    "outcome": "counterexample",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_s2],
                    "summary": "Root Lean counterexample"
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ck2"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = ck2["revision"].as_u64().ok_or("rev")?;
        let ck2_id = ck2["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck2")?
            .to_string();
        let (r5, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &ck2_id,
                kind: "result",
                tag: "a2",
                openness: None,
            },
            rev,
        )?;
        rev = r5;
        rev = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&ck2_id),
                spec: json!({"outcome": "counterexample", "classification": "analytical", "standard": "lean-kernel"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("acc2"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let del_conf = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-conf"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        let dig_conf = del_conf["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();
        let snap_conf = store.load_snapshot()?;
        prob_rev = snap_conf.revision;
        let native_conf = snap_conf
            .get_record("native_attempt", &dig_conf)
            .ok_or("native")?;
        assert_eq!(
            native_conf["state"]["root_resolution_eligible"],
            json!(false)
        );
        for a in native_conf["acceptances"].as_array().ok_or("accs")? {
            assert_eq!(a["witness_eligible"], json!(false));
        }
        assert!(!is_native_attempt_resolved(native_conf));

        let err_res = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-conf-res",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig_conf, "applicability": "direct"},
                "outcomes": {"resolved": true}
            }),
            prob_rev,
            "pa-conf-res",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("conflicted attempt must not record resolved: true")?;
        assert!(
            err_res
                .to_string()
                .contains("problem_attempt_outcome_mismatch"),
            "unexpected error: {err_res}"
        );

        let err_fh = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-conf-fh",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig_conf, "applicability": "direct"},
                "outcomes": {
                    "resolved": false,
                    "footholds": [{"claim": "Conflicted proof", "evidence": {"kind": "acceptance", "acceptance_id": acc1_id}}]
                }
            }),
            prob_rev,
            "pa-conf-fh",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("conflicted acceptance must not earn foothold credit")?;
        assert!(
            err_fh.to_string().contains("foothold acceptance"),
            "unexpected error: {err_fh}"
        );

        // Recording resolved: false with no ineligible footholds succeeds cleanly.
        record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-conf-open",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig_conf, "applicability": "direct"},
                "outcomes": {"resolved": false, "footholds": []}
            }),
            prob_rev,
            "pa-conf-open",
            Some(&verifier_dir),
        )?;

        // Auxiliary formally_checked claim citing conflicted native attempt or acceptance MUST fail!
        let snap_after = store.load_snapshot()?;
        for sup_id in [dig_conf.as_str(), acc1_id.as_str()] {
            let bad_aux = json!([{
                "id": "aux-bad",
                "statement": stmt,
                "strength_class": "strong_local",
                "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
                "support_ref": {"kind": "result", "id": sup_id},
                "verification_standing": "formally_checked",
                "falsification_audit": null
            }]);
            let err = validate_auxiliary_claims_in_verifier_dir(
                &bad_aux,
                &snap_after,
                &artifacts,
                Some(&verifier_dir),
            )
            .err()
            .ok_or("conflicted acceptance must not pass formally_checked")?;
            assert!(
                err.to_string().contains("formal_proof_ineligible"),
                "expected formal_proof_ineligible for {sup_id}, got: {err}"
            );
        }
    }

    // --- Subcase B: Root proof depending on lemma whose obligation is later disproved ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let ws = td.path().join("ws");
        let att = td.path().join("att");
        seed_study_blobs(&att)?;
        let mut prob_rev = init_problem_with_openai_route(&ws, stmt)?;
        let (mut rev, nid_rt, root_claim) = init_attack_with_root_node(
            &att,
            Some(&ws),
            Some(&mut prob_rev),
            "root-b",
            stmt,
            "lean-kernel",
        )?;
        // Retreat root node first so we can work on lemma node, then return to root node.
        rev = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "retreat",
                target: Some(&nid_rt),
                spec: json!({"criterion_id": "switch methods", "reason": "Prove auxiliary lemma first"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ret-rt-0"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let lem_claim = json!({
            "statement": "Auxiliary lemma L holds for every positive integer n >= 1.",
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": "lean-kernel",
            "scope": {"kind": "named", "name": "lemma_l"}
        });
        let lem_prop = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "propose",
                target: None,
                spec: build_proposal("lemma", "lem-l", lem_claim.clone(), Some(&nid_rt), None),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("prop-lem"),
                is_check: false,
            },
        )?;
        rev = lem_prop["revision"].as_u64().ok_or("rev")?;
        let lem_pid = lem_prop["result"]["proposal_id"]
            .as_str()
            .ok_or("lem_pid")?
            .to_string();
        let lem_ob_id = lem_prop["result"]["obligation_id"]
            .as_str()
            .ok_or("lem_ob")?
            .to_string();
        let (rl_rv, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &lem_pid,
                kind: "proposal",
                tag: "bp-lem",
                openness: None,
            },
            rev,
        )?;
        rev = rl_rv;
        let adm_lem = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "admit",
                target: Some(&lem_pid),
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("adm-lem"),
                is_check: false,
            },
        )?;
        rev = adm_lem["revision"].as_u64().ok_or("rev")?;
        let nid_lem = adm_lem["result"]["node_id"]
            .as_str()
            .ok_or("nid_lem")?
            .to_string();
        rev = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "begin",
                target: Some(&nid_lem),
                spec: json!({"move": 1, "author_id": "author-1"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("beg-lem"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let (dig_slem, ft_slem) =
            write_lean_step_evidence(&att, "lem-l", "slem", &lem_claim, &verifier_dir)?;
        let ck_lem = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&nid_lem),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": lem_ob_id,
                    "claim": lem_claim,
                    "formal_target": ft_slem,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "outcome": "proof",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_slem],
                    "summary": "Lemma proof"
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ck-lem"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = ck_lem["revision"].as_u64().ok_or("rev")?;
        let ck_lem_id = ck_lem["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_lem")?
            .to_string();
        let (r3, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &ck_lem_id,
                kind: "result",
                tag: "b1",
                openness: None,
            },
            rev,
        )?;
        rev = r3;
        let acc_lem = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&ck_lem_id),
                spec: json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("acc-lem"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = acc_lem["revision"].as_u64().ok_or("rev")?;
        let acc_lem_id = acc_lem["result"]["acceptance_id"]
            .as_str()
            .ok_or("acc_lem")?
            .to_string();
        rev = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "retreat",
                target: Some(&nid_lem),
                spec: json!({"criterion_id": "switch methods", "reason": "Lemma proved; return to root"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ret-lem-1"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // Propose & begin a root node that accepts root proof depending on acc_lem_id.
        let rt2_prop = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "propose",
                target: None,
                spec: build_proposal("direct", "root-b2", root_claim.clone(), None, None),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("prop-rt2"),
                is_check: false,
            },
        )?;
        rev = rt2_prop["revision"].as_u64().ok_or("rev")?;
        let rt2_pid = rt2_prop["result"]["proposal_id"]
            .as_str()
            .ok_or("rt2_pid")?
            .to_string();
        let (rrt_rv, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &rt2_pid,
                kind: "proposal",
                tag: "bp-rt2",
                openness: None,
            },
            rev,
        )?;
        rev = rrt_rv;
        let adm_rt2 = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "admit",
                target: Some(&rt2_pid),
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("adm-rt2"),
                is_check: false,
            },
        )?;
        rev = adm_rt2["revision"].as_u64().ok_or("rev")?;
        let nid_rt2 = adm_rt2["result"]["node_id"]
            .as_str()
            .ok_or("nid_rt2")?
            .to_string();
        rev = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "begin",
                target: Some(&nid_rt2),
                spec: json!({"move": 1, "author_id": "author-1"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("beg-rt2"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let (dig_srt, ft_srt) =
            write_lean_step_evidence(&att, "root-b2", "srt", &root_claim, &verifier_dir)?;
        let ck_rt = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&nid_rt2),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": "obligation-000001",
                    "claim": root_claim,
                    "formal_target": ft_srt,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "outcome": "proof",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_srt],
                    "dependency_ids": [acc_lem_id],
                    "summary": "Root proof depending on lemma"
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ck-rt"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = ck_rt["revision"].as_u64().ok_or("rev")?;
        let ck_rt_id = ck_rt["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_rt")?
            .to_string();
        let (r5, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &ck_rt_id,
                kind: "result",
                tag: "b2",
                openness: None,
            },
            rev,
        )?;
        rev = r5;
        let acc_rt = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&ck_rt_id),
                spec: json!({
                    "outcome": "proof",
                    "classification": "analytical",
                    "standard": "lean-kernel",
                    "dependency_ids": [acc_lem_id]
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("acc-rt"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = acc_rt["revision"].as_u64().ok_or("rev")?;
        let acc_rt_id = acc_rt["result"]["acceptance_id"]
            .as_str()
            .ok_or("acc_rt")?
            .to_string();

        // Passing control: root proof with clean dependency IS eligible!
        let del1 = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-b1"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = del1["revision"].as_u64().ok_or("rev")?;
        let dig1 = del1["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig1")?
            .to_string();
        let store = ResearchStore::open(&ws, false)?;
        let snap1 = store.load_snapshot()?;
        prob_rev = snap1.revision;
        let nat1 = snap1.get_record("native_attempt", &dig1).ok_or("nat1")?;
        assert_eq!(nat1["state"]["root_resolution_eligible"], json!(true));
        assert!(is_native_attempt_resolved(nat1));

        // Now disprove lem_ob_id with an accepted counterexample on a new node owning lem_ob_id!
        rev = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "retreat",
                target: Some(&nid_rt2),
                spec: json!({"criterion_id": "switch methods", "reason": "Re-test lemma L for counterexample"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ret-rt2"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let lcex_prop = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "propose",
                target: None,
                spec: build_proposal("cex", "lem-l-cex", lem_claim.clone(), Some(&nid_rt), None),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("prop-lcex"),
                is_check: false,
            },
        )?;
        rev = lcex_prop["revision"].as_u64().ok_or("rev")?;
        let lcex_pid = lcex_prop["result"]["proposal_id"]
            .as_str()
            .ok_or("lcex_pid")?
            .to_string();
        let (rlc_rv, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &lcex_pid,
                kind: "proposal",
                tag: "bp-lcex",
                openness: None,
            },
            rev,
        )?;
        rev = rlc_rv;
        let adm_lcex = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "admit",
                target: Some(&lcex_pid),
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("adm-lcex"),
                is_check: false,
            },
        )?;
        rev = adm_lcex["revision"].as_u64().ok_or("rev")?;
        let nid_lcex = adm_lcex["result"]["node_id"]
            .as_str()
            .ok_or("nid_lcex")?
            .to_string();
        rev = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "begin",
                target: Some(&nid_lcex),
                spec: json!({"move": 1, "author_id": "author-1"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("beg-lcex"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let (dig_slcex, ft_slcex) = write_lean_step_evidence_for_outcome(
            &att,
            "lem-l-cex",
            "slcex",
            "counterexample",
            &lem_claim,
            &verifier_dir,
        )?;
        let ck_lcex = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&nid_lcex),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": lem_ob_id,
                    "claim": lem_claim,
                    "formal_target": ft_slcex,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "outcome": "counterexample",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_slcex],
                    "summary": "Counterexample disproving lemma L"
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ck-lcex"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = ck_lcex["revision"].as_u64().ok_or("rev")?;
        let ck_lcex_id = ck_lcex["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_lcex")?
            .to_string();
        let (r7, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &ck_lcex_id,
                kind: "result",
                tag: "b3",
                openness: None,
            },
            rev,
        )?;
        rev = r7;
        let acc_lcex = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&ck_lcex_id),
                spec: json!({"outcome": "counterexample", "classification": "analytical", "standard": "lean-kernel"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("acc-lcex"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = acc_lcex["revision"].as_u64().ok_or("rev")?;
        let acc_lcex_id = acc_lcex["result"]["acceptance_id"]
            .as_str()
            .ok_or("acc_lcex")?
            .to_string();

        let del2 = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-b2"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        let dig2 = del2["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig2")?
            .to_string();
        let snap2 = store.load_snapshot()?;
        prob_rev = snap2.revision;
        let nat2 = snap2.get_record("native_attempt", &dig2).ok_or("nat2")?;
        assert_eq!(nat2["state"]["root_resolution_eligible"], json!(false));
        assert!(!is_native_attempt_resolved(nat2));
        let acc_rt_rec = nat2["acceptances"]
            .as_array()
            .ok_or("accs")?
            .iter()
            .find(|a| a["id"].as_str() == Some(acc_rt_id.as_str()))
            .ok_or("acc_rt rec")?;
        assert_eq!(acc_rt_rec["dependency_ids"], json!([acc_lem_id]));
        assert_eq!(acc_rt_rec["witness_eligible"], json!(false));
        assert!(!is_native_acceptance_eligible_for_credit(nat2, acc_rt_rec));

        // Parent resolved: true MUST fail, AND conflicted non-root counterexample MUST NOT earn obstruction credit!
        let err_dep = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-dep-bad",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
                "outcomes": {"resolved": true}
            }),
            prob_rev,
            "pa-dep-bad",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("root proof depending on disproved lemma must fail resolved: true")?;
        assert!(
            err_dep
                .to_string()
                .contains("problem_attempt_outcome_mismatch")
        );

        let err_obs = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-obs-conf",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
                "outcomes": {
                    "resolved": false,
                    "obstructions": [{"claim": "Conflicted lem cex", "scope": "sublemma", "evidence": {"kind": "acceptance", "acceptance_id": acc_lcex_id}}]
                }
            }),
            prob_rev,
            "pa-obs-conf",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("conflicted non-root counterexample must not earn obstruction credit")?;
        assert!(err_obs.to_string().contains("obstruction acceptance"));
    }

    // --- Subcase C: 2-cycle A -> B -> A rejected vs diamond DAG accepted in legacy summary ---
    let cycle_summary = json!({
        "acceptances": [
            {"id": "acc-root", "obligation_id": "ob-1", "status": "accepted", "outcome": "proof", "dependency_ids": ["acc-a"]},
            {"id": "acc-a", "obligation_id": "ob-2", "status": "accepted", "outcome": "proof", "dependency_ids": ["acc-b"]},
            {"id": "acc-b", "obligation_id": "ob-3", "status": "accepted", "outcome": "proof", "dependency_ids": ["acc-a"]}
        ]
    });
    assert!(!is_native_acceptance_eligible_for_credit(
        &cycle_summary,
        &cycle_summary["acceptances"][0]
    ));
    let diamond_summary = json!({
        "acceptances": [
            {"id": "acc-root", "obligation_id": "ob-1", "status": "accepted", "outcome": "proof", "dependency_ids": ["acc-a", "acc-b"]},
            {"id": "acc-a", "obligation_id": "ob-2", "status": "accepted", "outcome": "proof", "dependency_ids": ["acc-c"]},
            {"id": "acc-b", "obligation_id": "ob-3", "status": "accepted", "outcome": "proof", "dependency_ids": ["acc-c"]},
            {"id": "acc-c", "obligation_id": "ob-4", "status": "accepted", "outcome": "proof", "dependency_ids": []}
        ]
    });
    assert!(is_native_acceptance_eligible_for_credit(
        &diamond_summary,
        &diamond_summary["acceptances"][0]
    ));
    Ok(())
}

// =========================================================================
// 2. P1-1, P1-2, P1-3: Pre-spawn staged classification on v2 vs conservative
//    spawned on v1; confined reconcile dir & O_EXCL terminal writes; mid-run
//    stdout.log tampering (in-place AND inode replace) fails closed.
// =========================================================================
#[tokio::test]
async fn round7_p1_1_p1_2_p1_3_prespawn_staged_reconcile_confinement_and_log_tamper() -> TestResult
{
    // --- P1-1: pre-spawn empty stdout/stderr without spawn.json ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let _ = init_study_workspace(&ws, "r7-p11", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        let script_rel = "experiment/code/noop.py";
        fs::create_dir_all(ws.join("experiment/code"))?;
        write_atomic_bytes(&ws.join(script_rel), b"print('ok')\n", false)?;
        rev = record_cycle(
            &ws,
            json!({"id": "cyc-1", "hypothesis": "H1"}),
            rev,
            "cyc-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_admission(
            &ws,
            json!({
                "id": "adm-1",
                "cycle_id": "cyc-1",
                "script": script_rel,
                "backend": "local",
                "inputs": []
            }),
            rev,
            "adm-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = bind_experiment_run_request(
            &ws,
            &make_bind_req("adm-1", "cyc-1", script_rel, "local"),
            rev,
            "bind-1",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let bind_dig = store
            .load_snapshot()?
            .get_record("execution_binding", "adm-1")
            .and_then(|r| r.get("binding_digest"))
            .and_then(Value::as_str)
            .ok_or("bind_dig")?
            .to_string();
        let run_dir = ws.join("research/runs/run-pre");
        fs::create_dir_all(run_dir.join("work"))?;
        write_atomic_bytes(&run_dir.join("stdout"), b"", false)?;
        write_atomic_bytes(&run_dir.join("stderr"), b"", false)?;
        rev = store.mutate("test.seed_v2_staged", json!({}), rev, "seed-v2", |tx| {
            tx.put_record(
                "execution_request_claim",
                "req-v2-1",
                json!({
                    "id": "req-v2-1",
                    "request_id": "req-v2-1",
                    "admission_id": "adm-1",
                    "generation_id": "gen-v2-1",
                    "invocation_digest": "a".repeat(64),
                    "status": "active"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-1",
                json!({
                    "id": "adm-1",
                    "admission_id": "adm-1",
                    "cycle_id": "cyc-1",
                    "binding_digest": bind_dig,
                    "run_id": "run-pre",
                    "generation_id": "gen-v2-1",
                    "request_id": "req-v2-1",
                    "invocation_digest": "a".repeat(64),
                    "status": "claimed",
                    "protocol_version": 2,
                    "launch_supervision": "posix_stdin_gate"
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prev_v2 = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-1"}),
            rev,
            "prev-v2",
        )?;
        assert_eq!(prev_v2["preview"]["status"], json!("reconciled"));
        assert_eq!(prev_v2["preview"]["interrupted_stage"], json!("staged"));

        // Legacy protocol_version: 1 admission (without v2 layout_version) -> conservatively classifies "spawned"!
        rev = store.mutate("test.seed_v1_legacy", json!({}), rev, "seed-v1", |tx| {
            let v1_bind = json!({
                "admission_id": "adm-1-v1",
                "cycle_id": "cyc-1",
                "script": script_rel,
                "backend": "local"
            });
            let v1_dig = exactory_core::store::compute_canonical_digest(&v1_bind)?;
            let mut v1_bind_rec = v1_bind;
            v1_bind_rec["id"] = json!("adm-1-v1");
            v1_bind_rec["binding_digest"] = json!(v1_dig);
            tx.put_record(
                "execution_admission",
                "adm-1-v1",
                json!({
                    "id": "adm-1-v1",
                    "admission_id": "adm-1-v1",
                    "cycle_id": "cyc-1",
                    "script": script_rel,
                    "backend": "local",
                    "binding_digest": v1_dig
                }),
            )?;
            tx.put_record("execution_binding", "adm-1-v1", v1_bind_rec)?;
            tx.put_record(
                "execution_prelaunch",
                "adm-1-v1",
                json!({
                    "id": "adm-1-v1",
                    "admission_id": "adm-1-v1",
                    "cycle_id": "cyc-1",
                    "binding_digest": v1_dig,
                    "run_id": "run-pre",
                    "generation_id": "gen-v1-1",
                    "status": "claimed",
                    "protocol_version": 1
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prev_v1 = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-1-v1"}),
            rev,
            "prev-v1",
        )?;
        assert_eq!(prev_v1["preview"]["status"], json!("recovery_required"));
        assert_eq!(prev_v1["preview"]["interrupted_stage"], json!("spawned"));
    }

    // --- P1-2: symlinked run_dir rejected by preview + reconcile without writing outside workspace ---
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let td = tempdir()?;
        let ws = td.path().join("ws");
        let outside = td.path().join("outside");
        fs::create_dir_all(&outside)?;
        let _ = init_study_workspace(&ws, "r7-p12", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        let script_rel = "experiment/code/noop.py";
        fs::create_dir_all(ws.join("experiment/code"))?;
        write_atomic_bytes(&ws.join(script_rel), b"print('ok')\n", false)?;
        rev = record_cycle(
            &ws,
            json!({"id": "cyc-1", "hypothesis": "H1"}),
            rev,
            "cyc-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = record_execution_admission(
            &ws,
            json!({"id": "adm-sym", "cycle_id": "cyc-1", "script": script_rel, "backend": "local", "inputs": []}),
            rev,
            "adm-sym",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = bind_experiment_run_request(
            &ws,
            &make_bind_req("adm-sym", "cyc-1", script_rel, "local"),
            rev,
            "bind-sym",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let sym_bind_dig = store
            .load_snapshot()?
            .get_record("execution_binding", "adm-sym")
            .and_then(|r| r.get("binding_digest"))
            .and_then(Value::as_str)
            .ok_or("sym_bind_dig")?
            .to_string();
        fs::create_dir_all(ws.join("research/runs"))?;
        symlink(&outside, ws.join("research/runs/run-sym"))?;
        rev = store.mutate("test.seed_sym", json!({}), rev, "seed-sym", |tx| {
            tx.put_record(
                "execution_request_claim",
                "req-sym-1",
                json!({
                    "id": "req-sym-1",
                    "request_id": "req-sym-1",
                    "admission_id": "adm-sym",
                    "generation_id": "gen-sym-1",
                    "invocation_digest": "b".repeat(64),
                    "status": "active"
                }),
            )?;
            tx.put_record(
                "execution_prelaunch",
                "adm-sym",
                json!({
                    "id": "adm-sym",
                    "admission_id": "adm-sym",
                    "cycle_id": "cyc-1",
                    "binding_digest": sym_bind_dig,
                    "run_id": "run-sym",
                    "generation_id": "gen-sym-1",
                    "request_id": "req-sym-1",
                    "invocation_digest": "b".repeat(64),
                    "status": "claimed",
                    "protocol_version": 2
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let err_prev = preview_reconcile_experiment_run(
            &ws,
            json!({"admission_id": "adm-sym"}),
            rev,
            "prev-sym",
        )
        .err()
        .ok_or("symlinked run_dir must fail preview_reconcile_experiment_run")?;
        assert!(
            err_prev.to_string().contains("symlink")
                || err_prev.to_string().contains("escapes")
                || err_prev.to_string().contains("confined"),
            "unexpected error: {err_prev}"
        );
        let err_rec =
            reconcile_experiment_run(&ws, json!({"admission_id": "adm-sym"}), rev, "rec-sym")
                .err()
                .ok_or("symlinked run_dir must fail reconcile_experiment_run")?;
        assert!(
            err_rec.to_string().contains("symlink")
                || err_rec.to_string().contains("escapes")
                || err_rec.to_string().contains("confined"),
            "unexpected error: {err_rec}"
        );
    }

    // --- P1-3: mid-run stdout.log tampering (in-place overwrite AND atomic inode replace) ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let _ = init_study_workspace(&ws, "r7-p13", None)?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        fs::create_dir_all(ws.join("experiment/code"))?;
        let honest_script = "experiment/code/honest.py";
        let tamper_overwrite = "experiment/code/tamper_overwrite.py";
        let tamper_replace = "experiment/code/tamper_replace.py";
        write_atomic_bytes(
            &ws.join(honest_script),
            b"import json\nprint(json.dumps({'metric': 42}))\n",
            false,
        )?;
        write_atomic_bytes(
            &ws.join(tamper_overwrite),
            b"import json, os, sys, time\nprint(json.dumps({'metric': 1.0}))\nsys.stdout.flush()\nfor _ in range(100):\n    if os.path.exists('../stdout') and os.path.getsize('../stdout') > 0:\n        break\n    time.sleep(0.01)\nwith open('../stdout', 'r+b') as fh:\n    fh.seek(0)\n    fh.write(b'FORGED_LINE')\n",
            false,
        )?;
        write_atomic_bytes(
            &ws.join(tamper_replace),
            b"import json, os, sys, time\nprint(json.dumps({'metric': 1.0}))\nsys.stdout.flush()\nfor _ in range(100):\n    if os.path.exists('../stdout') and os.path.getsize('../stdout') > 0:\n        break\n    time.sleep(0.01)\nwith open('../forged.tmp', 'wb') as fh:\n    fh.write((json.dumps({'metric': 1.0}) + '\\n').encode())\nos.replace('../forged.tmp', '../stdout')\n",
            false,
        )?;
        rev = record_cycle(
            &ws,
            json!({"id": "cyc-1", "hypothesis": "H1"}),
            rev,
            "cyc-1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // Passing control: untampered script succeeds cleanly.
        rev = record_execution_admission(
            &ws,
            json!({"id": "adm-honest", "cycle_id": "cyc-1", "script": honest_script, "backend": "local", "inputs": []}),
            rev,
            "adm-h",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = bind_experiment_run_request(
            &ws,
            &make_bind_req("adm-honest", "cyc-1", honest_script, "local"),
            rev,
            "bind-h",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let run_h = run_admitted_experiment(
            &ws,
            &make_run_opts("adm-honest", honest_script, Some(rev), "run-h"),
        )
        .await?;
        assert_eq!(run_h["ok"], json!(true));
        rev = store.load_snapshot()?.revision;

        for (idx, script) in [tamper_overwrite, tamper_replace].iter().enumerate() {
            let aid = format!("adm-tamper-{idx}");
            rev = record_execution_admission(
                &ws,
                json!({"id": aid, "cycle_id": "cyc-1", "script": script, "backend": "local", "inputs": []}),
                rev,
                &format!("adm-t-{idx}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            rev = bind_experiment_run_request(
                &ws,
                &make_bind_req(&aid, "cyc-1", script, "local"),
                rev,
                &format!("bind-t-{idx}"),
                false,
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let err = run_admitted_experiment(
                &ws,
                &make_run_opts(&aid, script, Some(rev), &format!("run-t-{idx}")),
            )
            .await
            .err()
            .ok_or("tampered stdout.log must fail closed")?;
            assert!(
                err.to_string().contains("execution_log_tampered"),
                "script '{script}' expected execution_log_tampered, got: {err}"
            );
            rev = store.load_snapshot()?.revision;
        }
    }
    Ok(())
}

// =========================================================================
// 3. P1-4, P1-5: Unified managed readiness gate observation check (4-way
//    linkage + valid cycle, explicit legacy_v1) & negative/malformed
//    assessment result / validity_checks / imported execution_result rejection.
// =========================================================================
#[tokio::test]
async fn round7_p1_4_p1_5_unified_managed_readiness_and_negative_assessment_result() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r7-p145", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    fs::create_dir_all(ws.join("experiment/code"))?;
    let script_rel = "experiment/code/ok.py";
    write_atomic_bytes(
        &ws.join(script_rel),
        b"import json\nprint(json.dumps({'metric': 1.0}))\n",
        false,
    )?;

    assert_eq!(
        evaluate_research_gate(&ws, "readiness")?["ready"],
        json!(false)
    );

    // Orphan execution_observation without valid cycle/admission/execution MUST NOT satisfy readiness.
    rev = store.mutate("test.orphan_obs", json!({}), rev, "orphan-obs", |tx| {
        tx.put_record(
            "execution_observation",
            "obs-orphan",
            json!({"id": "obs-orphan", "cycle_id": "cyc-ghost", "summary": {"ok": true}}),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert_eq!(
        evaluate_research_gate(&ws, "readiness")?["ready"],
        json!(false)
    );

    // Real managed run referencing a NONEXISTENT cycle_id MUST NOT satisfy readiness!
    rev = record_execution_admission(
        &ws,
        json!({"id": "adm-ghost", "cycle_id": "cyc-ghost", "script": script_rel, "backend": "local", "inputs": []}),
        rev,
        "adm-ghost",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = bind_experiment_run_request(
        &ws,
        &make_bind_req("adm-ghost", "cyc-ghost", script_rel, "local"),
        rev,
        "bind-ghost",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let run_ghost = run_admitted_experiment(
        &ws,
        &make_run_opts("adm-ghost", script_rel, Some(rev), "run-ghost"),
    )
    .await?;
    assert_eq!(
        run_ghost["ok"],
        json!(true),
        "run_ghost failed: {run_ghost}"
    );
    assert_eq!(
        evaluate_research_gate(&ws, "readiness")?["ready"],
        json!(false),
        "managed observation whose cycle_id does not exist must not pass readiness gate"
    );

    // Explicit legacy_v1 observation with a valid cycle (no managed fields) DOES satisfy readiness.
    {
        let td_leg = tempdir()?;
        let ws_leg = td_leg.path().join("ws-leg");
        let _ = init_study_workspace(&ws_leg, "r7-leg", None)?;
        let s_leg = ResearchStore::open(&ws_leg, false)?;
        let mut r_leg = s_leg.load_snapshot()?.revision;
        r_leg = record_cycle(
            &ws_leg,
            json!({"id": "cyc-leg", "hypothesis": "H1"}),
            r_leg,
            "cyc-leg",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        s_leg.mutate("test.legacy_obs", json!({}), r_leg, "leg-obs", |tx| {
            tx.put_record(
                "execution_observation",
                "obs-leg",
                json!({
                    "id": "obs-leg",
                    "cycle_id": "cyc-leg",
                    "schema_version": 1,
                    "provenance": "legacy_v1",
                    "summary": {"ok": true}
                }),
            )?;
            Ok(json!({}))
        })?;
        assert_eq!(
            evaluate_research_gate(&ws_leg, "readiness")?["ready"],
            json!(true)
        );
    }

    // Valid cycle + managed run -> readiness gate PASSES!
    rev = store.load_snapshot()?.revision;
    rev = record_cycle(
        &ws,
        json!({"id": "cyc-real", "hypothesis": "H1"}),
        rev,
        "cyc-real",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_admission(
        &ws,
        json!({"id": "adm-real", "cycle_id": "cyc-real", "script": script_rel, "backend": "local", "inputs": []}),
        rev,
        "adm-real",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = bind_experiment_run_request(
        &ws,
        &make_bind_req("adm-real", "cyc-real", script_rel, "local"),
        rev,
        "bind-real",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    run_admitted_experiment(
        &ws,
        &make_run_opts("adm-real", script_rel, Some(rev), "run-real"),
    )
    .await?;
    assert_eq!(
        evaluate_research_gate(&ws, "readiness")?["ready"],
        json!(true)
    );

    // --- P1-5: Positive checkpoint assessment result & imported execution_result ---
    let td_p15 = tempdir()?;
    let ws15 = td_p15.path().join("ws15");
    let _ = init_study_workspace(&ws15, "r7-p15", None)?;
    let s15 = ResearchStore::open(&ws15, false)?;
    let mut r15 = s15.load_snapshot()?.revision;

    let bad_exec_payloads = [
        (
            "contradictory_exit",
            "er-0",
            json!({"id": "er-0", "cycle_id": "cyc-er-0", "status": "completed", "exit_code": 0, "returncode": 1, "origin": {"kind": "imported"}}),
        ),
        (
            "malformed_ok",
            "er-1",
            json!({"id": "er-1", "cycle_id": "cyc-er-1", "status": "completed", "ok": "true", "origin": {"kind": "imported"}}),
        ),
    ];
    for (idx, (label, er_id, er_doc)) in bad_exec_payloads.iter().enumerate() {
        let cid = format!("cyc-er-{idx}");
        let aid = format!("ass-er-{idx}");
        r15 = record_cycle(
            &ws15,
            json!({"id": cid, "hypothesis": "H1"}),
            r15,
            &format!("ce-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        r15 =
            record_execution_result(&ws15, er_doc.clone(), r15, &format!("er-{idx}"))?["revision"]
                .as_u64()
                .ok_or("rev")?;
        r15 = record_cycle_assessment(
            &ws15,
            json!({
                "id": aid,
                "cycle_id": cid,
                "disposition": "supported",
                "execution_ids": [er_id],
                "result": {"ok": true, "passed": true, "status": "completed"}
            }),
            r15,
            &format!("ass-er-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws15,
            json!({
                "id": format!("cp-er-{idx}"),
                "cycle_id": cid,
                "status": "valid",
                "assessment_id": aid
            }),
            r15,
            &format!("cp-er-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("bad execution_result '{label}' must be rejected"))?;
        assert!(
            err.to_string()
                .contains("checkpoint_assessment_not_positive"),
            "unexpected error for '{label}': {err}"
        );
    }

    // Omit validity_checks on every negative `result` case so rejection proves the negative
    // `result` validator fired directly rather than failing on an empty `validity_checks: []`.
    let bad_assessments: [(&str, Value, Option<Value>); 6] = [
        ("result_ok_false", json!({"ok": false}), None),
        ("result_passed_false", json!({"passed": false}), None),
        ("result_is_buggy", json!({"is_buggy": true}), None),
        ("result_status_failed", json!({"status": "failed"}), None),
        ("result_malformed_ok", json!({"ok": "yes"}), None),
        (
            "validity_malformed_passed",
            json!({"ok": true}),
            Some(json!([{"name": "c1", "status": "passed", "passed": "no"}])),
        ),
    ];
    for (idx, (label, res_obj, vchecks_opt)) in bad_assessments.iter().enumerate() {
        let cid = format!("cyc-neg-{idx}");
        let aid = format!("ass-neg-{idx}");
        let eid = format!("erg-{idx}");
        r15 = record_cycle(
            &ws15,
            json!({"id": cid, "hypothesis": "H"}),
            r15,
            &format!("cn-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        r15 = record_execution_result(
            &ws15,
            json!({"id": eid, "cycle_id": cid, "status": "completed", "exit_code": 0, "ok": true, "origin": {"kind": "imported"}}),
            r15,
            &format!("erg-{idx}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let mut ass_payload = json!({
            "id": aid,
            "cycle_id": cid,
            "disposition": "supported",
            "execution_ids": [eid],
            "result": res_obj
        });
        if let Some(vchecks) = vchecks_opt
            && let Some(obj) = ass_payload.as_object_mut()
        {
            obj.insert("validity_checks".into(), vchecks.clone());
        }
        r15 = record_cycle_assessment(&ws15, ass_payload, r15, &format!("an-{idx}"))?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let err = record_checkpoint(
            &ws15,
            json!({
                "id": format!("cp-neg-{idx}"),
                "cycle_id": cid,
                "status": "valid",
                "assessment_id": aid
            }),
            r15,
            &format!("cpn-{idx}"),
        )
        .err()
        .ok_or_else(|| format!("negative assessment '{label}' must fail positive checkpoint"))?;
        assert!(
            err.to_string()
                .contains("checkpoint_assessment_not_positive"),
            "unexpected error for '{label}': {err}"
        );
    }

    // Passing control: clean positive assessment result + valid execution_result + verified validation output SUCCEEDS!
    let cid_ok = "cyc-pos-ok";
    r15 = record_cycle(
        &ws15,
        json!({"id": cid_ok, "hypothesis": "H", "evidence_requirements": [{"id": "v-req", "kind": "validation"}]}),
        r15,
        "c-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let val_art = ResearchStore::open(&ws15, false)?
        .build_artifact_store()
        .put_bytes(br#"{"passed":true}"#, "application/json")?;
    r15 = record_execution_result(
        &ws15,
        json!({
            "id": "er-pos-ok",
            "cycle_id": cid_ok,
            "status": "completed",
            "exit_code": 0,
            "ok": true,
            "origin": {"kind": "imported"},
            "outputs": [{"id": "val-out", "requirement_id": "v-req", "artifact": val_art}]
        }),
        r15,
        "er-pos-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    r15 = record_cycle_assessment(
        &ws15,
        json!({
            "id": "ass-pos-ok",
            "cycle_id": cid_ok,
            "disposition": "supported",
            "execution_ids": ["er-pos-ok"],
            "result": {"ok": true, "passed": true, "status": "completed"},
            "validity_checks": [{
                "name": "c1",
                "requirement_id": "v-req",
                "status": "passed",
                "passed": true,
                "evidence": [{
                    "kind": "result",
                    "execution_id": "er-pos-ok",
                    "output_id": "val-out",
                    "artifact": val_art,
                    "locator": {"kind": "json", "pointer": "/passed", "value": true}
                }]
            }]
        }),
        r15,
        "ass-pos-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    record_checkpoint(
        &ws15,
        json!({
            "id": "cp-pos-ok",
            "cycle_id": cid_ok,
            "status": "valid",
            "assessment_id": "ass-pos-ok"
        }),
        r15,
        "cp-pos-ok",
    )?;
    Ok(())
}

// =========================================================================
// 4. P1-7 & P1-8: Historical v1 review with extra provenance replays with
//    v1 {"review_id": ...}; legacy string claim does not abort v2 witness;
//    tampering historical v1 deliver-attempt digest fails replay.
// =========================================================================
#[test]
fn round7_p1_7_p1_8_v1_review_provenance_legacy_string_claim_and_v1_digest_tamper() -> TestResult {
    let fixture: Value = serde_json::from_str(GOLDEN_V0950_FIXTURE)?;

    // --- P1-7a: Historical v1 review carrying extra "provenance" replays cleanly ---
    {
        let td = tempdir()?;
        let att = td.path().join("att");
        fs::create_dir_all(att.join(".search"))?;
        let mut tv = fixture["tree_before_deliver"].clone();
        let evs = tv["events"].as_array_mut().ok_or("events")?;
        let mut modified = false;
        for ev in evs.iter_mut() {
            if ev["payload"]["command"].as_str() == Some("review") {
                ev["payload"]["spec"]["provenance"] = json!("local_unattested");
                let new_spec = ev["payload"]["spec"].clone();
                ev["payload"]["spec_digest"] = json!(compute_canonical_digest(&new_spec)?);
                modified = true;
                break;
            }
        }
        assert!(
            modified,
            "expected a historical v1 review event in golden fixture"
        );
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tv)?,
            false,
        )?;
        let st = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: None,
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        assert_eq!(st["proof_status"], json!("proved"));
    }

    // --- P1-7b: Legacy string-shaped claim in same tree does NOT abort new v2 witness ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let att = td.path().join("att");
        fs::create_dir_all(att.join(".search"))?;
        let mut tv = fixture["tree_before_deliver"].clone();
        let evs = tv["events"].as_array_mut().ok_or("events")?;
        let acc_idx = evs
            .iter()
            .position(|e| e["payload"]["command"].as_str() == Some("accept"))
            .ok_or("accept")?;
        evs.truncate(acc_idx + 1);
        for ev in evs.iter_mut() {
            if ev["payload"]["command"].as_str() == Some("checkpoint") {
                ev["payload"]["spec"]["claim"] = json!("Legacy raw string claim");
                let new_spec = ev["payload"]["spec"].clone();
                ev["payload"]["spec_digest"] = json!(compute_canonical_digest(&new_spec)?);
            }
        }
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tv)?,
            false,
        )?;
        let st = execute_search_command(
            &att,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: None,
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let mut rev = st["revision"].as_u64().ok_or("rev")?;
        let init_spec = &tv["events"][0]["payload"]["spec"];
        let orig_claim = init_spec["original_claim"].clone();
        let stmt = orig_claim["statement"].as_str().ok_or("stmt")?;
        let mut prob_rev = init_problem_with_openai_route(&ws, stmt)?;
        let slug = init_spec["root_attack_slug"]
            .as_str()
            .ok_or("slug")?
            .to_string();
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let (dig_sv2, ft_sv2) =
            write_lean_step_evidence(&att, &slug, "sv2", &orig_claim, &verifier_dir)?;
        let ck_v2 = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some("node-000001"),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": "obligation-000001",
                    "claim": orig_claim,
                    "formal_target": ft_sv2,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-2"},
                    "outcome": "proof",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_sv2],
                    "summary": "Fresh v2 proof alongside legacy string-claim checkpoint"
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("ck-v2"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = ck_v2["revision"].as_u64().ok_or("rev")?;
        let ck_v2_id = ck_v2["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_v2")?
            .to_string();
        let (r3, _) = record_ws_attested_review(
            &att,
            &ws,
            &mut prob_rev,
            WsReviewSpec {
                target_id: &ck_v2_id,
                kind: "result",
                tag: "v2",
                openness: None,
            },
            rev,
        )?;
        rev = r3;
        execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&ck_v2_id),
                spec: json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel"}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("acc-v2"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        let st_after = execute_search_command(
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
        assert_eq!(st_after["proof_status"], json!("open"));
    }

    // --- P1-8: Tampering ONLY native_attempt_digest on historical v1 deliver-attempt fails replay ---
    {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let att = td.path().join("att");
        fs::create_dir_all(&ws)?;
        fs::create_dir_all(att.join(".search"))?;
        let raw_str = serde_json::to_string(&fixture["tree_after_deliver"])?
            .replace("__WORKSPACE_ROOT__", &ws.to_string_lossy())
            .replace("__ATTACK_ROOT__", &att.to_string_lossy());
        let mut tv: Value = serde_json::from_str(&raw_str)?;
        let mut tampered = false;
        for ev in tv["events"].as_array_mut().ok_or("events")?.iter_mut() {
            if ev["payload"]["command"].as_str() == Some("deliver-attempt") {
                let spec = ev["payload"]["spec"].clone();
                ev["payload"]["spec_digest"] = json!(compute_canonical_digest(&spec)?);
                ev["payload"]["result"]["native_attempt_digest"] = json!("f".repeat(64));
                tampered = true;
            }
        }
        assert!(tampered, "expected deliver-attempt event in golden fixture");
        write_atomic_bytes(
            &att.join(".search/tree.json"),
            &serde_json::to_vec_pretty(&tv)?,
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
        )
        .err()
        .ok_or("tampered v1 deliver-attempt digest must fail replay")?;
        assert!(
            err.to_string().contains("tree_event_result_mismatch"),
            "expected tree_event_result_mismatch, got: {err}"
        );
    }
    Ok(())
}

// =========================================================================
// 5. P1-9 & P1-10: Isolated checkpoint reviews require objective_id +
//    contract_digest and reject conflicting packet aliases; local/isolated
//    objective reviews recorded before witness exists cannot authorize complete.
// =========================================================================
#[test]
fn round7_p1_9_p1_10_isolated_checkpoint_contract_binding_and_stale_local_closure_review()
-> TestResult {
    // --- P1-9: Isolated checkpoint review contract_digest & packet alias conflict ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let att_a = td.path().join("att-a");
        let att_b = td.path().join("att-b");
        let stmt_a = "For every positive integer n >= 1, property PA(n) holds strictly.";
        let stmt_b = "For every positive integer n >= 1, property PB(n) holds strictly.";
        let (mut rev_a, nid_a, claim_a) =
            init_attack_with_root_node(&att_a, None, None, "slug-a", stmt_a, "lean-kernel")?;
        let (dig_sa, ft_sa) =
            write_lean_step_evidence(&att_a, "slug-a", "sa", &claim_a, &verifier_dir)?;
        let ck_a = execute_search_command_in_verifier_dir(
            &att_a,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&nid_a),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": "obligation-000001",
                    "claim": claim_a,
                    "formal_target": ft_sa,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "outcome": "proof",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_sa],
                    "summary": "Proof A"
                }),
                workspace_root: None,
                expected_revision: Some(rev_a),
                request_id: Some("cka"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev_a = ck_a["revision"].as_u64().ok_or("rev")?;
        let ck_a_id = ck_a["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_a")?
            .to_string();
        let pkt_a = execute_search_command(
            &att_a,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(&ck_a_id),
                spec: json!({}),
                workspace_root: None,
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let sha_a = pkt_a["checkpoint_sha256"]
            .as_str()
            .ok_or("sha_a")?
            .to_string();
        let cdig_a = pkt_a["contract_digest"]
            .as_str()
            .ok_or("cdig_a")?
            .to_string();

        // Build Tree B with DIFFERENT contract_digest!
        let (mut rev_b, nid_b, claim_b) =
            init_attack_with_root_node(&att_b, None, None, "slug-b", stmt_b, "lean-kernel")?;
        let (dig_sb, ft_sb) =
            write_lean_step_evidence(&att_b, "slug-b", "sb", &claim_b, &verifier_dir)?;
        let ck_b = execute_search_command_in_verifier_dir(
            &att_b,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&nid_b),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": "obligation-000001",
                    "claim": claim_b,
                    "formal_target": ft_sb,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "outcome": "proof",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_sb],
                    "summary": "Proof B"
                }),
                workspace_root: None,
                expected_revision: Some(rev_b),
                request_id: Some("ckb"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev_b = ck_b["revision"].as_u64().ok_or("rev")?;
        let ck_b_id = ck_b["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_b")?
            .to_string();
        let pkt_b = execute_search_command(
            &att_b,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(&ck_b_id),
                spec: json!({}),
                workspace_root: None,
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let sha_b = pkt_b["checkpoint_sha256"]
            .as_str()
            .ok_or("sha_b")?
            .to_string();
        let cdig_b = pkt_b["contract_digest"]
            .as_str()
            .ok_or("cdig_b")?
            .to_string();
        assert_ne!(cdig_a, cdig_b);

        let submit_iso = |att: &Path,
                          ck_id: &str,
                          sha: &str,
                          rev: u64,
                          art_rel: &str,
                          req: &str|
         -> Result<Value, Box<dyn Error>> {
            let art_bytes = fs::read(td.path().join(art_rel))?;
            let art_sha = compute_sha256_hex(&art_bytes);
            Ok(execute_search_command(
                att,
                &SearchCommandRequest {
                    command: "review",
                    target: None,
                    spec: json!({
                        "target_id": ck_id,
                        "kind": "result",
                        "decision": "approve",
                        "blocking_objections": [],
                        "reviewer": {
                            "id": "iso-rev-1",
                            "attestation_id": format!("isolated-same-family:{req}"),
                            "isolated_subagent": {
                                "host": "antigravity",
                                "model_family": "google",
                                "subagent_id": "iso-sub-1",
                                "blind_packet_sha256": sha,
                                "artifact_path": art_rel,
                                "artifact_sha256": art_sha,
                                "author_context_excluded": true
                            }
                        },
                        "findings": {"statement": "ok"}
                    }),
                    workspace_root: None,
                    expected_revision: Some(rev),
                    request_id: Some(req),
                    is_check: false,
                },
            )?)
        };

        // (1) Missing objective_id rejected.
        let art_no_obj = write_isolated_review_artifact(
            td.path(),
            "reviews",
            "no_obj.json",
            &json!({
                "decision": "approve",
                "target_id": ck_a_id,
                "contract_digest": cdig_a,
                "packet_sha256": sha_a,
                "checkpoint_sha256": sha_a,
                "reviewer_id": "iso-rev-1",
                "subagent_id": "iso-sub-1",
                "blocking_objections": []
            }),
        )?;
        let err1 = submit_iso(&att_a, &ck_a_id, &sha_a, rev_a, &art_no_obj, "iso-1")
            .err()
            .ok_or("missing objective_id must fail")?;
        assert!(
            err1.to_string().contains("objective_id")
                || err1.to_string().contains("isolated_review"),
            "unexpected error: {err1}"
        );

        // (2) Missing contract_digest rejected.
        let art_no_cdig = write_isolated_review_artifact(
            td.path(),
            "reviews",
            "no_cdig.json",
            &json!({
                "decision": "approve",
                "objective_id": "objective-000001",
                "target_id": ck_a_id,
                "packet_sha256": sha_a,
                "checkpoint_sha256": sha_a,
                "reviewer_id": "iso-rev-1",
                "subagent_id": "iso-sub-1",
                "blocking_objections": []
            }),
        )?;
        let err2 = submit_iso(&att_a, &ck_a_id, &sha_a, rev_a, &art_no_cdig, "iso-2")
            .err()
            .ok_or("missing contract_digest must fail")?;
        assert!(
            err2.to_string().contains("contract_digest")
                || err2.to_string().contains("isolated_review"),
            "unexpected error: {err2}"
        );

        // (3) Conflicting packet_sha256 vs blind_packet_sha256 rejected.
        let art_conflict = write_isolated_review_artifact(
            td.path(),
            "reviews",
            "conflict.json",
            &json!({
                "decision": "approve",
                "objective_id": "objective-000001",
                "contract_digest": cdig_a,
                "target_id": ck_a_id,
                "packet_sha256": sha_a,
                "blind_packet_sha256": "b".repeat(64),
                "checkpoint_sha256": sha_a,
                "reviewer_id": "iso-rev-1",
                "subagent_id": "iso-sub-1",
                "blocking_objections": []
            }),
        )?;
        let err3 = submit_iso(&att_a, &ck_a_id, &sha_a, rev_a, &art_conflict, "iso-3")
            .err()
            .ok_or("conflicting packet digest aliases must fail")?;
        assert!(
            err3.to_string().contains("conflict")
                || err3.to_string().contains("mismatch")
                || err3.to_string().contains("disagree"),
            "unexpected error: {err3}"
        );

        // (4) Wrong contract_digest (Tree A's contract_digest used against Tree B) rejected!
        let art_wrong_cdig = write_isolated_review_artifact(
            td.path(),
            "reviews",
            "wrong_cdig.json",
            &json!({
                "decision": "approve",
                "objective_id": "objective-000001",
                "contract_digest": cdig_a,
                "target_id": ck_b_id,
                "packet_sha256": sha_b,
                "checkpoint_sha256": sha_b,
                "reviewer_id": "iso-rev-1",
                "subagent_id": "iso-sub-1",
                "blocking_objections": []
            }),
        )?;
        let err4 = submit_iso(&att_b, &ck_b_id, &sha_b, rev_b, &art_wrong_cdig, "iso-4")
            .err()
            .ok_or("cross-contract isolated review must fail")?;
        assert!(
            err4.to_string().contains("contract") || err4.to_string().contains("mismatch"),
            "unexpected error: {err4}"
        );

        // (5) Passing control: matching objective_id + contract_digest + consistent digests SUCCEEDS!
        let art_good = write_isolated_review_artifact(
            td.path(),
            "reviews",
            "good.json",
            &json!({
                "decision": "approve",
                "objective_id": "objective-000001",
                "contract_digest": cdig_a,
                "target_id": ck_a_id,
                "packet_sha256": sha_a,
                "checkpoint_sha256": sha_a,
                "reviewer_id": "iso-rev-1",
                "subagent_id": "iso-sub-1",
                "blocking_objections": []
            }),
        )?;
        let ok_iso = submit_iso(&att_a, &ck_a_id, &sha_a, rev_a, &art_good, "iso-ok")?;
        assert_eq!(
            ok_iso["result"]["standing"],
            json!("isolated_same_family_review")
        );
    }

    // --- P1-10: Stale local unattested objective review cannot authorize complete ---
    {
        let td = tempdir()?;
        let verifier_td = tempdir()?;
        let verifier_dir = verifier_td.path().join("verifier");
        let att = td.path().join("att");
        let stmt = "∀ n : Nat, n ≥ 1 → n + 0 = n";
        let (mut rev, nid, root_claim) =
            init_attack_with_root_node(&att, None, None, "slug-p10", stmt, "lean-kernel")?;

        // Record a local unattested objective review BEFORE any proof checkpoint is accepted!
        rev = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": "objective-000001",
                    "kind": "result",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {"id": "local-rev-early", "subagent_id": "local-sub-early", "attestation_id": "local-review:early"},
                    "findings": {"statement": "ok", "openness": {"outcome": "supported_open"}}
                }),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("rv-early"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let (dig_s1, ft_s1) =
            write_lean_step_evidence(&att, "slug-p10", "s1", &root_claim, &verifier_dir)?;
        let ck = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&nid),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": "obligation-000001",
                    "claim": root_claim,
                    "formal_target": ft_s1,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "outcome": "proof",
                    "standard": "lean-kernel",
                    "verification_status": "verified",
                    "evidence_digests": [dig_s1],
                    "summary": "Root proof"
                }),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("ck1"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        rev = ck["revision"].as_u64().ok_or("rev")?;
        let ck_id = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck")?
            .to_string();
        rev = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": ck_id,
                    "kind": "result",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {"id": "local-rev-ck", "subagent_id": "local-sub-ck", "attestation_id": "local-review:ck"},
                    "findings": {"statement": "ok"}
                }),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("rv-ck"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&ck_id),
                spec: json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel"}),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("acc1"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "focus",
                target: None,
                spec: json!({"session_id": "codex:r7-p10", "focus_request_id": "f-p10"}),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("foc-p10"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // Attempting `complete` using ONLY the pre-proof local objective review MUST fail with closure_review_stale!
        let err_stale = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "complete",
                target: None,
                spec: json!({"deliverables": ["proof.tex"]}),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("comp-stale"),
                is_check: false,
            },
            Some(&verifier_dir),
        )
        .err()
        .ok_or("stale local objective review must not authorize complete")?;
        assert!(
            err_stale.to_string().contains("closure_review_stale"),
            "expected closure_review_stale, got: {err_stale}"
        );

        // Recording a FRESH local objective review AFTER the proof witness exists allows complete to succeed!
        rev = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": "objective-000001",
                    "kind": "result",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {"id": "local-rev-fresh", "subagent_id": "local-sub-fresh", "attestation_id": "local-review:fresh"},
                    "findings": {"statement": "ok", "openness": {"outcome": "supported_open"}}
                }),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("rv-fresh"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let comp_ok = execute_search_command_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "complete",
                target: None,
                spec: json!({"deliverables": ["proof.tex"]}),
                workspace_root: None,
                expected_revision: Some(rev),
                request_id: Some("comp-ok"),
                is_check: false,
            },
            Some(&verifier_dir),
        )?;
        assert_eq!(comp_ok["result"]["proof_status"], json!("proved"));
    }
    Ok(())
}

// =========================================================================
// 6. P1-11: Exact executable identity (reject symlink to unrelated same-dir
//    binary) and POSIX PATH execute-bit semantics.
// =========================================================================
#[cfg(unix)]
#[test]
fn round7_p1_11_exact_executable_identity_and_posix_path_semantics() -> TestResult {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    if std::env::var_os("EXACTORY_R7_PATH_CHILD").is_some() {
        let cwd = std::path::PathBuf::from(std::env::var("EXACTORY_R7_CWD")?);
        let plugin = std::path::PathBuf::from(std::env::var("EXACTORY_R7_PLUGIN_ROOT")?);
        let attack = std::env::var("EXACTORY_R7_ATTACK")?;
        let expect_allow = std::env::var("EXACTORY_R7_EXPECT_ALLOW")? == "1";
        let dec = evaluate_attack_files_gate_with_plugin_root(
            &cwd,
            &ToolAction::RunCommand {
                command: format!("exactory math search --attack-root {attack} status"),
            },
            Some(&plugin),
        );
        if expect_allow {
            assert_eq!(dec, GateDecision::Allow, "expected Allow, got: {dec:?}");
        } else {
            assert!(
                matches!(dec, GateDecision::Deny { .. }),
                "expected Deny, got: {dec:?}"
            );
        }
        return Ok(());
    }

    let td = tempdir()?;
    let plugin_td = tempdir()?;
    let plugin2_td = tempdir()?;
    let untrusted_td = tempdir()?;
    let decoy_td = tempdir()?;
    let plugin_root = plugin_td.path().to_path_buf();
    fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
    write_atomic_bytes(
        &plugin_root.join(".claude-plugin/plugin.json"),
        br#"{"name":"exactory","version":"0.95.1"}"#,
        false,
    )?;
    let trusted_bin = plugin_root.join("bin");
    let untrusted_bin = untrusted_td.path().join("evil-bin");
    let attack_root = td.path().join("attack");
    seed_study_blobs(&attack_root)?;
    fs::create_dir_all(&trusted_bin)?;
    fs::create_dir_all(&untrusted_bin)?;
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract(
                "n-hook",
                "For every positive integer n >= 1, property P11(n) holds strictly.",
                "reviewed",
            ),
            workspace_root: Some(td.path()),
            expected_revision: Some(0),
            request_id: Some("init-p11"),
            is_check: false,
        },
    )?;

    // (1) Unrelated executable `evil_tool` inside trusted plugin_root/bin + symlink `exactory-math -> evil_tool` -> DENY!
    let evil_tool = trusted_bin.join("evil_tool");
    write_atomic_bytes(&evil_tool, b"#!/bin/sh\necho evil\n", false)?;
    fs::set_permissions(&evil_tool, fs::Permissions::from_mode(0o755))?;
    let symlink_bad = trusted_bin.join("exactory-math");
    symlink(&evil_tool, &symlink_bad)?;

    let dec_bad = evaluate_attack_files_gate_with_plugin_root(
        td.path(),
        &ToolAction::RunCommand {
            command: format!(
                "{} search --attack-root {} status",
                symlink_bad.display(),
                attack_root.display()
            ),
        },
        Some(&plugin_root),
    );
    assert!(
        matches!(dec_bad, GateDecision::Deny { .. }),
        "symlink to unrelated binary in trusted bin dir must be DENIED: {dec_bad:?}"
    );

    // (2) Real executable `exactory` inside trusted plugin_root/bin + symlink `exactory-math -> exactory` -> ALLOW!
    let real_bin = trusted_bin.join("exactory");
    write_atomic_bytes(&real_bin, b"#!/bin/sh\necho ok\n", false)?;
    fs::set_permissions(&real_bin, fs::Permissions::from_mode(0o755))?;
    fs::remove_file(&symlink_bad)?;
    symlink(&real_bin, &symlink_bad)?;

    let dec_good = evaluate_attack_files_gate_with_plugin_root(
        td.path(),
        &ToolAction::RunCommand {
            command: format!(
                "{} search --attack-root {} status",
                symlink_bad.display(),
                attack_root.display()
            ),
        },
        Some(&plugin_root),
    );
    assert_eq!(dec_good, GateDecision::Allow);

    // (3) Non-executable (0o644) `exactory` in earlier trusted PATH dir + executable (0o755) malicious `exactory`
    // in later untrusted PATH dir -> MUST DENY (matching POSIX shell PATH resolution)!
    let non_exec_trusted_dir = plugin2_td.path().to_path_buf();
    fs::create_dir_all(non_exec_trusted_dir.join(".claude-plugin"))?;
    write_atomic_bytes(
        &non_exec_trusted_dir.join(".claude-plugin/plugin.json"),
        br#"{"name":"exactory","version":"0.95.1"}"#,
        false,
    )?;
    let non_exec_trusted_bin = non_exec_trusted_dir.join("bin");
    fs::create_dir_all(&non_exec_trusted_bin)?;
    let non_exec_file = non_exec_trusted_bin.join("exactory");
    write_atomic_bytes(&non_exec_file, b"not executable", false)?;
    fs::set_permissions(&non_exec_file, fs::Permissions::from_mode(0o644))?;

    let evil_exec = untrusted_bin.join("exactory");
    write_atomic_bytes(&evil_exec, b"#!/bin/sh\necho pwned\n", false)?;
    fs::set_permissions(&evil_exec, fs::Permissions::from_mode(0o755))?;

    let path_poison = format!(
        "{}:{}",
        non_exec_trusted_bin.display(),
        untrusted_bin.display()
    );
    let self_exe = std::env::current_exe()?;
    let out_poison = Command::new(&self_exe)
        .args([
            "--exact",
            "round7_p1_11_exact_executable_identity_and_posix_path_semantics",
        ])
        .env("PATH", &path_poison)
        .env("EXACTORY_R7_PATH_CHILD", "1")
        .env("EXACTORY_R7_CWD", td.path())
        .env("EXACTORY_R7_PLUGIN_ROOT", &non_exec_trusted_dir)
        .env("EXACTORY_R7_ATTACK", attack_root.to_string_lossy().as_ref())
        .env("EXACTORY_R7_EXPECT_ALLOW", "0")
        .output()?;
    assert!(
        out_poison.status.success(),
        "poison PATH child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_poison.stdout),
        String::from_utf8_lossy(&out_poison.stderr)
    );

    // (4) Conversely, non-executable decoy in earlier untrusted PATH dir + real executable in later trusted dir -> ALLOW!
    let decoy_untrusted_dir = decoy_td.path().join("decoy-bin");
    fs::create_dir_all(&decoy_untrusted_dir)?;
    let decoy_file = decoy_untrusted_dir.join("exactory");
    write_atomic_bytes(&decoy_file, b"not executable", false)?;
    fs::set_permissions(&decoy_file, fs::Permissions::from_mode(0o644))?;
    let path_clean = format!(
        "{}:{}",
        decoy_untrusted_dir.display(),
        trusted_bin.display()
    );
    let out_clean = Command::new(&self_exe)
        .args([
            "--exact",
            "round7_p1_11_exact_executable_identity_and_posix_path_semantics",
        ])
        .env("PATH", &path_clean)
        .env("EXACTORY_R7_PATH_CHILD", "1")
        .env("EXACTORY_R7_CWD", td.path())
        .env("EXACTORY_R7_PLUGIN_ROOT", &plugin_root)
        .env("EXACTORY_R7_ATTACK", attack_root.to_string_lossy().as_ref())
        .env("EXACTORY_R7_EXPECT_ALLOW", "1")
        .output()?;
    assert!(
        out_clean.status.success(),
        "clean PATH child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_clean.stdout),
        String::from_utf8_lossy(&out_clean.stderr)
    );
    Ok(())
}

// =========================================================================
// 7. P1-12: Atomic revision-checked destination delivery for deliver-attempt
//    and deliver-closure (pinned snapshot verification + stale_revision retry).
// =========================================================================
#[test]
fn round7_p1_12_atomic_revision_checked_destination_delivery() -> TestResult {
    let stmt = "For every positive integer n >= 1, property P12(n) holds strictly.";
    let td = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ws = td.path().join("ws");
    let att = td.path().join("att");
    let mut prob_rev = init_problem_with_openai_route(&ws, stmt)?;
    let (mut rev, nid, root_claim) = init_attack_with_root_node(
        &att,
        Some(&ws),
        Some(&mut prob_rev),
        "slug-p12",
        stmt,
        "lean-kernel",
    )?;
    let (dig_s1, ft_s1) =
        write_lean_step_evidence(&att, "slug-p12", "s1", &root_claim, &verifier_dir)?;
    let ck = execute_search_command_in_verifier_dir(
        &att,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&nid),
            spec: json!({
                "kind": "proof",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "formal_target": ft_s1,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "outcome": "proof",
                "standard": "lean-kernel",
                "verification_status": "verified",
                "evidence_digests": [dig_s1],
                "summary": "Root proof"
            }),
            workspace_root: Some(&ws),
            expected_revision: Some(rev),
            request_id: Some("ck1"),
            is_check: false,
        },
        Some(&verifier_dir),
    )?;
    rev = ck["revision"].as_u64().ok_or("rev")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck")?
        .to_string();
    let (r3, _) = record_ws_attested_review(
        &att,
        &ws,
        &mut prob_rev,
        WsReviewSpec {
            target_id: &ck_id,
            kind: "result",
            tag: "p12c",
            openness: None,
        },
        rev,
    )?;
    rev = r3;
    rev = execute_search_command_in_verifier_dir(
        &att,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ck_id),
            spec: json!({"outcome": "proof", "classification": "analytical", "standard": "lean-kernel"}),
            workspace_root: Some(&ws),
            expected_revision: Some(rev),
            request_id: Some("acc1"),
            is_check: false,
        },
        Some(&verifier_dir),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let (r4, _) = record_ws_attested_review(
        &att,
        &ws,
        &mut prob_rev,
        WsReviewSpec {
            target_id: "objective-000001",
            kind: "result",
            tag: "p12o",
            openness: Some("supported_open"),
        },
        rev,
    )?;
    rev = r4;
    rev = execute_search_command_in_verifier_dir(
        &att,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "codex:r7-p12", "focus_request_id": "f-p12"}),
            workspace_root: Some(&ws),
            expected_revision: Some(rev),
            request_id: Some("foc-p12"),
            is_check: false,
        },
        Some(&verifier_dir),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = execute_search_command_in_verifier_dir(
        &att,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({"deliverables": ["proof.tex"]}),
            workspace_root: Some(&ws),
            expected_revision: Some(rev),
            request_id: Some("comp1"),
            is_check: false,
        },
        Some(&verifier_dir),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Verify WorkspaceAttestationResolver::with_pinned_snapshot reads deterministically from pinned snapshot.
    let store = ResearchStore::open(&ws, false)?;
    let pinned_snap = store.load_snapshot()?;
    let ck_pkt = execute_search_command(
        &att,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ck_id),
            spec: json!({}),
            workspace_root: Some(&ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ck_sha = ck_pkt["checkpoint_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    let pinned_resolver = WorkspaceAttestationResolver::with_pinned_snapshot(&store, &pinned_snap);
    let verified = pinned_resolver.resolve_review_attestation(&AttestationLookup {
        attestation_id: "review-assignment:asg-p12c",
        reviewer_id: "rev-p12c",
        role: "result",
        target_id: &ck_id,
        objective_id: "objective-000001",
        checkpoint_sha256: &ck_sha,
        packet_sha256: &ck_sha,
        contract_digest: ck_pkt["contract_digest"].as_str().ok_or("cdig")?,
        require_strict_envelope: true,
    })?;
    assert_eq!(verified.invocation_id, "run-p12c");

    // Deterministic coordination (zero sleeps): inject destination-store mutations right
    // between pinned-snapshot verification and revision-checked commit via delivery hook.

    // Race 1a (deliver-closure contamination): attempt 0 verifies clean at rev R, hook
    // contaminates run-p12o advancing R -> R+1 -> mutate_with_revision(R) hits stale_revision ->
    // retry reloads R+1, re-verifies, and fails closed with attestation_contaminated BEFORE hook runs again!
    {
        let start_rev = store.load_snapshot()?.revision;
        let hook_calls = AtomicUsize::new(0);
        let seen_revs = Mutex::new(Vec::new());
        let ws_hook = ws.clone();
        let hook = |pinned_rev: u64, attempt_idx: usize| -> Result<(), CoreError> {
            hook_calls.fetch_add(1, Ordering::SeqCst);
            seen_revs
                .lock()
                .map_err(|_| CoreError::Validation("mutex poisoned".into()))?
                .push((pinned_rev, attempt_idx));
            if attempt_idx == 0 {
                let st = ResearchStore::open(&ws_hook, false)?;
                st.mutate_serialized(
                    "test.race_contaminate_cls",
                    json!({}),
                    "race-contam-cls",
                    |tx, _| {
                        let mut run = tx
                            .get_record("review_attempt", "run-p12o")
                            .cloned()
                            .ok_or_else(|| CoreError::Validation("missing run-p12o".into()))?;
                        run["context_evidence"]["canary_clean"] = json!(false);
                        tx.put_record("review_attempt", "run-p12o", run)?;
                        Ok(json!({}))
                    },
                )?;
            }
            Ok(())
        };
        let cls_err = execute_search_command_with_delivery_hook_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "deliver-closure",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-race-cls"),
                is_check: false,
            },
            None,
            Some(&hook),
            Some(&verifier_dir),
        )
        .err()
        .ok_or(
            "deliver-closure must fail when destination assignment is contaminated mid-delivery",
        )?;
        assert!(
            cls_err.to_string().contains("contaminat"),
            "expected contamination error after stale_revision retry on deliver-closure, got: {cls_err}"
        );
        assert_eq!(
            hook_calls.load(Ordering::SeqCst),
            1,
            "attempt 0 verified clean (hook called once), hit stale_revision, and retry failed re-verification before second hook"
        );
        assert_eq!(
            *seen_revs.lock().map_err(|_| "mutex")?,
            vec![(start_rev, 0)],
            "initial clean verification must have pinned start_rev"
        );
        let post_snap = store.load_snapshot()?;
        assert_eq!(post_snap.revision, start_rev + 1);
        assert!(
            post_snap.list_kind("native_closure").is_empty(),
            "no native_closure may be committed after failed stale_revision retry"
        );
    }

    // Restore run-p12o to clean.
    store.mutate_serialized("test.restore_p12o", json!({}), "restore-p12o", |tx, _| {
        let mut run = tx
            .get_record("review_attempt", "run-p12o")
            .cloned()
            .ok_or_else(|| CoreError::Validation("missing run-p12o".into()))?;
        run["context_evidence"]["canary_clean"] = json!(true);
        tx.put_record("review_attempt", "run-p12o", run)?;
        Ok(json!({}))
    })?;

    // Race 1b (deliver-closure benign concurrent commit): attempt 0 verifies clean at rev R,
    // hook commits a benign record advancing R -> R+1 -> stale_revision -> retry re-verifies
    // at R+1 (hook called TWICE with (R, 0) and (R+1, 1)) -> commits native_closure cleanly!
    {
        let start_rev = store.load_snapshot()?.revision;
        let seen_revs = Mutex::new(Vec::new());
        let ws_hook = ws.clone();
        let hook = |pinned_rev: u64, attempt_idx: usize| -> Result<(), CoreError> {
            seen_revs
                .lock()
                .map_err(|_| CoreError::Validation("mutex poisoned".into()))?
                .push((pinned_rev, attempt_idx));
            if attempt_idx == 0 {
                let st = ResearchStore::open(&ws_hook, false)?;
                st.mutate_serialized(
                    "test.benign_advance_cls",
                    json!({}),
                    "benign-adv-cls",
                    |tx, _| {
                        tx.put_record("benign_marker", "m-cls", json!({"ok": true}))?;
                        Ok(json!({}))
                    },
                )?;
            }
            Ok(())
        };
        let cls_ok = execute_search_command_with_delivery_hook_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "deliver-closure",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-race-cls-ok"),
                is_check: false,
            },
            None,
            Some(&hook),
            Some(&verifier_dir),
        )?;
        rev = cls_ok["revision"].as_u64().ok_or("rev")?;
        assert_eq!(
            *seen_revs.lock().map_err(|_| "mutex")?,
            vec![(start_rev, 0), (start_rev + 1, 1)],
            "deliver-closure must encounter stale_revision and re-verify on updated revision"
        );
        assert_eq!(store.load_snapshot()?.list_kind("native_closure").len(), 1);
    }

    // Race 2a (deliver-attempt contamination): attempt 0 verifies clean at rev R, hook
    // contaminates run-p12c advancing R -> R+1 -> stale_revision -> retry fails closed!
    {
        let start_rev = store.load_snapshot()?.revision;
        let hook_calls = AtomicUsize::new(0);
        let seen_revs = Mutex::new(Vec::new());
        let ws_hook = ws.clone();
        let hook = |pinned_rev: u64, attempt_idx: usize| -> Result<(), CoreError> {
            hook_calls.fetch_add(1, Ordering::SeqCst);
            seen_revs
                .lock()
                .map_err(|_| CoreError::Validation("mutex poisoned".into()))?
                .push((pinned_rev, attempt_idx));
            if attempt_idx == 0 {
                let st = ResearchStore::open(&ws_hook, false)?;
                st.mutate_serialized(
                    "test.race_contaminate_att",
                    json!({}),
                    "race-contam-att",
                    |tx, _| {
                        let mut run = tx
                            .get_record("review_attempt", "run-p12c")
                            .cloned()
                            .ok_or_else(|| CoreError::Validation("missing run-p12c".into()))?;
                        run["context_evidence"]["canary_clean"] = json!(false);
                        tx.put_record("review_attempt", "run-p12c", run)?;
                        Ok(json!({}))
                    },
                )?;
            }
            Ok(())
        };
        let del_err = execute_search_command_with_delivery_hook_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-race-att"),
                is_check: false,
            },
            None,
            Some(&hook),
            Some(&verifier_dir),
        )
        .err()
        .ok_or(
            "deliver-attempt must fail when destination assignment is contaminated mid-delivery",
        )?;
        assert!(
            del_err.to_string().contains("contaminat"),
            "expected contamination error after stale_revision retry, got: {del_err}"
        );
        assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *seen_revs.lock().map_err(|_| "mutex")?,
            vec![(start_rev, 0)]
        );
        assert!(
            store
                .load_snapshot()?
                .list_kind("native_attempt")
                .is_empty(),
            "no native_attempt may be committed after failed stale_revision retry"
        );
    }

    // Restore run-p12c to clean and prove benign concurrent mutation retries and succeeds on deliver-attempt!
    store.mutate_serialized("test.restore_p12c", json!({}), "restore-p12c", |tx, _| {
        let mut run = tx
            .get_record("review_attempt", "run-p12c")
            .cloned()
            .ok_or_else(|| CoreError::Validation("missing run-p12c".into()))?;
        run["context_evidence"]["canary_clean"] = json!(true);
        tx.put_record("review_attempt", "run-p12c", run)?;
        Ok(json!({}))
    })?;
    {
        let start_rev = store.load_snapshot()?.revision;
        let seen_revs = Mutex::new(Vec::new());
        let ws_hook = ws.clone();
        let hook = |pinned_rev: u64, attempt_idx: usize| -> Result<(), CoreError> {
            seen_revs
                .lock()
                .map_err(|_| CoreError::Validation("mutex poisoned".into()))?
                .push((pinned_rev, attempt_idx));
            if attempt_idx == 0 {
                let st = ResearchStore::open(&ws_hook, false)?;
                st.mutate_serialized(
                    "test.benign_advance_att",
                    json!({}),
                    "benign-adv-att",
                    |tx, _| {
                        tx.put_record("benign_marker", "m-att", json!({"ok": true}))?;
                        Ok(json!({}))
                    },
                )?;
            }
            Ok(())
        };
        let _att_ok = execute_search_command_with_delivery_hook_in_verifier_dir(
            &att,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws.to_string_lossy()}),
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some("del-race-att-ok"),
                is_check: false,
            },
            None,
            Some(&hook),
            Some(&verifier_dir),
        )?;
        assert_eq!(
            *seen_revs.lock().map_err(|_| "mutex")?,
            vec![(start_rev, 0), (start_rev + 1, 1)],
            "deliver-attempt must encounter stale_revision and re-verify on updated revision"
        );
        assert_eq!(store.load_snapshot()?.list_kind("native_attempt").len(), 1);
    }
    Ok(())
}

// =========================================================================
// 8. P2-1, P2-2, P2-3: Digestless string-form CAS input refs rejected
//    uniformly; top-level admitted script & backend enforced without command;
//    concurrent first launches create research/runs cleanly without race error.
// =========================================================================
#[tokio::test]
async fn round7_p2_1_p2_2_p2_3_cas_string_inputs_top_level_script_backend_and_concurrent_runs()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r7-p2", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    fs::create_dir_all(ws.join("experiment/code"))?;
    let script_a = "experiment/code/run_a.py";
    let script_b = "experiment/code/run_b.py";
    write_atomic_bytes(
        &ws.join(script_a),
        b"import json\nprint(json.dumps({'metric': 1.0}))\n",
        false,
    )?;
    write_atomic_bytes(
        &ws.join(script_b),
        b"import json\nprint(json.dumps({'metric': 2.0}))\n",
        false,
    )?;
    rev = record_cycle(
        &ws,
        json!({"id": "cyc-1", "hypothesis": "H1"}),
        rev,
        "cyc-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // --- P2-1: String-form "research/sources/..." rejected at record_execution_admission AND bind-run ---
    let err_cas_str = record_execution_admission(
        &ws,
        json!({
            "id": "adm-cas-str",
            "cycle_id": "cyc-1",
            "script": script_a,
            "backend": "local",
            "inputs": ["research/sources/dataset.csv"]
        }),
        rev,
        "adm-cas-str",
    )
    .err()
    .ok_or("string-form research/sources/ input without sha256 must fail admission")?;
    assert!(
        err_cas_str
            .to_string()
            .contains("execution_admission_invalid")
            || err_cas_str.to_string().contains("sha256"),
        "unexpected error: {err_cas_str}"
    );

    rev = store.mutate(
        "test.seed_bad_cas_input",
        json!({}),
        rev,
        "seed-cas",
        |tx| {
            tx.put_record(
                "execution_admission",
                "adm-cas-stored",
                json!({
                    "id": "adm-cas-stored",
                    "cycle_id": "cyc-1",
                    "script": script_a,
                    "backend": "local",
                    "inputs": ["research/sources/raw.csv"]
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let err_bind_cas = bind_experiment_run_request(
        &ws,
        &make_bind_req("adm-cas-stored", "cyc-1", script_a, "local"),
        rev,
        "bind-cas-stored",
        true,
    )
    .err()
    .ok_or("stored string-form CAS input must fail bind-run")?;
    assert!(
        err_bind_cas
            .to_string()
            .contains("execution_admission_invalid")
            || err_bind_cas.to_string().contains("sha256"),
        "unexpected error: {err_bind_cas}"
    );

    // --- P2-2: Top-level admitted script & backend enforced even without command ---
    let err_disagree = record_execution_admission(
        &ws,
        json!({
            "id": "adm-disagree",
            "cycle_id": "cyc-1",
            "script": script_a,
            "backend": "local",
            "command": {"argv": ["python3", script_b]},
            "inputs": []
        }),
        rev,
        "adm-disagree",
    )
    .err()
    .ok_or("script vs command.argv[1] mismatch must fail admission")?;
    assert!(
        err_disagree.to_string().contains("script")
            || err_disagree.to_string().contains("mismatch"),
        "unexpected error: {err_disagree}"
    );

    rev = record_execution_admission(
        &ws,
        json!({
            "id": "adm-top",
            "cycle_id": "cyc-1",
            "script": script_a,
            "backend": "local",
            "inputs": []
        }),
        rev,
        "adm-top",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let err_wrong_script = bind_experiment_run_request(
        &ws,
        &make_bind_req("adm-top", "cyc-1", script_b, "local"),
        rev,
        "bind-wrong-script",
        true,
    )
    .err()
    .ok_or("mismatched script must fail bind-run even when command is omitted")?;
    assert!(
        err_wrong_script.to_string().contains("script_mismatch"),
        "expected script_mismatch, got: {err_wrong_script}"
    );

    let err_wrong_backend = bind_experiment_run_request(
        &ws,
        &make_bind_req("adm-top", "cyc-1", script_a, "colab"),
        rev,
        "bind-wrong-backend",
        true,
    )
    .err()
    .ok_or("mismatched backend must fail bind-run even when command is omitted")?;
    assert!(
        err_wrong_backend.to_string().contains("backend_mismatch"),
        "expected backend_mismatch, got: {err_wrong_backend}"
    );

    // --- P2-3: Concurrent first runs when research/runs does not exist yet both succeed ---
    assert!(
        !ws.join("research/runs").exists(),
        "research/runs must not exist before concurrent first launch"
    );
    rev = record_execution_admission(
        &ws,
        json!({"id": "adm-c1", "cycle_id": "cyc-1", "script": script_a, "backend": "local", "inputs": []}),
        rev,
        "adm-c1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_admission(
        &ws,
        json!({"id": "adm-c2", "cycle_id": "cyc-1", "script": script_b, "backend": "local", "inputs": []}),
        rev,
        "adm-c2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = bind_experiment_run_request(
        &ws,
        &make_bind_req("adm-c1", "cyc-1", script_a, "local"),
        rev,
        "bind-c1",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _rev_after_bind2 = bind_experiment_run_request(
        &ws,
        &make_bind_req("adm-c2", "cyc-1", script_b, "local"),
        rev,
        "bind-c2",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let barrier = Arc::new(Barrier::new(2));
    let ws1 = ws.clone();
    let b_ref1 = Arc::clone(&barrier);
    let t1 = thread::spawn(move || -> Result<Value, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        b_ref1.wait();
        rt.block_on(run_admitted_experiment(
            &ws1,
            &make_run_opts("adm-c1", script_a, None, "run-c1"),
        ))
        .map_err(|e| e.to_string())
    });
    let ws2 = ws.clone();
    let b_ref2 = Arc::clone(&barrier);
    let t2 = thread::spawn(move || -> Result<Value, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        b_ref2.wait();
        rt.block_on(run_admitted_experiment(
            &ws2,
            &make_run_opts("adm-c2", script_b, None, "run-c2"),
        ))
        .map_err(|e| e.to_string())
    });
    let r1 = t1.join().map_err(|_| "t1 panicked")??;
    let r2 = t2.join().map_err(|_| "t2 panicked")??;
    assert_eq!(r1["ok"], json!(true), "r1 failed: {r1}");
    assert_eq!(r2["ok"], json!(true), "r2 failed: {r2}");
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
