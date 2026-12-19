#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, DeclaredOutputSpec, RunBindingRequest, RunExperimentOptions,
    RunOutputEntry, bind_experiment_run_request, preview_reconcile_experiment_run,
    reconcile_experiment_run, record_cycle_plan, record_execution_admission,
    run_admitted_experiment,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest, StepVerifyKind, compute_claim_identity,
    execute_search_command_in_verifier_dir, is_native_acceptance_eligible_for_credit,
    is_native_attempt_resolved, verify_attack_step_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness, assess_problem_post_readiness_in_verifier_dir,
    init_problem_workspace, record_problem_attempt, record_problem_attempt_in_verifier_dir,
    record_problem_statement,
};
use exactory_core::research::{evaluate_research_gate, record_cycle, record_cycle_assessment};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{ResearchStore, compute_canonical_digest, encode_canonical_json};
use serde_json::{Map, Value, json};
use tempfile::{TempDir, tempdir};

type TestResult = Result<(), Box<dyn Error>>;

const GOLDEN_V0950_MATH_FIXTURE: &str = include_str!("fixtures/v0950_golden_math_search.json");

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
            "slug": "round19-ws",
            "area": "math.NT",
            "field": "number_theory",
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
            "title": "Round 19 verification target",
            "area": "math.NT",
            "statement": statement,
            "resolution_criteria": "Prove the stated property or construct an explicit counterexample.",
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
            "model": "gpt-6.3-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "p-route",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(ws, Some(256), "round19 budget", rev, "p-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws,
        json!({
            "id": "probe-openai",
            "route_id": "route-openai",
            "status": "completed",
            "allowed_control": "allow-r19",
            "evidence_control": "evid-r19",
            "observed_text": "allow-r19 evid-r19",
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
    Ok(rev)
}

fn build_contract(root_slug: &str, statement: &str, proof_policy: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": statement,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": proof_policy,
            "scope": {"kind": "named", "name": "round19_regression"}
        },
        "assumption_ids": [],
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": proof_policy,
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 256, "max_total_runs": 256, "max_workers": 2}
    })
}

fn build_claim(statement: &str, name: &str, policy: &str) -> Value {
    json!({
        "statement": statement,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": policy,
        "scope": {"kind": "named", "name": name}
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

fn write_reviewed_step_evidence(
    attack_root: &Path,
    slug: &str,
    step_name: &str,
) -> Result<String, Box<dyn Error>> {
    let dir = attack_root.join(slug).join("deterministic").join(step_name);
    fs::create_dir_all(&dir)?;
    let log = format!("reviewed step {step_name} ok\n").into_bytes();
    fs::write(dir.join("inspection.log"), &log)?;
    let res_bytes = serde_json::to_vec(&json!({
        "step": step_name,
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(&log)
    }))?;
    fs::write(dir.join("result.json"), &res_bytes)?;
    Ok(compute_sha256_hex(&res_bytes))
}

fn compute_test_delivered_acceptance_digest(acc: &Value) -> Result<String, Box<dyn Error>> {
    let mut proj = Map::new();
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
        if let Some(val) = acc.get(key)
            && !val.is_null()
        {
            proj.insert(key.to_string(), val.clone());
        }
    }
    Ok(compute_canonical_digest(&Value::Object(proj))?)
}

fn compute_test_delivered_route_digest(route: &Value) -> Result<String, Box<dyn Error>> {
    let mut proj = Map::new();
    for key in [
        "id",
        "conclusion",
        "premises",
        "classification",
        "establishment",
    ] {
        if let Some(val) = route.get(key)
            && !val.is_null()
        {
            proj.insert(key.to_string(), val.clone());
        }
    }
    Ok(compute_canonical_digest(&Value::Object(proj))?)
}

struct AttestReviewArgs<'a> {
    review_role: &'a str,
    target_id: &'a str,
    contract_digest: &'a str,
    tag: &'a str,
}

fn record_attested_review_in_verifier(
    attack_root: &Path,
    ws: &Path,
    verifier_dir: &Path,
    ws_rev: &mut u64,
    tree_rev: &mut u64,
    args: &AttestReviewArgs<'_>,
) -> Result<String, Box<dyn Error>> {
    let pkt = execute_search_command_in_verifier_dir(
        attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(args.target_id),
            spec: json!({}),
            workspace_root: Some(ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(verifier_dir),
    )?;
    let pkt_sha = pkt["checkpoint_sha256"]
        .as_str()
        .or_else(|| pkt["packet_sha256"].as_str())
        .ok_or("missing packet digest")?
        .to_string();
    let objective_id = pkt["objective_id"]
        .as_str()
        .ok_or("missing objective_id")?
        .to_string();
    let asg_id = format!("asg-{}", args.tag);
    let run_id = format!("run-{}", args.tag);
    let reviewer_id = format!("rev-{}", args.tag);
    let is_ckpt = args.target_id.starts_with("checkpoint-");
    let mut out_doc = json!({
        "decision": "approve",
        "objective_id": objective_id,
        "contract_digest": args.contract_digest,
        "target_id": args.target_id,
        "packet_sha256": pkt_sha,
        "reviewer_id": reviewer_id,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    if is_ckpt {
        out_doc["checkpoint_sha256"] = json!(pkt_sha);
    }
    if args.review_role == "route" {
        out_doc["classification"] = json!("analytical");
    }
    let store = ResearchStore::open(ws, false)?;
    let out_ref = store.build_artifact_store().put_bytes(
        encode_canonical_json(&out_doc)?.as_bytes(),
        "application/json",
    )?;
    let mut ctx = json!({
        "objective_id": objective_id,
        "contract_digest": args.contract_digest,
        "target_id": args.target_id,
        "packet_sha256": pkt_sha,
        "native_packet": pkt["packet"]
    });
    if is_ckpt {
        ctx["checkpoint_sha256"] = json!(pkt_sha);
    }
    let assignment_role = if args.review_role == "proposal" {
        "native_math"
    } else {
        "result"
    };
    let review_kind = if args.review_role == "proposal" {
        "proposal"
    } else {
        "result"
    };
    *ws_rev = create_review_assignment(
        ws,
        json!({
            "id": asg_id,
            "dossier_id": args.target_id,
            "role": assignment_role,
            "route_id": "route-openai",
            "reviewer_id": reviewer_id,
            "author_id": "author-1",
            "context": ctx
        }),
        *ws_rev,
        &format!("ca-{}", args.tag),
    )?["revision"]
        .as_u64()
        .ok_or("ws_rev")?;
    *ws_rev = record_review_run(
        ws,
        json!({
            "id": run_id,
            "assignment_id": asg_id,
            "route_id": "route-openai",
            "status": "completed",
            "output": out_ref,
            "context_evidence": build_verified_context_evidence(),
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"}
        }),
        *ws_rev,
        &format!("rr-{}", args.tag),
    )?["revision"]
        .as_u64()
        .ok_or("ws_rev")?;
    let rev_res = execute_search_command_in_verifier_dir(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": args.target_id,
                "kind": review_kind,
                "decision": "approve",
                "reviewer": {"id": reviewer_id, "attestation_id": format!("review-assignment:{asg_id}")},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws),
            expected_revision: Some(*tree_rev),
            request_id: Some(&format!("tr-{}", args.tag)),
            is_check: false,
        },
        Some(verifier_dir),
    )?;
    *tree_rev = rev_res["revision"].as_u64().ok_or("tree_rev")?;
    Ok(asg_id)
}

fn clone_problem_workspace_full_lineage(
    src_ws: &Path,
    stmt_text: &str,
    mutated_summary: &Value,
    mutated_acc_links: Option<&[(String, Value)]>,
    mutated_route_links: Option<&[(String, Value)]>,
) -> Result<(TempDir, PathBuf, String, u64), Box<dyn Error>> {
    let orig_store = ResearchStore::open(src_ws, false)?;
    let orig_snap = orig_store.load_snapshot()?;
    let ptr_key = compute_canonical_digest(&json!({
        "attack_root": mutated_summary["attack_root"],
        "objective_id": mutated_summary["objective_id"],
    }))?;
    let mut dig_body = mutated_summary.clone();
    if let Some(obj) = dig_body.as_object_mut() {
        obj.remove("provenance");
        obj.remove("recorded_at");
        obj.remove("recorded_revision");
    }
    let m_dig = compute_canonical_digest(&dig_body)?;
    let td = tempdir()?;
    let m_ws = td.path().join("ws-clone");
    let _ = init_problem_with_openai_route(&m_ws, stmt_text)?;

    let src_cas = src_ws.join("research/sources/objects");
    let dst_cas = m_ws.join("research/sources/objects");
    fs::create_dir_all(&dst_cas)?;
    if src_cas.is_dir() {
        for entry in fs::read_dir(&src_cas)? {
            let entry = entry?;
            if entry.path().is_file() {
                fs::copy(entry.path(), dst_cas.join(entry.file_name()))?;
            }
        }
    }

    let m_store = ResearchStore::open(&m_ws, false)?;
    let m_rev = m_store.mutate_serialized("test.seed_full_clone", json!({}), "sfc", |tx, _| {
        for kind in [
            "review_route",
            "review_route_probe",
            "review_assignment",
            "review_invocation",
            "review_attempt",
            "review_run",
            "native_step_verification",
        ] {
            for (k, v) in orig_snap.list_kind(kind) {
                tx.put_record(kind, &k, v)?;
            }
        }
        tx.put_record("native_attempt", &m_dig, mutated_summary.clone())?;
        tx.put_record(
            "native_attempt_current",
            &ptr_key,
            json!({
                "attack_root": mutated_summary["attack_root"],
                "objective_id": mutated_summary["objective_id"],
                "native_attempt_digest": m_dig,
                "summary_policy_version": mutated_summary.get("summary_policy_version").cloned().unwrap_or(json!(2)),
                "recorded_revision": 1
            }),
        )?;
        match mutated_acc_links {
            Some(links) => {
                for (k, v) in links {
                    let mut nv = v.clone();
                    nv["native_attempt_digest"] = json!(m_dig);
                    tx.put_record("native_acceptance_review", k, nv)?;
                }
            }
            None => {
                for (k, mut v) in orig_snap.list_kind("native_acceptance_review") {
                    v["native_attempt_digest"] = json!(m_dig);
                    tx.put_record("native_acceptance_review", &k, v)?;
                }
            }
        }
        match mutated_route_links {
            Some(links) => {
                for (k, v) in links {
                    let mut nv = v.clone();
                    nv["native_attempt_digest"] = json!(m_dig);
                    tx.put_record("native_route_review", k, nv)?;
                }
            }
            None => {
                for (k, mut v) in orig_snap.list_kind("native_route_review") {
                    v["native_attempt_digest"] = json!(m_dig);
                    tx.put_record("native_route_review", &k, v)?;
                }
            }
        }
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("m_rev")?;
    Ok((td, m_ws, m_dig, m_rev))
}

fn has_obligation(readiness: &Value, code: &str) -> bool {
    readiness
        .get("obligations")
        .and_then(Value::as_array)
        .is_some_and(|obs| {
            obs.iter()
                .any(|o| o.get("code").and_then(Value::as_str) == Some(code))
        })
}

// =========================================================================
// 1 (P0-1 & P1-3 negative): Coordinated checkpoint candidate mutation AND
//    changed reviewed route premises retaining original authenticated review
//    packet + checkpoint_sha256 + review lineage MUST be refused by BOTH
//    record_problem_attempt and live readiness. Also verify v2 -> v1 review
//    policy downgrade is refused with `native_review_policy_downgrade_refused`.
// =========================================================================
#[test]
fn round19_p0_1_coordinated_checkpoint_and_route_subject_tampering_refused() -> TestResult {
    let td = tempdir()?;
    let verifier_dir = td.path().join("verifier");
    let ws = td.path().join("ws");
    let att_root = td.path().join("attack");
    seed_study_blobs(&att_root)?;
    let stmt_root = "For every integer n >= 1, root conjecture R19(n) holds.";
    let stmt_p1 = "For every integer n >= 1, premise lemma P1_19(n) holds.";
    let stmt_p2 = "For every integer n >= 1, alternative lemma P2_19(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt_root)?;

    let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: Option<u64>, req: &str| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: r,
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let init_r = run(
        "init",
        None,
        build_contract("n-root", stmt_root, "reviewed"),
        None,
        "init",
    )?;
    let mut tree_rev = init_r["revision"].as_u64().ok_or("rev")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();

    let claim_root = build_claim(stmt_root, "round19_regression", "reviewed");
    let claim_p1 = build_claim(stmt_p1, "r19_p1", "reviewed");
    let claim_p2 = build_claim(stmt_p2, "r19_p2", "reviewed");

    // Propose + admit root node.
    let pr_root = run(
        "propose",
        None,
        build_proposal("direct", "n-root", claim_root, None, None),
        Some(tree_rev),
        "p-root",
    )?;
    tree_rev = pr_root["revision"].as_u64().ok_or("rev")?;
    let pid_root = pr_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "proposal",
            target_id: &pid_root,
            contract_digest: &cdig,
            tag: "rp-root",
        },
    )?;
    let adm_root = run(
        "admit",
        Some(&pid_root),
        json!({}),
        Some(tree_rev),
        "adm-root",
    )?;
    tree_rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let nid_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    // Propose + admit P1 with reduction route (obligation-000002 -> obligation-000001).
    let pr_p1 = run(
        "propose",
        None,
        build_proposal(
            "reduction",
            "n-p1",
            claim_p1.clone(),
            Some(&nid_root),
            Some(json!({
                "conclusion": "obligation-000001",
                "premises": ["obligation-000002"]
            })),
        ),
        Some(tree_rev),
        "p-p1",
    )?;
    tree_rev = pr_p1["revision"].as_u64().ok_or("rev")?;
    let pid_p1 = pr_p1["result"]["proposal_id"]
        .as_str()
        .ok_or("pid_p1")?
        .to_string();
    let ob_p1 = pr_p1["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_p1")?
        .to_string();
    let route_id = pr_p1["result"]["route_id"]
        .as_str()
        .unwrap_or("route-000001")
        .to_string();
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "proposal",
            target_id: &pid_p1,
            contract_digest: &cdig,
            tag: "rp-p1",
        },
    )?;
    let adm_p1 = run("admit", Some(&pid_p1), json!({}), Some(tree_rev), "adm-p1")?;
    tree_rev = adm_p1["revision"].as_u64().ok_or("rev")?;
    let nid_p1 = adm_p1["result"]["node_id"]
        .as_str()
        .ok_or("nid_p1")?
        .to_string();
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "route",
            target_id: &route_id,
            contract_digest: &cdig,
            tag: "rr-route",
        },
    )?;

    // Propose + admit P2 as an independent second obligation.
    let pr_p2 = run(
        "propose",
        None,
        build_proposal("direct", "n-p2", claim_p2.clone(), Some(&nid_root), None),
        Some(tree_rev),
        "p-p2",
    )?;
    tree_rev = pr_p2["revision"].as_u64().ok_or("rev")?;
    let pid_p2 = pr_p2["result"]["proposal_id"]
        .as_str()
        .ok_or("pid_p2")?
        .to_string();
    let ob_p2 = pr_p2["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_p2")?
        .to_string();
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "proposal",
            target_id: &pid_p2,
            contract_digest: &cdig,
            tag: "rp-p2",
        },
    )?;
    let adm_p2 = run("admit", Some(&pid_p2), json!({}), Some(tree_rev), "adm-p2")?;
    tree_rev = adm_p2["revision"].as_u64().ok_or("rev")?;
    let nid_p2 = adm_p2["result"]["node_id"]
        .as_str()
        .ok_or("nid_p2")?
        .to_string();

    // Prove both P1 and P2 genuinely.
    let mut prove_node = |nid: &str,
                          slug: &str,
                          oid: &str,
                          claim: &Value,
                          tag: &str|
     -> Result<String, Box<dyn Error>> {
        tree_rev = run(
            "begin",
            Some(nid),
            json!({"move": 1, "author_id": "author-1"}),
            Some(tree_rev),
            &format!("beg-{tag}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let ev_sha = write_reviewed_step_evidence(&att_root, slug, &format!("step-{tag}"))?;
        let ck = run(
            "checkpoint",
            Some(nid),
            json!({
                "kind": "proof",
                "outcome": "proof",
                "standard": "reviewed",
                "obligation_id": oid,
                "claim": claim,
                "dependency_ids": [],
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_sha]
            }),
            Some(tree_rev),
            &format!("ck-{tag}"),
        )?;
        tree_rev = ck["revision"].as_u64().ok_or("rev")?;
        let ck_id = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_id")?
            .to_string();
        ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
        let _ = record_attested_review_in_verifier(
            &att_root,
            &ws,
            &verifier_dir,
            &mut ws_rev,
            &mut tree_rev,
            &AttestReviewArgs {
                review_role: "result",
                target_id: &ck_id,
                contract_digest: &cdig,
                tag: &format!("rc-{tag}"),
            },
        )?;
        let acc = run(
            "accept",
            Some(&ck_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            Some(tree_rev),
            &format!("acc-{tag}"),
        )?;
        tree_rev = acc["revision"].as_u64().ok_or("rev")?;
        tree_rev = run(
            "retreat",
            Some(nid),
            json!({"criterion_id":"switch methods","reason": "done"}),
            Some(tree_rev),
            &format!("ret-{tag}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok(acc["result"]["acceptance_id"]
            .as_str()
            .ok_or("acc_id")?
            .to_string())
    };

    let acc_p1 = prove_node(&nid_p1, "n-p1", &ob_p1, &claim_p1, "p1")?;
    let acc_p2 = prove_node(&nid_p2, "n-p2", &ob_p2, &claim_p2, "p2")?;

    let deliv = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(tree_rev),
        "deliv-r19",
    )?;
    let good_dig = deliv["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("good_dig")?
        .to_string();
    let store = ResearchStore::open(&ws, false)?;
    let orig_snap = store.load_snapshot()?;
    let good_summary = orig_snap
        .get_record("native_attempt", &good_dig)
        .cloned()
        .ok_or("good_summary")?;

    // Positive control: unmodified clone succeeds in BOTH record_problem_attempt AND live readiness!
    {
        let (_td_ok, ok_ws, ok_dig, ok_rev) =
            clone_problem_workspace_full_lineage(&ws, stmt_root, &good_summary, None, None)?;
        let _ = record_problem_attempt_in_verifier_dir(
            &ok_ws,
            json!({
                "id": "pa-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": ok_dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            ok_rev,
            "pa-ok",
            Some(&verifier_dir),
        )?;
        let ok_readiness =
            assess_problem_post_readiness_in_verifier_dir(&ok_ws, Some(&verifier_dir))?;
        assert!(
            has_obligation(&ok_readiness, "problem_attempt_resolved"),
            "unmodified clone must resolve cleanly: {ok_readiness}"
        );
        assert!(
            !has_obligation(&ok_readiness, "problem_attempt_current_binding_invalid"),
            "unmodified clone must have clean binding: {ok_readiness}"
        );
    }

    // Attack A: Coordinated checkpoint candidate mutation retaining original authenticated packet,
    // original checkpoint_sha256, original review lineage, AND even re-syncing delivered_acceptance_digest!
    {
        let mut mut_sum = good_summary.clone();
        let acc_idx = mut_sum["acceptances"]
            .as_array()
            .ok_or("accs")?
            .iter()
            .position(|a| a["id"].as_str() == Some(acc_p1.as_str()))
            .ok_or("acc_p1 idx")?;
        let ck_id = mut_sum["acceptances"][acc_idx]["checkpoint_id"]
            .as_str()
            .ok_or("ck_id")?
            .to_string();
        let ck_idx = mut_sum["checkpoints"]
            .as_array()
            .ok_or("ckpts")?
            .iter()
            .position(|c| c["id"].as_str() == Some(ck_id.as_str()))
            .ok_or("ck idx")?;
        mut_sum["checkpoints"][ck_idx]["result_candidate"]["classification"] =
            json!("computational");
        let new_cdig =
            compute_canonical_digest(&mut_sum["checkpoints"][ck_idx]["result_candidate"])?;
        mut_sum["checkpoints"][ck_idx]["result_candidate_digest"] = json!(new_cdig);
        mut_sum["acceptances"][acc_idx]["classification"] = json!("computational");
        mut_sum["acceptances"][acc_idx]["result_candidate_digest"] = json!(new_cdig);
        let synced_acc_dig =
            compute_test_delivered_acceptance_digest(&mut_sum["acceptances"][acc_idx])?;
        let synced_acc_links: Vec<(String, Value)> = orig_snap
            .list_kind("native_acceptance_review")
            .into_iter()
            .map(|(k, mut v)| {
                if v["acceptance_id"].as_str() == Some(acc_p1.as_str()) {
                    v["delivered_acceptance_digest"] = json!(synced_acc_dig);
                }
                (k, v)
            })
            .collect();
        let (_td_a, m_ws, m_dig, m_rev) = clone_problem_workspace_full_lineage(
            &ws,
            stmt_root,
            &mut_sum,
            Some(&synced_acc_links),
            None,
        )?;
        let err_a = record_problem_attempt_in_verifier_dir(
            &m_ws,
            json!({
                "id": "pa-cand-mut",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            m_rev,
            "pa-cand-mut",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("coordinated checkpoint candidate mutation MUST be rejected")?;
        assert!(
            err_a.to_string().contains("native_review_subject_mismatch"),
            "expected native_review_subject_mismatch on candidate mutation, got: {err_a}"
        );
        let m_store = ResearchStore::open(&m_ws, false)?;
        let _ = m_store.mutate_serialized("test.seed_pa_a", json!({}), "s-pa-a", |tx, _| {
            tx.put_record(
                "problem_attempt",
                "pa-cand-mut",
                json!({
                    "id": "pa-cand-mut",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []}
                }),
            )?;
            Ok(json!({}))
        })?;
        let r_a = assess_problem_post_readiness_in_verifier_dir(&m_ws, Some(&verifier_dir))?;
        assert!(
            has_obligation(&r_a, "problem_attempt_current_binding_invalid"),
            "live readiness must reject coordinated candidate mutation: {r_a}"
        );
    }

    // Attack B: Changed reviewed route premises (P1 -> P2) retaining original route review
    // assignment + original packet_sha256 + even updating delivered_route_digest!
    {
        let mut mut_sum = good_summary.clone();
        mut_sum["routes"][0]["premises"] = json!([ob_p2]);
        mut_sum["state"]["root_witness_acceptance_ids"] = json!([acc_p2]);
        let synced_route_dig = compute_test_delivered_route_digest(&mut_sum["routes"][0])?;
        let synced_route_links: Vec<(String, Value)> = orig_snap
            .list_kind("native_route_review")
            .into_iter()
            .map(|(k, mut v)| {
                if v["route_id"].as_str() == Some(route_id.as_str()) {
                    v["delivered_route_digest"] = json!(synced_route_dig);
                }
                (k, v)
            })
            .collect();
        let (_td_b, m_ws, m_dig, m_rev) = clone_problem_workspace_full_lineage(
            &ws,
            stmt_root,
            &mut_sum,
            None,
            Some(&synced_route_links),
        )?;
        let err_b = record_problem_attempt_in_verifier_dir(
            &m_ws,
            json!({
                "id": "pa-route-mut",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            m_rev,
            "pa-route-mut",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("changed reviewed route premises MUST be rejected")?;
        assert!(
            err_b
                .to_string()
                .contains("native_route_review_subject_mismatch"),
            "expected native_route_review_subject_mismatch on route premise mutation, got: {err_b}"
        );
        let m_store = ResearchStore::open(&m_ws, false)?;
        let _ = m_store.mutate_serialized("test.seed_pa_b", json!({}), "s-pa-b", |tx, _| {
            tx.put_record(
                "problem_attempt",
                "pa-route-mut",
                json!({
                    "id": "pa-route-mut",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []}
                }),
            )?;
            Ok(json!({}))
        })?;
        let r_b = assess_problem_post_readiness_in_verifier_dir(&m_ws, Some(&verifier_dir))?;
        assert!(
            has_obligation(&r_b, "problem_attempt_current_binding_invalid"),
            "live readiness must reject changed reviewed route premises: {r_b}"
        );
    }

    // Attack C1 (P1-3 negative control): Link-only downgrade on genuine v2 acceptance
    // (`review.strict_envelope: false`, `review.acceptance_policy_version: 1`) MUST be refused
    // with `native_review_policy_mismatch`.
    {
        let downgrade_links: Vec<(String, Value)> = orig_snap
            .list_kind("native_acceptance_review")
            .into_iter()
            .map(|(k, mut v)| {
                if v["acceptance_id"].as_str() == Some(acc_p1.as_str()) {
                    v["review"]["strict_envelope"] = json!(false);
                    v["review"]["acceptance_policy_version"] = json!(1);
                }
                (k, v)
            })
            .collect();
        let (_td_c1, m_ws, m_dig, m_rev) = clone_problem_workspace_full_lineage(
            &ws,
            stmt_root,
            &good_summary,
            Some(&downgrade_links),
            None,
        )?;
        let err_c1 = record_problem_attempt_in_verifier_dir(
            &m_ws,
            json!({
                "id": "pa-downgrade-link",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            m_rev,
            "pa-downgrade-link",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("v2 -> v1 review link downgrade MUST be rejected")?;
        assert!(
            err_c1.to_string().contains("native_review_policy_mismatch"),
            "expected native_review_policy_mismatch, got: {err_c1}"
        );
    }

    // Attack C2 (P1-3 negative control): Coordinated downgrade setting `witness_mode: "historical_v1_closure"`,
    // `acc.acceptance_policy_version: 1`, `review.strict_envelope: false`, `review.acceptance_policy_version: 1`,
    // and re-syncing `delivered_acceptance_digest` on a genuine v2 acceptance MUST STILL be refused!
    {
        let mut mut_sum = good_summary.clone();
        mut_sum["state"]["witness_mode"] = json!("historical_v1_closure");
        let acc_idx = mut_sum["acceptances"]
            .as_array()
            .ok_or("accs")?
            .iter()
            .position(|a| a["id"].as_str() == Some(acc_p1.as_str()))
            .ok_or("acc_p1 idx")?;
        mut_sum["acceptances"][acc_idx]["acceptance_policy_version"] = json!(1);
        let synced_acc_dig =
            compute_test_delivered_acceptance_digest(&mut_sum["acceptances"][acc_idx])?;
        let downgrade_links: Vec<(String, Value)> = orig_snap
            .list_kind("native_acceptance_review")
            .into_iter()
            .map(|(k, mut v)| {
                if v["acceptance_id"].as_str() == Some(acc_p1.as_str()) {
                    v["review"]["strict_envelope"] = json!(false);
                    v["review"]["acceptance_policy_version"] = json!(1);
                    v["delivered_acceptance_digest"] = json!(synced_acc_dig);
                }
                (k, v)
            })
            .collect();
        let (_td_c2, m_ws, m_dig, m_rev) = clone_problem_workspace_full_lineage(
            &ws,
            stmt_root,
            &mut_sum,
            Some(&downgrade_links),
            None,
        )?;
        let err_c2 = record_problem_attempt_in_verifier_dir(
            &m_ws,
            json!({
                "id": "pa-downgrade-coord",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            m_rev,
            "pa-downgrade-coord",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("coordinated v2 -> v1 downgrade MUST be rejected")?;
        assert!(
            err_c2
                .to_string()
                .contains("native_review_policy_downgrade_refused")
                || err_c2
                    .to_string()
                    .contains("native_attempt_historical_downgrade_refused"),
            "expected policy/historical downgrade refusal, got: {err_c2}"
        );
    }

    Ok(())
}

// =========================================================================
// 2 (P1-1): Definite counterexample on R opposed ONLY by a proof depending
//    on an undefined (unstratified A <-> B) obligation remains independently
//    eligible in BOTH direct-dependency AND route-mediated forms, in BOTH
//    live controller and delivered-summary validators.
// =========================================================================
#[test]
fn round19_p1_1_definite_counterexample_survives_undefined_dependent_proof() -> TestResult {
    for route_mediated in [false, true] {
        let label = if route_mediated {
            "route_mediated"
        } else {
            "direct_dependency"
        };
        let td = tempdir()?;
        let verifier_dir = td.path().join("verifier");
        let ws = td.path().join("ws");
        let att_root = td.path().join("attack");
        seed_study_blobs(&att_root)?;
        let stmt_r = "For every integer n >= 1, root claim R_p11(n) holds.";
        let stmt_a = "For every integer n >= 1, cycle claim A_p11(n) holds.";
        let stmt_b = "For every integer n >= 1, cycle claim B_p11(n) holds.";
        let stmt_c = "For every integer n >= 1, helper claim C_p11(n) holds.";
        let stmt_d = "For every integer n >= 1, switch claim D_p11(n) holds.";
        let mut ws_rev = init_problem_with_openai_route(&ws, stmt_r)?;

        let run =
            |cmd: &'static str, target: Option<&str>, spec: Value, r: Option<u64>, req: &str| {
                execute_search_command_in_verifier_dir(
                    &att_root,
                    &SearchCommandRequest {
                        command: cmd,
                        target,
                        spec,
                        workspace_root: Some(&ws),
                        expected_revision: r,
                        request_id: Some(req),
                        is_check: false,
                    },
                    Some(&verifier_dir),
                )
            };

        let init_r = run(
            "init",
            None,
            build_contract("n-r", stmt_r, "reviewed"),
            None,
            "init",
        )?;
        let mut tree_rev = init_r["revision"].as_u64().ok_or("rev")?;
        let cdig = init_r["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();

        let claim_r = build_claim(stmt_r, "round19_regression", "reviewed");
        let claim_a = build_claim(stmt_a, "r19_p11_a", "reviewed");
        let claim_b = build_claim(stmt_b, "r19_p11_b", "reviewed");
        let claim_c = build_claim(stmt_c, "r19_p11_c", "reviewed");
        let claim_d = build_claim(stmt_d, "r19_p11_d", "reviewed");

        let mut propose_and_admit =
            |method: &str,
             slug: &str,
             claim: Value,
             parent: Option<&str>,
             route: Option<Value>,
             tag: &str|
             -> Result<(String, String, Option<String>), Box<dyn Error>> {
                let pr = run(
                    "propose",
                    None,
                    build_proposal(method, slug, claim, parent, route),
                    Some(tree_rev),
                    &format!("pr-{tag}"),
                )?;
                tree_rev = pr["revision"].as_u64().ok_or("rev")?;
                let pid = pr["result"]["proposal_id"]
                    .as_str()
                    .ok_or("pid")?
                    .to_string();
                let oid = pr["result"]["obligation_id"]
                    .as_str()
                    .ok_or("oid")?
                    .to_string();
                let rid = pr["result"]["route_id"].as_str().map(str::to_string);
                ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
                let _ = record_attested_review_in_verifier(
                    &att_root,
                    &ws,
                    &verifier_dir,
                    &mut ws_rev,
                    &mut tree_rev,
                    &AttestReviewArgs {
                        review_role: "proposal",
                        target_id: &pid,
                        contract_digest: &cdig,
                        tag: &format!("rp-{tag}"),
                    },
                )?;
                let adm = run(
                    "admit",
                    Some(&pid),
                    json!({}),
                    Some(tree_rev),
                    &format!("adm-{tag}"),
                )?;
                tree_rev = adm["revision"].as_u64().ok_or("rev")?;
                let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
                Ok((nid, oid, rid))
            };

        let (nid_r, oid_r, _) =
            propose_and_admit("direct", "n-r", claim_r.clone(), None, None, "r")?;
        let (nid_a, oid_a, route_a_r) = if route_mediated {
            propose_and_admit(
                "reduction",
                "n-a",
                claim_a.clone(),
                Some(&nid_r),
                Some(json!({
                    "conclusion": "obligation-000001",
                    "premises": ["obligation-000002"]
                })),
                "a",
            )?
        } else {
            propose_and_admit("direct", "n-a", claim_a.clone(), Some(&nid_r), None, "a")?
        };
        let (nid_b, oid_b, _) =
            propose_and_admit("direct", "n-b", claim_b.clone(), Some(&nid_r), None, "b")?;
        let (nid_c, oid_c, _) =
            propose_and_admit("direct", "n-c", claim_c.clone(), Some(&nid_r), None, "c")?;
        let (nid_d, oid_d, _) =
            propose_and_admit("direct", "n-d", claim_d.clone(), Some(&nid_r), None, "d")?;
        let (nid_r2, _, _) =
            propose_and_admit("direct", "n-r2", claim_r.clone(), Some(&nid_r), None, "r2")?;
        let (nid_a2, _, _) =
            propose_and_admit("direct", "n-a2", claim_a.clone(), Some(&nid_r), None, "a2")?;
        let (nid_b2, _, _) =
            propose_and_admit("direct", "n-b2", claim_b.clone(), Some(&nid_r), None, "b2")?;
        let (nid_c2, _, _) =
            propose_and_admit("direct", "n-c2", claim_c.clone(), Some(&nid_r), None, "c2")?;
        let (nid_d2, _, _) =
            propose_and_admit("direct", "n-d2", claim_d.clone(), Some(&nid_r), None, "d2")?;

        if let Some(ref rid) = route_a_r {
            ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
            let _ = record_attested_review_in_verifier(
                &att_root,
                &ws,
                &verifier_dir,
                &mut ws_rev,
                &mut tree_rev,
                &AttestReviewArgs {
                    review_role: "route",
                    target_id: rid,
                    contract_digest: &cdig,
                    tag: "rr-a-r",
                },
            )?;
        }

        let mut accept_on = |nid: &str,
                             slug: &str,
                             oid: &str,
                             claim: &Value,
                             outcome: &str,
                             deps: &[&str],
                             tag: &str|
         -> Result<String, Box<dyn Error>> {
            tree_rev = run(
                "begin",
                Some(nid),
                json!({"move": 1, "author_id": "author-1"}),
                Some(tree_rev),
                &format!("beg-{tag}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let ev_sha = write_reviewed_step_evidence(&att_root, slug, &format!("step-{tag}"))?;
            let ck = run(
                "checkpoint",
                Some(nid),
                json!({
                    "kind": "proof",
                    "outcome": outcome,
                    "standard": "reviewed",
                    "obligation_id": oid,
                    "claim": claim,
                    "dependency_ids": deps,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "evidence_digests": [ev_sha]
                }),
                Some(tree_rev),
                &format!("ck-{tag}"),
            )?;
            tree_rev = ck["revision"].as_u64().ok_or("rev")?;
            let ck_id = ck["result"]["checkpoint_id"]
                .as_str()
                .ok_or("ck_id")?
                .to_string();
            ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
            let _ = record_attested_review_in_verifier(
                &att_root,
                &ws,
                &verifier_dir,
                &mut ws_rev,
                &mut tree_rev,
                &AttestReviewArgs {
                    review_role: "result",
                    target_id: &ck_id,
                    contract_digest: &cdig,
                    tag: &format!("rc-{tag}"),
                },
            )?;
            let acc = run(
                "accept",
                Some(&ck_id),
                json!({
                    "outcome": outcome,
                    "classification": "analytical",
                    "standard": "reviewed",
                    "dependency_ids": deps
                }),
                Some(tree_rev),
                &format!("acc-{tag}"),
            )?;
            tree_rev = acc["revision"].as_u64().ok_or("rev")?;
            tree_rev = run(
                "retreat",
                Some(nid),
                json!({"criterion_id":"switch methods","reason": "switch"}),
                Some(tree_rev),
                &format!("ret-{tag}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            Ok(acc["result"]["acceptance_id"]
                .as_str()
                .ok_or("acc_id")?
                .to_string())
        };

        // Construct an authentic unstratified negative 2-cycle A <-> B via 100% legal live commands:
        // 1. Accept unconditional pf_D, pf_C, pf_A, and pf_B(pf_C).
        let pf_d = accept_on(&nid_d, "n-d", &oid_d, &claim_d, "proof", &[], "pfd")?;
        let pf_c = accept_on(&nid_c, "n-c", &oid_c, &claim_c, "proof", &[], "pfc")?;
        let pf_a = accept_on(&nid_a, "n-a", &oid_a, &claim_a, "proof", &[], "pfa")?;
        let pf_b = accept_on(&nid_b, "n-b", &oid_b, &claim_b, "proof", &[&pf_c], "pfb")?;

        // 2. Establish positive opposition on R depending on A (direct pf_R(pf_A) or route A -> R).
        if !route_mediated {
            let _pf_r = accept_on(&nid_r, "n-r", &oid_r, &claim_r, "proof", &[&pf_a], "pfr")?;
        }

        // 3. Accept ce_A(pf_B) while B is proved (A becomes conflicted).
        let _ce_a = accept_on(
            &nid_a2,
            "n-a2",
            &oid_a,
            &claim_a,
            "counterexample",
            &[&pf_b],
            "cea",
        )?;
        // 4. Temporarily defeat C via ce_C(pf_D) -> defeats pf_B -> defeats ce_A -> A is proved again!
        let _ce_c = accept_on(
            &nid_c2,
            "n-c2",
            &oid_c,
            &claim_c,
            "counterexample",
            &[&pf_d],
            "cec",
        )?;
        // 5. Accept ce_B(pf_A) legally while A is cleanly proved!
        let _ce_b = accept_on(
            &nid_b2,
            "n-b2",
            &oid_b,
            &claim_b,
            "counterexample",
            &[&pf_a],
            "ceb",
        )?;
        // 6. Accept unconditional ce_D() -> D conflicted -> defeats ce_C -> C returns to definitely proved ->
        //    pf_B reactivates -> A and B now form an exact unstratified negative 2-cycle (U* \ L* = {A, B})!
        let _ce_d = accept_on(
            &nid_d2,
            "n-d2",
            &oid_d,
            &claim_d,
            "counterexample",
            &[],
            "ced",
        )?;

        // 7. Add unconditional definite counterexample ce_R on R!
        let ce_r = accept_on(
            &nid_r2,
            "n-r2",
            &oid_r,
            &claim_r,
            "counterexample",
            &[],
            "cer",
        )?;

        let deliv = run(
            "deliver-attempt",
            None,
            json!({"workspace": ws.display().to_string()}),
            Some(tree_rev),
            "deliv-p11",
        )?;
        let dig = deliv["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();
        let store = ResearchStore::open(&ws, false)?;
        let snap = store.load_snapshot()?;
        let native = snap.get_record("native_attempt", &dig).ok_or("native")?;

        // Controller AND delivered validator MUST agree: R is resolved as counterexample!
        assert_eq!(
            native["state"]["root_resolution_eligible"],
            json!(true),
            "{label}: definite counterexample on R must not be suppressed by undefined-dependent proof: {native}"
        );
        assert_eq!(
            native["state"]["root_resolution_outcome"],
            json!("counterexample"),
            "{label}: expected counterexample outcome"
        );
        assert_eq!(
            native["state"]["root_witness_acceptance_ids"],
            json!([ce_r]),
            "{label}: witness must be exact definite counterexample ce_R"
        );
        assert!(
            is_native_attempt_resolved(native),
            "{label}: delivered validator must resolve R as counterexample"
        );
        let ce_r_val = native["acceptances"]
            .as_array()
            .ok_or("accs")?
            .iter()
            .find(|a| a["id"].as_str() == Some(ce_r.as_str()))
            .ok_or("ce_r_val")?;
        assert!(
            is_native_acceptance_eligible_for_credit(native, ce_r_val),
            "{label}: ce_R must remain independently eligible for credit"
        );
        let _ = record_problem_attempt_in_verifier_dir(
            &ws,
            json!({
                "id": "pa-p11-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            snap.revision,
            "pa-p11-ok",
            Some(&verifier_dir),
        )?;
        let r_p11 = assess_problem_post_readiness_in_verifier_dir(&ws, Some(&verifier_dir))?;
        assert!(
            has_obligation(&r_p11, "problem_attempt_resolved"),
            "{label}: parent readiness must see R resolved by definite counterexample: {r_p11}"
        );
    }
    Ok(())
}

// =========================================================================
// 3 (P1-2): Invalid non-root checkpoint OR missing live review cited as an
//    unresolved-attempt foothold MUST be refused in credit helper,
//    record_problem_attempt, and live readiness.
// =========================================================================
#[test]
fn round19_p1_2_unresolved_attempt_foothold_requires_valid_checkpoint_and_live_review() -> TestResult
{
    let td = tempdir()?;
    let verifier_dir = td.path().join("verifier");
    let ws = td.path().join("ws");
    let att_root = td.path().join("attack");
    seed_study_blobs(&att_root)?;
    let stmt_root = "For every integer n >= 1, unresolved parent conjecture U(n) holds.";
    let stmt_sub = "For every integer n >= 1, non-root foothold lemma F(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt_root)?;

    let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: Option<u64>, req: &str| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: r,
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let init_r = run(
        "init",
        None,
        build_contract("n-root", stmt_root, "reviewed"),
        None,
        "init",
    )?;
    let mut tree_rev = init_r["revision"].as_u64().ok_or("rev")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();

    let claim_root = build_claim(stmt_root, "round19_regression", "reviewed");
    let claim_sub = build_claim(stmt_sub, "r19_p12_sub", "reviewed");

    let pr_root = run(
        "propose",
        None,
        build_proposal("direct", "n-root", claim_root, None, None),
        Some(tree_rev),
        "p-root",
    )?;
    tree_rev = pr_root["revision"].as_u64().ok_or("rev")?;
    let pid_root = pr_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "proposal",
            target_id: &pid_root,
            contract_digest: &cdig,
            tag: "rp-root",
        },
    )?;
    let adm_root = run(
        "admit",
        Some(&pid_root),
        json!({}),
        Some(tree_rev),
        "adm-root",
    )?;
    tree_rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let nid_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    let pr_sub = run(
        "propose",
        None,
        build_proposal("direct", "n-sub", claim_sub.clone(), Some(&nid_root), None),
        Some(tree_rev),
        "p-sub",
    )?;
    tree_rev = pr_sub["revision"].as_u64().ok_or("rev")?;
    let pid_sub = pr_sub["result"]["proposal_id"]
        .as_str()
        .ok_or("pid_sub")?
        .to_string();
    let ob_sub_id = pr_sub["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_sub")?
        .to_string();
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "proposal",
            target_id: &pid_sub,
            contract_digest: &cdig,
            tag: "rp-sub",
        },
    )?;
    let adm_sub = run(
        "admit",
        Some(&pid_sub),
        json!({}),
        Some(tree_rev),
        "adm-sub",
    )?;
    tree_rev = adm_sub["revision"].as_u64().ok_or("rev")?;
    let nid_sub = adm_sub["result"]["node_id"]
        .as_str()
        .ok_or("nid_sub")?
        .to_string();

    tree_rev = run(
        "begin",
        Some(&nid_sub),
        json!({"move": 1, "author_id": "author-1"}),
        Some(tree_rev),
        "beg-sub",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let res_sha = write_reviewed_step_evidence(&att_root, "n-sub", "step-sub")?;
    let ck = run(
        "checkpoint",
        Some(&nid_sub),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "obligation_id": ob_sub_id,
            "claim": claim_sub,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [res_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(tree_rev),
        "ck-sub",
    )?;
    tree_rev = ck["revision"].as_u64().ok_or("rev")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_id")?
        .to_string();
    ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "result",
            target_id: &ck_id,
            contract_digest: &cdig,
            tag: "rc-sub",
        },
    )?;
    let acc = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(tree_rev),
        "acc-sub",
    )?;
    tree_rev = acc["revision"].as_u64().ok_or("rev")?;
    let acc_sub_id = acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc_sub_id")?
        .to_string();

    let deliv = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(tree_rev),
        "deliv-p12",
    )?;
    let good_dig = deliv["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig")?
        .to_string();
    let store = ResearchStore::open(&ws, false)?;
    let good_summary = store
        .load_snapshot()?
        .get_record("native_attempt", &good_dig)
        .cloned()
        .ok_or("good_summary")?;
    assert_eq!(
        good_summary["state"]["root_resolution_eligible"],
        json!(false)
    );

    // Positive control: unmodified unresolved clone citing valid foothold succeeds in recording & readiness!
    {
        let (_td_ok, ok_ws, ok_dig, ok_rev) =
            clone_problem_workspace_full_lineage(&ws, stmt_root, &good_summary, None, None)?;
        let _ = record_problem_attempt_in_verifier_dir(
            &ok_ws,
            json!({
                "id": "pa-fh-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": ok_dig, "applicability": "direct"},
                "outcomes": {
                    "resolved": false,
                    "footholds": [{"claim": stmt_sub, "evidence": {"kind": "acceptance", "acceptance_id": acc_sub_id}}],
                    "unresolved": [{"description": "root still open"}],
                    "obstructions": []
                },
                "proportion": {"extension_reason": null}
            }),
            ok_rev,
            "pa-fh-ok",
            Some(&verifier_dir),
        )?;
        let r_ok = assess_problem_post_readiness_in_verifier_dir(&ok_ws, Some(&verifier_dir))?;
        assert!(
            !has_obligation(&r_ok, "problem_attempt_current_binding_invalid"),
            "valid unresolved foothold must pass live readiness: {r_ok}"
        );
    }

    // Negative A: Remove the non-root foothold's checkpoint from native_attempt.checkpoints!
    {
        let mut bad_ckpt = good_summary.clone();
        bad_ckpt["checkpoints"] = json!([]);
        assert!(
            !is_native_acceptance_eligible_for_credit(&bad_ckpt, &bad_ckpt["acceptances"][0]),
            "non-root acceptance with missing checkpoint must NOT be eligible for credit"
        );
        let (_td_a, m_ws, m_dig, m_rev) =
            clone_problem_workspace_full_lineage(&ws, stmt_root, &bad_ckpt, None, None)?;
        let err = record_problem_attempt_in_verifier_dir(
            &m_ws,
            json!({
                "id": "pa-fh-nockpt",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                "outcomes": {
                    "resolved": false,
                    "footholds": [{"claim": stmt_sub, "evidence": {"kind": "acceptance", "acceptance_id": acc_sub_id}}],
                    "unresolved": [{"description": "root still open"}],
                    "obstructions": []
                },
                "proportion": {"extension_reason": null}
            }),
            m_rev,
            "pa-fh-nockpt",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("foothold with missing checkpoint must fail")?;
        assert!(
            err.to_string().contains("native_attempt_witness_invalid"),
            "expected native_attempt_witness_invalid on missing checkpoint, got: {err}"
        );
        let m_store = ResearchStore::open(&m_ws, false)?;
        let _ = m_store.mutate_serialized("test.seed_fh_a", json!({}), "s-fh-a", |tx, _| {
            tx.put_record(
                "problem_attempt",
                "pa-fh-nockpt",
                json!({
                    "id": "pa-fh-nockpt",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                    "outcomes": {
                        "resolved": false,
                        "footholds": [{"claim": stmt_sub, "evidence": {"kind": "acceptance", "acceptance_id": acc_sub_id}}],
                        "unresolved": [{"description": "root still open"}],
                        "obstructions": []
                    }
                }),
            )?;
            Ok(json!({}))
        })?;
        let r_bad = assess_problem_post_readiness_in_verifier_dir(&m_ws, Some(&verifier_dir))?;
        assert!(
            has_obligation(&r_bad, "problem_attempt_current_binding_invalid"),
            "live readiness must refuse invalid non-root foothold checkpoint: {r_bad}"
        );
    }

    // Negative B: Drop native_acceptance_review for non-root foothold on an unresolved attempt!
    {
        let (_td_b, m_ws, m_dig, m_rev) =
            clone_problem_workspace_full_lineage(&ws, stmt_root, &good_summary, Some(&[]), None)?;
        let err = record_problem_attempt_in_verifier_dir(
            &m_ws,
            json!({
                "id": "pa-fh-nolink",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                "outcomes": {
                    "resolved": false,
                    "footholds": [{"claim": stmt_sub, "evidence": {"kind": "acceptance", "acceptance_id": acc_sub_id}}],
                    "unresolved": [{"description": "root still open"}],
                    "obstructions": []
                },
                "proportion": {"extension_reason": null}
            }),
            m_rev,
            "pa-fh-nolink",
            Some(&verifier_dir),
        )
        .err()
        .ok_or("unresolved foothold without review link must fail")?;
        assert!(
            err.to_string().contains("native_review_link_missing"),
            "expected native_review_link_missing, got: {err}"
        );
        let m_store = ResearchStore::open(&m_ws, false)?;
        let _ = m_store.mutate_serialized("test.seed_fh_b", json!({}), "s-fh-b", |tx, _| {
            tx.put_record(
                "problem_attempt",
                "pa-fh-nolink",
                json!({
                    "id": "pa-fh-nolink",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                    "outcomes": {
                        "resolved": false,
                        "footholds": [{"claim": stmt_sub, "evidence": {"kind": "acceptance", "acceptance_id": acc_sub_id}}],
                        "unresolved": [{"description": "root still open"}],
                        "obstructions": []
                    }
                }),
            )?;
            Ok(json!({}))
        })?;
        let r_bad = assess_problem_post_readiness_in_verifier_dir(&m_ws, Some(&verifier_dir))?;
        assert!(
            has_obligation(&r_bad, "problem_attempt_current_binding_invalid"),
            "live readiness must refuse unauthenticated unresolved foothold: {r_bad}"
        );
    }

    Ok(())
}

// =========================================================================
// 4 (P1-3): Genuine historical 0.95.0 closure freshly delivered by 0.95.1
//    `deliver-attempt` MUST succeed in both parent attempt recording AND
//    live readiness.
// =========================================================================
#[test]
fn round19_p1_3_genuine_v0950_golden_fresh_delivery_parent_and_readiness() -> TestResult {
    let fixture: Value = serde_json::from_str(GOLDEN_V0950_MATH_FIXTURE)?;
    let td = tempdir()?;
    let ws = td.path().join("ws-golden");
    let att_root = td.path().join("attack-golden");
    fs::create_dir_all(ws.join(".exactory"))?;
    fs::create_dir_all(att_root.join(".search"))?;
    let ws = fs::canonicalize(&ws)?;
    let att_root = fs::canonicalize(&att_root)?;

    let ws_str = ws.display().to_string();
    let att_str = att_root.display().to_string();

    let tree_json = serde_json::to_string_pretty(&fixture["tree_before_deliver"])?
        .replace("__WS_ROOT__", &ws_str)
        .replace("__ATTACK_ROOT__", &att_str);
    fs::write(att_root.join(".search/tree.json"), tree_json.as_bytes())?;
    let step1_dir = att_root.join("root-v1/deterministic/step-1");
    fs::create_dir_all(&step1_dir)?;
    fs::write(
        step1_dir.join("result.json"),
        fixture["step_evidence_result_json_raw"]
            .as_str()
            .ok_or("step result raw")?
            .as_bytes(),
    )?;
    fs::write(
        step1_dir.join("inspection.log"),
        fixture["step_evidence_log_utf8"]
            .as_str()
            .ok_or("step log")?
            .as_bytes(),
    )?;

    let store_json = serde_json::to_string_pretty(&fixture["problem_store_v2_before_deliver"])?
        .replace("__WS_ROOT__", &ws_str)
        .replace("__ATTACK_ROOT__", &att_str);
    fs::write(ws.join(".exactory/store-v2.json"), store_json.as_bytes())?;
    if let Some(cas_map) = fixture["problem_cas_artifacts"].as_object() {
        for (rel_path, content) in cas_map {
            let full = ws.join(rel_path);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)?;
            }
            let raw = content
                .as_str()
                .ok_or("cas str")?
                .replace("__WS_ROOT__", &ws_str)
                .replace("__ATTACK_ROOT__", &att_str);
            fs::write(&full, raw.as_bytes())?;
        }
    }

    let store = ResearchStore::open(&ws, false)?;
    let pre_snap = store.load_snapshot()?;
    let contract_assumps =
        fixture["tree_before_deliver"]["contract"]["original_claim"]["assumption_ids"].clone();
    if let Some(mut cur_stmt) = pre_snap.get_record("problem_statement", "stmt-1").cloned() {
        cur_stmt["assumption_ids"] = contract_assumps;
        let _ = store.mutate_serialized("test.align_stmt", json!({}), "align-stmt", |tx, _| {
            tx.put_record("problem_statement", "stmt-1", cur_stmt.clone())?;
            Ok(json!({}))
        })?;
    }

    let tree_rev = fixture["tree_before_deliver"]["events"]
        .as_array()
        .ok_or("events")?
        .len() as u64;
    let deliv = execute_search_command_in_verifier_dir(
        &att_root,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws_str}),
            workspace_root: Some(&ws),
            expected_revision: Some(tree_rev),
            request_id: Some("r19-fresh-deliver-golden"),
            is_check: false,
        },
        None,
    )?;
    let fresh_dig = deliv["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("fresh_dig")?
        .to_string();
    let post_snap = store.load_snapshot()?;
    let fresh_native = post_snap
        .get_record("native_attempt", &fresh_dig)
        .ok_or("fresh_native")?;
    assert_eq!(fresh_native["summary_policy_version"], json!(2));
    assert_eq!(
        fresh_native["state"]["witness_mode"],
        json!("historical_v1_closure")
    );
    assert_eq!(
        fresh_native["acceptances"][0]["acceptance_policy_version"],
        json!(1)
    );
    let acc_links = post_snap.list_kind("native_acceptance_review");
    assert_eq!(acc_links.len(), 1);
    let link_val = acc_links.values().next().ok_or("link")?;
    assert_eq!(link_val["review"]["strict_envelope"], json!(false));
    assert_eq!(link_val["review"]["acceptance_policy_version"], json!(1));

    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-golden-fresh",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": fresh_dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        post_snap.revision,
        "pa-golden-fresh",
    )?;
    let readiness = assess_problem_post_readiness(&ws)?;
    assert!(
        has_obligation(&readiness, "problem_attempt_resolved"),
        "freshly delivered genuine 0.95.0 golden closure must resolve in live readiness: {readiness}"
    );
    assert!(
        !has_obligation(&readiness, "problem_attempt_current_binding_invalid"),
        "freshly delivered genuine 0.95.0 golden closure must have clean binding: {readiness}"
    );
    Ok(())
}

// =========================================================================
// 5 (P1-4): Missing v2 binding `id` and mismatched recovery identities
//    MUST fail consistently across launch, preview reconciliation, mutating
//    reconciliation, and live readiness.
// =========================================================================
#[tokio::test]
async fn round19_p1_4_launch_preview_reconcile_readiness_identity_agreement() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-p14");
    let _ = init_study_workspace(&ws, "r19-p14", None)?;
    fs::create_dir_all(ws.join("experiment/code"))?;
    fs::write(
        ws.join("experiment/code/exp.py"),
        b"import json\nprint(json.dumps({'metric': 3.5}))\n",
    )?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "cyc")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_admission(
        &ws,
        json!({
            "id": "adm-1",
            "cycle_id": "cyc-1",
            "command": {"argv": ["python3", "code/exp.py"], "seed": 7}
        }),
        rev,
        "adm",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = bind_experiment_run_request(
        &ws,
        &RunBindingRequest {
            admission_id: "adm-1".into(),
            cycle_id: Some("cyc-1".into()),
            script: "code/exp.py".into(),
            interpreter: Some("python3".into()),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(7),
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "bind",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Case A: Remove `id` from v2 execution_binding (binding_digest stays intact because digest excludes `id`) ->
    // launch MUST refuse with `binding_admission_mismatch`!
    {
        let ws_launch = td.path().join("ws-launch-noid");
        let _ = init_study_workspace(&ws_launch, "r19-noid", None)?;
        fs::create_dir_all(ws_launch.join("experiment/code"))?;
        fs::write(
            ws_launch.join("experiment/code/exp.py"),
            b"import json\nprint(json.dumps({'metric': 3.5}))\n",
        )?;
        let src_snap = store.load_snapshot()?;
        let mut noid_bind = src_snap
            .get_record("execution_binding", "adm-1")
            .cloned()
            .ok_or("bind")?;
        noid_bind.as_object_mut().ok_or("obj")?.remove("id");
        let cyc_rec = src_snap
            .get_record("cycle", "cyc-1")
            .cloned()
            .ok_or("cyc")?;
        let adm_rec = src_snap
            .get_record("execution_admission", "adm-1")
            .cloned()
            .ok_or("adm")?;
        let l_store = ResearchStore::open(&ws_launch, false)?;
        let l_rev = l_store.mutate_serialized("test.seed_noid", json!({}), "s-noid", |tx, _| {
            tx.put_record("cycle", "cyc-1", cyc_rec.clone())?;
            tx.put_record("execution_admission", "adm-1", adm_rec.clone())?;
            tx.put_record("execution_binding", "adm-1", noid_bind.clone())?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("l_rev")?;

        let launch_err = run_admitted_experiment(
            &ws_launch,
            &RunExperimentOptions {
                script: "code/exp.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(7),
                admission_id: "adm-1".into(),
                expected_revision: Some(l_rev),
                request_id: "run-noid".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .err()
        .ok_or("launch with missing v2 binding id must fail")?;
        assert!(
            launch_err
                .to_string()
                .contains("binding_admission_mismatch"),
            "expected binding_admission_mismatch on launch, got: {launch_err}"
        );
    }

    // Run genuine experiment in `ws` to get authentic terminal_sealed evidence, then verify
    // preview_reconcile_experiment_run, reconcile_experiment_run, AND live assessment readiness
    // agree on missing binding.id, mismatched prelaunch.cycle_id, and mismatched admission.cycle_id!
    let _ = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            script: "code/exp.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(7),
            admission_id: "adm-1".into(),
            expected_revision: Some(rev),
            request_id: "run-ok".into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    let done_snap = store.load_snapshot()?;
    let src_cyc = done_snap
        .get_record("cycle", "cyc-1")
        .cloned()
        .ok_or("cyc")?;
    let src_adm = done_snap
        .get_record("execution_admission", "adm-1")
        .cloned()
        .ok_or("adm")?;
    let src_bind = done_snap
        .get_record("execution_binding", "adm-1")
        .cloned()
        .ok_or("bind")?;
    let src_pre = done_snap
        .get_record("execution_prelaunch", "adm-1")
        .cloned()
        .ok_or("pre")?;
    let src_obs = done_snap
        .get_record("execution_observation", "adm-1")
        .cloned()
        .ok_or("obs")?;
    let exec_id = src_pre["execution_id"]
        .as_str()
        .ok_or("exec_id")?
        .to_string();
    let src_exec = done_snap
        .get_record("execution", &exec_id)
        .cloned()
        .ok_or("exec")?;
    let gate_ok = evaluate_research_gate(&ws, "verification")?;
    assert_eq!(
        gate_ok["ready"],
        json!(true),
        "unmodified baseline verification gate must pass: {gate_ok}"
    );
    let run_id = src_pre["run_id"].as_str().ok_or("run_id")?.to_string();
    let src_run_dir = ws.join("research/runs").join(&run_id);
    let src_cas = ws.join("research/sources/objects");

    for (case_name, expected_err, mutate_pair) in [
        (
            "missing_binding_id",
            "binding_admission_mismatch",
            Box::new(|bind: &mut Value, _adm: &mut Value, _pre: &mut Value| {
                if let Some(obj) = bind.as_object_mut() {
                    obj.remove("id");
                }
            }) as Box<dyn Fn(&mut Value, &mut Value, &mut Value)>,
        ),
        (
            "mismatched_prelaunch_cycle",
            "prelaunch_cycle_mismatch",
            Box::new(|_bind: &mut Value, _adm: &mut Value, pre: &mut Value| {
                pre["cycle_id"] = json!("cyc-other");
            }),
        ),
        (
            "mismatched_admission_cycle",
            "admission_cycle_mismatch",
            Box::new(|_bind: &mut Value, adm: &mut Value, _pre: &mut Value| {
                adm["cycle_id"] = json!("cyc-other");
            }),
        ),
    ] {
        let r_ws = td.path().join(format!("ws-rec-{case_name}"));
        let _ = init_study_workspace(&r_ws, "r19-rec", None)?;
        let dst_cas = r_ws.join("research/sources/objects");
        fs::create_dir_all(&dst_cas)?;
        for entry in fs::read_dir(&src_cas)? {
            let entry = entry?;
            if entry.path().is_file() {
                fs::copy(entry.path(), dst_cas.join(entry.file_name()))?;
            }
        }
        let dst_run = r_ws.join("research/runs").join(&run_id);
        fs::create_dir_all(dst_run.join("work"))?;
        for fname in [
            "config.json",
            "stdout",
            "stderr",
            "spawn.json",
            "terminal.json",
        ] {
            if src_run_dir.join(fname).is_file() {
                fs::copy(src_run_dir.join(fname), dst_run.join(fname))?;
            }
        }
        let mut b = src_bind.clone();
        let mut a = src_adm.clone();
        let mut p = src_pre.clone();
        p["status"] = json!("terminal_sealed");
        p.as_object_mut().ok_or("obj")?.remove("execution_id");
        mutate_pair(&mut b, &mut a, &mut p);

        let r_store = ResearchStore::open(&r_ws, false)?;
        let r_rev = r_store.mutate_serialized("test.seed_rec", json!({}), "s-rec", |tx, _| {
            tx.put_record("cycle", "cyc-1", src_cyc.clone())?;
            tx.put_record("execution_binding", "adm-1", b.clone())?;
            tx.put_record("execution_admission", "adm-1", a.clone())?;
            tx.put_record("execution_prelaunch", "adm-1", p.clone())?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("r_rev")?;

        let prev_err = preview_reconcile_experiment_run(
            &r_ws,
            json!({"admission_id": "adm-1"}),
            r_rev,
            "__check-r19",
        )
        .err()
        .ok_or_else(|| format!("{case_name}: preview reconcile MUST fail"))?;
        assert!(
            prev_err.to_string().contains(expected_err),
            "{case_name}: preview expected '{expected_err}', got: {prev_err}"
        );
        let rec_err = reconcile_experiment_run(
            &r_ws,
            json!({"admission_id": "adm-1", "reason": "test"}),
            r_rev,
            "rec-r19",
        )
        .err()
        .ok_or_else(|| format!("{case_name}: mutating reconcile MUST fail"))?;
        assert!(
            rec_err.to_string().contains(expected_err),
            "{case_name}: reconcile expected '{expected_err}', got: {rec_err}"
        );

        // Also seed the published execution + observation + completed prelaunch and verify live verification gate rejects!
        let mut p_done = src_pre.clone();
        mutate_pair(&mut b.clone(), &mut a.clone(), &mut p_done);
        let _ = r_store.mutate_serialized("test.seed_exec", json!({}), "s-exec", |tx, _| {
            tx.put_record("execution_prelaunch", "adm-1", p_done.clone())?;
            tx.put_record("execution_observation", "adm-1", src_obs.clone())?;
            tx.put_record("execution", &exec_id, src_exec.clone())?;
            Ok(json!({}))
        })?;
        let gate_bad = evaluate_research_gate(&r_ws, "verification")?;
        assert_eq!(
            gate_bad["ready"],
            json!(false),
            "{case_name}: live verification gate must refuse corrupted managed execution identity: {gate_bad}"
        );
    }

    Ok(())
}

// =========================================================================
// 6 (P1-5): Matching altered prospective requirement lists on BOTH prelaunch
//    and execution with unchanged plan digest (and cycle fallback variant)
//    MUST fail validation credit, while authentic validation succeeds.
// =========================================================================
#[tokio::test]
async fn round19_p1_5_altered_prospective_requirement_lists_refused_for_plan_and_cycle()
-> TestResult {
    for use_plan in [true, false] {
        let label = if use_plan {
            "plan_sourced"
        } else {
            "cycle_fallback"
        };
        let td = tempdir()?;
        let ws = td.path().join(format!("ws-p15-{label}"));
        let _ = init_study_workspace(&ws, "r19-p15", None)?;
        fs::create_dir_all(ws.join("experiment/code"))?;
        fs::write(
            ws.join("experiment/code/exp.py"),
            b"import json, pathlib\npathlib.Path('meas.json').write_text('{\"ok\":true}\\n')\npathlib.Path('val.json').write_text('{\"ok\":true}\\n')\nprint(json.dumps({'metric': 1.25}))\n",
        )?;
        let store = ResearchStore::open(&ws, false)?;
        let mut rev = store.load_snapshot()?.revision;
        let reqs = json!([
            {"id": "req-meas", "kind": "measurement", "description": "Measurement only"},
            {"id": "req-val", "kind": "validation", "description": "True validation check"}
        ]);
        let cyc_payload = if use_plan {
            json!({"id": "cyc-1", "hypothesis": "H"})
        } else {
            json!({"id": "cyc-1", "hypothesis": "H", "requirements": reqs})
        };
        rev = record_cycle(&ws, cyc_payload, rev, "cyc")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        if use_plan {
            rev = record_cycle_plan(
                &ws,
                json!({
                    "id": "plan-1",
                    "cycle_id": "cyc-1",
                    "admissions": ["adm-1"],
                    "requirements": reqs
                }),
                rev,
                "plan",
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }
        let mut adm_payload = json!({
            "id": "adm-1",
            "cycle_id": "cyc-1",
            "command": {"argv": ["python3", "code/exp.py"], "seed": 5}
        });
        if use_plan {
            adm_payload["plan_id"] = json!("plan-1");
        }
        rev = record_execution_admission(&ws, adm_payload, rev, "adm")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = bind_experiment_run_request(
            &ws,
            &RunBindingRequest {
                admission_id: "adm-1".into(),
                cycle_id: Some("cyc-1".into()),
                script: "code/exp.py".into(),
                interpreter: Some("python3".into()),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(5),
                inputs: vec![],
                declared_outputs: None,
                outputs: Some(vec![
                    RunOutputEntry::Spec(DeclaredOutputSpec {
                        id: Some("out-meas".into()),
                        requirement_id: Some("req-meas".into()),
                        path: "meas.json".into(),
                        media_type: Some("application/json".into()),
                        optional: false,
                    }),
                    RunOutputEntry::Spec(DeclaredOutputSpec {
                        id: Some("out-val".into()),
                        requirement_id: Some("req-val".into()),
                        path: "val.json".into(),
                        media_type: Some("application/json".into()),
                        optional: false,
                    }),
                ]),
                metric_output: None,
                args: None,
                usage_unit: None,
            },
            rev,
            "bind",
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        let _ = run_admitted_experiment(
            &ws,
            &RunExperimentOptions {
                script: "code/exp.py".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(5),
                admission_id: "adm-1".into(),
                expected_revision: Some(rev),
                request_id: "run-1".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await?;
        let snap_after = store.load_snapshot()?;
        let pre = snap_after
            .get_record("execution_prelaunch", "adm-1")
            .cloned()
            .ok_or("pre")?;
        let exec_id = pre["execution_id"].as_str().ok_or("exec_id")?.to_string();
        let exec_rec = snap_after
            .get_record("execution", &exec_id)
            .cloned()
            .ok_or("exec")?;

        // Positive control: genuine validation output `req-val` satisfies assessment!
        let _pos_rev = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-pos",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_id.clone()],
                "validity_checks": [{
                    "name": "vc-1",
                    "passed": true,
                    "execution_id": exec_id.clone(),
                    "output_id": "out-val",
                    "requirement_id": "req-val"
                }]
            }),
            snap_after.revision,
            "assess-pos",
        )?["revision"]
            .as_u64()
            .ok_or("pos_rev")?;

        // Tamper BOTH execution_prelaunch AND execution prospective requirement lists identically
        // to reclassify `req-meas` as validation while keeping cycle_plan + plan_digest (or cycle) unchanged!
        let mut tampered_pre = pre.clone();
        tampered_pre["prospective_validation_requirement_ids"] = json!(["req-meas", "req-val"]);
        tampered_pre["prospective_non_validation_requirement_ids"] = json!([]);
        let mut tampered_exec = exec_rec.clone();
        tampered_exec["prospective_validation_requirement_ids"] = json!(["req-meas", "req-val"]);
        tampered_exec["prospective_non_validation_requirement_ids"] = json!([]);

        let t_rev = store.mutate_serialized("test.tamper_prosp", json!({}), "tp", |tx, _| {
            tx.put_record("execution_prelaunch", "adm-1", tampered_pre.clone())?;
            tx.put_record("execution", &exec_id, tampered_exec.clone())?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("t_rev")?;

        let err_reclass = record_cycle_assessment(
            &ws,
            json!({
                "id": "assess-tampered",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_id.clone()],
                "validity_checks": [{
                    "name": "vc-tampered",
                    "passed": true,
                    "execution_id": exec_id,
                    "output_id": "out-meas",
                    "requirement_id": "req-meas"
                }]
            }),
            t_rev,
            "assess-tampered",
        )
        .err()
        .ok_or_else(|| format!("{label}: altered prospective requirement lists must be refused"))?;
        assert!(
            err_reclass.to_string().contains("validity_evidence")
                || err_reclass.to_string().contains("requirement_id")
                || err_reclass.to_string().contains("prospective"),
            "{label}: expected validation credit refusal, got: {err_reclass}"
        );
    }
    Ok(())
}

// =========================================================================
// 7 (P1-7): Deep 1,500-node dependency chain completes iteratively without
//    stack overflow, AND aggregate solver work-budget exhaustion returns a
//    deterministic resource-limit error.
// =========================================================================
#[test]
fn round19_p1_7_deep_dependency_chain_no_stack_overflow_and_budget_exhaustion() -> TestResult {
    // Part A: 1,500-deep linear explicit dependency chain -> iterative traversal succeeds with zero stack overflow!
    let depth = 1_500usize;
    let mut obs = Vec::with_capacity(depth);
    let mut cks = Vec::with_capacity(depth);
    let mut accs = Vec::with_capacity(depth);
    let mut witness_ids = Vec::with_capacity(depth);
    for i in 1..=depth {
        let oid = format!("obligation-{i:06}");
        let cid = format!("checkpoint-{i:06}");
        let aid = format!("acceptance-{i:06}");
        let cl = json!({
            "statement": format!("Deep lemma L_{i} holds."),
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": format!("deep_{i}")}
        });
        let cl_id = compute_claim_identity(&cl)?;
        let deps = if i < depth {
            vec![format!("acceptance-{:06}", i + 1)]
        } else {
            Vec::new()
        };
        let cand = json!({
            "outcome": "proof",
            "claim_identity": cl_id,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let cdig = compute_canonical_digest(&cand)?;
        let ck_sha = compute_canonical_digest(&json!({"id": cid, "cdig": cdig}))?;
        obs.push(json!({"id": oid, "status": "accepted", "proof_policy": "reviewed", "claim": cl}));
        cks.push(json!({
            "id": cid,
            "obligation_id": oid,
            "kind": "proof",
            "claim": cl,
            "claim_identity": cl_id,
            "checkpoint_sha256": ck_sha,
            "result_candidate": cand,
            "result_candidate_digest": cdig
        }));
        accs.push(json!({
            "id": aid,
            "obligation_id": oid,
            "checkpoint_id": cid,
            "status": "accepted",
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "witness_eligible": true,
            "dependency_ids": deps,
            "claim": cl,
            "claim_identity": cl_id,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cdig
        }));
        witness_ids.push(aid);
    }
    let deep_native = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "objective_id": "objective-000001",
        "attack_root": "/tmp/r19-deep",
        "contract": build_contract("deep", "Deep lemma L_1 holds.", "reviewed"),
        "state": {
            "proof_status": "proved",
            "execution_status": "resolved",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": true,
            "root_resolution_outcome": "proof",
            "root_witness_kind": "direct_proof",
            "root_witness_acceptance_ids": witness_ids,
            "root_witness_route_ids": []
        },
        "obligations": obs,
        "routes": [],
        "checkpoints": cks,
        "acceptances": accs
    });
    assert!(
        is_native_attempt_resolved(&deep_native),
        "1,500-node deep dependency chain must resolve cleanly via iterative traversal"
    );
    assert!(
        is_native_acceptance_eligible_for_credit(&deep_native, &deep_native["acceptances"][0]),
        "root of 1,500-node deep chain must be credit-eligible"
    );

    // Part B: Aggregate budget exhaustion across WFS counterexample fixpoint evaluations ->
    // deterministic `native_attempt_witness_resource_limit` failure (tested via record_problem_attempt).
    let n_ce = 400usize;
    let mut b_obs = Vec::with_capacity(n_ce);
    let mut b_cks = Vec::with_capacity(n_ce * 2);
    let mut b_accs = Vec::with_capacity(n_ce * 2);
    let stmt_b1 = "For every positive integer n >= 1, aggregate budget verification claim B_1(n) holds uniformly.";
    for i in 1..=n_ce {
        let oid = format!("obligation-{i:06}");
        let st_text = if i == 1 {
            stmt_b1.to_string()
        } else {
            format!(
                "For every positive integer n >= 1, aggregate budget verification claim B_{i}(n) holds uniformly."
            )
        };
        let cl = json!({
            "statement": st_text,
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": format!("bgt_{i}")}
        });
        let cl_id = compute_claim_identity(&cl)?;
        b_obs.push(json!({"id": oid, "status": "open", "proof_policy": "reviewed", "claim": cl}));

        let pf_deps = if i < n_ce {
            vec![format!("acc-pf-{:06}", i + 1)]
        } else {
            Vec::new()
        };
        let pf_cand = json!({
            "outcome": "proof",
            "claim_identity": cl_id,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": pf_deps
        });
        let pf_cdig = compute_canonical_digest(&pf_cand)?;
        let pf_ck_id = format!("ck-pf-{i:06}");
        let pf_ck_sha = compute_canonical_digest(&json!({"id": pf_ck_id, "cdig": pf_cdig}))?;
        b_cks.push(json!({
            "id": pf_ck_id,
            "obligation_id": oid,
            "kind": "proof",
            "claim": cl,
            "claim_identity": cl_id,
            "checkpoint_sha256": pf_ck_sha,
            "result_candidate": pf_cand,
            "result_candidate_digest": pf_cdig
        }));
        b_accs.push(json!({
            "id": format!("acc-pf-{i:06}"),
            "obligation_id": oid,
            "checkpoint_id": pf_ck_id,
            "status": "accepted",
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "witness_eligible": true,
            "dependency_ids": pf_deps,
            "claim": cl,
            "claim_identity": cl_id,
            "checkpoint_sha256": pf_ck_sha,
            "result_candidate_digest": pf_cdig
        }));

        let ce_deps = if i < n_ce {
            vec![format!("acc-pf-{:06}", i + 1)]
        } else {
            Vec::new()
        };
        let ce_cand = json!({
            "outcome": "counterexample",
            "claim_identity": cl_id,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": ce_deps
        });
        let ce_cdig = compute_canonical_digest(&ce_cand)?;
        let ce_ck_id = format!("ck-ce-{i:06}");
        let ce_ck_sha = compute_canonical_digest(&json!({"id": ce_ck_id, "cdig": ce_cdig}))?;
        b_cks.push(json!({
            "id": ce_ck_id,
            "obligation_id": oid,
            "kind": "proof",
            "claim": cl,
            "claim_identity": cl_id,
            "checkpoint_sha256": ce_ck_sha,
            "result_candidate": ce_cand,
            "result_candidate_digest": ce_cdig
        }));
        b_accs.push(json!({
            "id": format!("acc-ce-{i:06}"),
            "obligation_id": oid,
            "checkpoint_id": ce_ck_id,
            "status": "accepted",
            "outcome": "counterexample",
            "classification": "analytical",
            "standard": "reviewed",
            "witness_eligible": true,
            "dependency_ids": ce_deps,
            "claim": cl,
            "claim_identity": cl_id,
            "checkpoint_sha256": ce_ck_sha,
            "result_candidate_digest": ce_cdig
        }));
    }
    let heavy_native = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "objective_id": "objective-000001",
        "attack_root": "/tmp/r19-heavy",
        "contract": build_contract("heavy", stmt_b1, "reviewed"),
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
        "obligations": b_obs,
        "routes": [],
        "checkpoints": b_cks,
        "acceptances": b_accs
    });
    let td_b = tempdir()?;
    let ws_b = td_b.path().join("ws-bgt");
    let _ = init_problem_with_openai_route(&ws_b, stmt_b1)?;
    let store_b = ResearchStore::open(&ws_b, false)?;
    let heavy_dig = compute_canonical_digest(&heavy_native)?;
    let ptr_b = compute_canonical_digest(&json!({
        "attack_root": "/tmp/r19-heavy",
        "objective_id": "objective-000001"
    }))?;
    let rev_b = store_b.mutate_serialized("test.seed_heavy", json!({}), "sh", |tx, _| {
        tx.put_record("native_attempt", &heavy_dig, heavy_native.clone())?;
        tx.put_record(
            "native_attempt_current",
            &ptr_b,
            json!({
                "attack_root": "/tmp/r19-heavy",
                "objective_id": "objective-000001",
                "native_attempt_digest": heavy_dig,
                "summary_policy_version": 2,
                "recorded_revision": 1
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev_b")?;
    let err_bgt = record_problem_attempt(
        &ws_b,
        json!({
            "id": "pa-heavy",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": heavy_dig, "applicability": "direct"},
            "outcomes": {"resolved": false, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        rev_b,
        "pa-heavy",
    )
    .err()
    .ok_or("aggregate work-budget exhaustion must fail deterministically")?;
    assert!(
        err_bgt
            .to_string()
            .contains("native_attempt_witness_resource_limit"),
        "expected native_attempt_witness_resource_limit, got: {err_bgt}"
    );
    Ok(())
}

// =========================================================================
// 8 (P1-8): Real multi-package Lean 4.37.0 project with a dependency under
//    `.lake/packages/SharedPkg/SharedPkg.lean`: initial verification passes
//    (capturing dependency source + transitive sysroot digest), and mutating
//    ONLY the dependency `.lean` file after verification immediately triggers
//    `evidence_lean_source_drift`!
// =========================================================================
#[tokio::test]
async fn round19_p1_8_lean_dependency_only_source_mutation_triggers_live_drift() -> TestResult {
    let td = tempdir()?;
    let verifier_dir = td.path().join("verifier");
    let ws = td.path().join("ws");
    let att_root = td.path().join("attack");
    seed_study_blobs(&att_root)?;
    let prop = "∀ n : Nat, n ≥ 1 → (n + 0 = n ∧ 0 + n = n ∧ n + 0 + 0 = n)";
    let mut ws_rev = init_problem_with_openai_route(&ws, prop)?;

    let run = |cmd: &'static str, target: Option<&str>, spec: Value, r: Option<u64>, req: &str| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: r,
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let init_r = run(
        "init",
        None,
        build_contract("r19-lean-dep", prop, "lean-kernel"),
        None,
        "init",
    )?;
    let mut tree_rev = init_r["revision"].as_u64().ok_or("rev")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    let claim_root = build_claim(prop, "round19_regression", "lean-kernel");
    let pr_root = run(
        "propose",
        None,
        build_proposal("direct", "r19-lean-dep", claim_root.clone(), None, None),
        Some(tree_rev),
        "p-root",
    )?;
    tree_rev = pr_root["revision"].as_u64().ok_or("rev")?;
    let pid_root = pr_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "proposal",
            target_id: &pid_root,
            contract_digest: &cdig,
            tag: "rp-lean",
        },
    )?;
    let adm_root = run(
        "admit",
        Some(&pid_root),
        json!({}),
        Some(tree_rev),
        "adm-lean",
    )?;
    tree_rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let root_node = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("root_node")?
        .to_string();
    tree_rev = run(
        "begin",
        Some(&root_node),
        json!({"move": 1, "author_id": "author-1"}),
        Some(tree_rev),
        "beg-lean",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let step_dir = att_root.join("r19-lean-dep/deterministic/step-dep-drift");
    let pkg_dir = step_dir.join(".lake/packages/SharedPkg");
    fs::create_dir_all(&pkg_dir)?;
    fs::write(
        pkg_dir.join("lakefile.toml"),
        "name = \"SharedPkg\"\ndefaultTargets = [\"SharedPkg\"]\n\n[[lean_lib]]\nname = \"SharedPkg\"\n",
    )?;
    let dep_src_path = pkg_dir.join("SharedPkg.lean");
    fs::write(
        &dep_src_path,
        "theorem shared_add_zero (n : Nat) : n + 0 = n := Nat.add_zero n\n",
    )?;
    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"r19_dep_drift\"\ndefaultTargets = [\"Main\"]\n\n[[require]]\nname = \"SharedPkg\"\npath = \".lake/packages/SharedPkg\"\n\n[[lean_lib]]\nname = \"Main\"\n",
    )?;
    fs::write(
        step_dir.join("Main.lean"),
        format!(
            "import SharedPkg\ntheorem main_thm : {prop} := by\n  intro n _\n  exact ⟨shared_add_zero n, Nat.zero_add n, by simpa [shared_add_zero]⟩\n"
        ),
    )?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main\n#print axioms main_thm\n",
    )?;
    let ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "main_thm",
        "proposition": prop,
        "claim_statement": prop,
        "assumption_ids": []
    });
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&ft)?,
    )?;

    let lake_ver = Command::new("lake").arg("--version").output()?;
    assert!(lake_ver.status.success(), "lake must be installed in PATH");

    let vres = verify_attack_step_in_verifier_dir(
        &att_root,
        "r19-lean-dep",
        "step-dep-drift",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(
        vres["status"],
        json!("pass"),
        "initial multi-package Lean verify must pass: {vres}"
    );
    assert_eq!(vres["axiom_check_status"], json!("passed_standard"));
    let result_json: Value = serde_json::from_slice(&fs::read(step_dir.join("result.json"))?)?;
    assert!(
        result_json["lean_source_digests"]
            .get(".lake/packages/SharedPkg/SharedPkg.lean")
            .and_then(Value::as_str)
            .is_some(),
        "lean_source_digests must include dependency source .lake/packages/SharedPkg/SharedPkg.lean: {result_json}"
    );
    let sysroot_dig = result_json["formal_semantics"]["sysroot_environment_digest"]
        .as_str()
        .ok_or("sysroot_environment_digest")?;
    assert_eq!(sysroot_dig.len(), 64);

    let res_sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);
    let ck = run(
        "checkpoint",
        Some(&root_node),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": ft,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [res_sha],
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        Some(tree_rev),
        "ck-lean",
    )?;
    tree_rev = ck["revision"].as_u64().ok_or("rev")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_id")?
        .to_string();
    ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
    let _ = record_attested_review_in_verifier(
        &att_root,
        &ws,
        &verifier_dir,
        &mut ws_rev,
        &mut tree_rev,
        &AttestReviewArgs {
            review_role: "result",
            target_id: &ck_id,
            contract_digest: &cdig,
            tag: "rc-lean",
        },
    )?;

    // Mutate ONLY the dependency `.lean` file inside `.lake/packages/SharedPkg/SharedPkg.lean`
    // while leaving `Main.lean` and `lakefile.toml` completely untouched!
    fs::write(
        &dep_src_path,
        "-- post-verification dependency mutation\ntheorem shared_add_zero (n : Nat) : n + 0 = n := Nat.add_zero n\n",
    )?;
    let drift_err = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        Some(tree_rev),
        "acc-lean-drift",
    )
    .err()
    .ok_or("dependency-only Lean source mutation must trigger evidence_lean_source_drift")?;
    assert!(
        drift_err.to_string().contains("evidence_lean_source_drift"),
        "expected evidence_lean_source_drift, got: {drift_err}"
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
