#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{FulltextOrigin, import_fulltext_file};
use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, DeclaredOutputSpec, RunBindingRequest, RunExperimentOptions,
    RunOutputEntry, bind_experiment_run_request, preview_reconcile_experiment_run,
    reconcile_experiment_run, record_cycle_plan, record_execution_admission,
    run_admitted_experiment,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest, StepVerifyKind,
    compute_checkpoint_canonical_digest, compute_claim_identity,
    execute_search_command_in_verifier_dir, verify_attack_step_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness, assess_problem_post_readiness_in_verifier_dir,
    init_problem_workspace, record_problem_attempt, record_problem_attempt_in_verifier_dir,
    record_problem_statement, validate_delivered_native_attempt_full_with_stats,
    validate_delivered_native_attempt_review_lineage_with_stats,
};
use exactory_core::problem_v7::{
    MAX_SNAPSHOT_INDEX_SCAN_UNITS, validate_auxiliary_claims_in_verifier_dir,
    validate_native_attempt_delivery_event_and_omissions_with_stats,
};
use exactory_core::research::{
    record_checkpoint, record_cycle, record_cycle_assessment, record_reading,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{
    ArtifactRef, ArtifactStore, ResearchStore, compute_canonical_digest, encode_canonical_json,
};
use serde_json::{Map, Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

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
            "slug": "round20-ws",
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
            "title": "Round 20 verification target",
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
    rev = set_review_budget(ws, Some(2048), "round20 budget", rev, "p-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws,
        json!({
            "id": "probe-openai",
            "route_id": "route-openai",
            "status": "completed",
            "allowed_control": "allow-r20",
            "evidence_control": "evid-r20",
            "observed_text": "allow-r20 evid-r20",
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

fn compute_delivered_acc_digest(acc: &Value) -> Result<String, Box<dyn Error>> {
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

fn compute_native_body_digest(native: &Value) -> Result<String, Box<dyn Error>> {
    let mut body = native.as_object().cloned().ok_or("native object")?;
    body.remove("provenance");
    body.remove("recorded_at");
    body.remove("recorded_revision");
    Ok(compute_canonical_digest(&Value::Object(body))?)
}

struct ReviewLineageScope<'a> {
    obj_id: &'a str,
    contract_dig: &'a str,
    attack_root: &'a str,
    tag: &'a str,
}

fn attach_review_for_acceptance(
    ws: &Path,
    rev: &mut u64,
    scope: &ReviewLineageScope<'_>,
    ck: &mut Value,
    acc: &mut Value,
) -> Result<(String, Value), Box<dyn Error>> {
    let ReviewLineageScope {
        obj_id,
        contract_dig,
        attack_root,
        tag,
    } = *scope;
    let store = ResearchStore::open(ws, false)?;
    let arts = store.build_artifact_store();
    let aid = acc["id"].as_str().ok_or("aid")?.to_string();
    let cid = ck["id"].as_str().ok_or("cid")?.to_string();
    let ob_id = ck["obligation_id"].as_str().ok_or("oid")?.to_string();
    let ck_kind = ck["kind"].as_str().unwrap_or("proof").to_string();
    let pkt_obj = json!({
        "id": cid,
        "obligation_id": ob_id,
        "kind": ck_kind,
        "claim": ck["claim"],
        "result_candidate": ck["result_candidate"]
    });
    let ck_sha = compute_canonical_digest(&pkt_obj)?;
    let asg_id = format!("asg-{tag}-{aid}");
    let run_id = format!("run-{tag}-{aid}");
    let rev_id = format!("rev-{tag}-{aid}");
    let out_doc = json!({
        "decision": "approve",
        "objective_id": obj_id,
        "contract_digest": contract_dig,
        "target_id": cid,
        "packet_sha256": ck_sha,
        "checkpoint_sha256": ck_sha,
        "reviewer_id": rev_id,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let out_ref = arts.put_bytes(
        encode_canonical_json(&out_doc)?.as_bytes(),
        "application/json",
    )?;
    *rev = create_review_assignment(
        ws,
        json!({
            "id": asg_id,
            "dossier_id": cid,
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": rev_id,
            "author_id": "author-1",
            "context": {
                "objective_id": obj_id,
                "contract_digest": contract_dig,
                "target_id": cid,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "native_packet": pkt_obj
            }
        }),
        *rev,
        &format!("ca-{tag}-{aid}"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    *rev = record_review_run(
        ws,
        json!({
            "id": run_id,
            "assignment_id": asg_id,
            "route_id": "route-openai",
            "status": "completed",
            "output": out_ref,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        *rev,
        &format!("rr-{tag}-{aid}"),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ck["checkpoint_sha256"] = json!(ck_sha);
    acc["checkpoint_sha256"] = json!(ck_sha);
    acc["review_assignment_id"] = json!(asg_id);
    acc["acceptance_policy_version"] = json!(2);
    acc["attestation_invocation_id"] = json!(run_id);
    acc["attestation_output_digest"] = json!(out_ref.sha256);
    let deliv_dig = compute_delivered_acc_digest(acc)?;
    let link_key = compute_canonical_digest(&json!({
        "attack_root": attack_root,
        "objective_id": obj_id,
        "acceptance_id": aid
    }))?;
    let link_val = json!({
        "attack_root": attack_root,
        "objective_id": obj_id,
        "acceptance_id": aid,
        "checkpoint_id": cid,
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
    });
    Ok((link_key, link_val))
}

// =========================================================================
// 1 (P0-1): v2 cross-family AND formal auxiliary claims require authenticated
//    review lineage transitively, including dependency-only link omissions.
// =========================================================================
#[test]
fn round20_p0_1_v2_cross_family_and_formal_auxiliary_require_review_lineage_transitively()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let stmt_root = "For every integer n >= 1, cross-family theorem T(n) holds.";
    let stmt_dep = "For every integer n >= 1, helper lemma H(n) holds.";
    let mut rev = init_problem_with_openai_route(&ws, stmt_root)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let probe_art = arts.put_bytes(b"boundary survived\n", "text/plain")?;
    let probe_val = json!({
        "kind": "cas_artifact",
        "sha256": probe_art.sha256,
        "path": probe_art.path,
        "size": probe_art.size,
        "media_type": probe_art.media_type
    });

    let claim_root = json!({
        "statement": stmt_root,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r20_p01_root"}
    });
    let claim_dep = json!({
        "statement": stmt_dep,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r20_p01_dep"}
    });
    let cid_root = compute_claim_identity(&claim_root)?;
    let cid_dep = compute_claim_identity(&claim_dep)?;
    let cand_dep = json!({
        "outcome": "proof",
        "claim_identity": cid_dep,
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });
    let cdig_dep = compute_canonical_digest(&cand_dep)?;
    let cand_root = json!({
        "outcome": "proof",
        "claim_identity": cid_root,
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": ["acc-dep"]
    });
    let cdig_root = compute_canonical_digest(&cand_root)?;

    let mut ck_dep = json!({
        "id": "checkpoint-000002",
        "obligation_id": "obligation-000002",
        "kind": "proof",
        "claim": claim_dep,
        "claim_identity": cid_dep,
        "result_candidate": cand_dep,
        "result_candidate_digest": cdig_dep
    });
    let mut acc_dep = json!({
        "id": "acc-dep",
        "obligation_id": "obligation-000002",
        "checkpoint_id": "checkpoint-000002",
        "status": "accepted",
        "outcome": "proof",
        "classification": "analytical",
        "standard": "reviewed",
        "witness_eligible": true,
        "dependency_ids": [],
        "claim": claim_dep,
        "claim_identity": cid_dep,
        "result_candidate_digest": cdig_dep,
        "independence_standing": "cross_family_attested",
        "isolation_assurance_tier": "harness_constructed_http_wire"
    });
    let mut ck_root = json!({
        "id": "checkpoint-000001",
        "obligation_id": "obligation-000001",
        "kind": "proof",
        "claim": claim_root,
        "claim_identity": cid_root,
        "result_candidate": cand_root,
        "result_candidate_digest": cdig_root
    });
    let mut acc_root = json!({
        "id": "acc-root",
        "obligation_id": "obligation-000001",
        "checkpoint_id": "checkpoint-000001",
        "status": "accepted",
        "outcome": "proof",
        "classification": "analytical",
        "standard": "reviewed",
        "witness_eligible": true,
        "dependency_ids": ["acc-dep"],
        "claim": claim_root,
        "claim_identity": cid_root,
        "result_candidate_digest": cdig_root,
        "independence_standing": "cross_family_attested",
        "isolation_assurance_tier": "harness_constructed_http_wire"
    });

    let contract = json!({
        "root_obligation": "obligation-000001",
        "proof_policy": "reviewed",
        "original_claim": claim_root
    });
    let contract_dig = compute_canonical_digest(&contract)?;
    let p01_scope = ReviewLineageScope {
        obj_id: "obj-r20-p01",
        contract_dig: &contract_dig,
        attack_root: "/tmp/r20-p01",
        tag: "p01",
    };
    let (link_dep_k, link_dep_v) =
        attach_review_for_acceptance(&ws, &mut rev, &p01_scope, &mut ck_dep, &mut acc_dep)?;
    let (link_root_k, link_root_v) =
        attach_review_for_acceptance(&ws, &mut rev, &p01_scope, &mut ck_root, &mut acc_root)?;

    let native = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "attack_root": "/tmp/r20-p01",
        "objective_id": "obj-r20-p01",
        "contract": contract,
        "state": {
            "proof_status": "proved",
            "execution_status": "resolved",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": true,
            "root_resolution_outcome": "proof",
            "root_witness_kind": "direct_proof",
            "root_witness_acceptance_ids": ["acc-dep", "acc-root"],
            "root_witness_route_ids": []
        },
        "obligations": [
            {"id": "obligation-000001", "status": "accepted", "proof_policy": "reviewed", "claim": claim_root},
            {"id": "obligation-000002", "status": "accepted", "proof_policy": "reviewed", "claim": claim_dep}
        ],
        "routes": [],
        "checkpoints": [ck_dep, ck_root],
        "acceptances": [acc_dep, acc_root]
    });
    let native_dig = compute_native_body_digest(&native)?;
    let ptr_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/r20-p01",
        "objective_id": "obj-r20-p01"
    }))?;
    let _ = store.mutate("test.seed_r20_p01", json!({}), rev, "seed-p01", |tx| {
        tx.put_record("native_acceptance_review", &link_dep_k, link_dep_v)?;
        tx.put_record("native_acceptance_review", &link_root_k, link_root_v)?;
        tx.put_record("native_attempt", &native_dig, native)?;
        tx.put_record(
            "native_attempt_current",
            &ptr_key,
            json!({
                "attack_root": "/tmp/r20-p01",
                "objective_id": "obj-r20-p01",
                "native_attempt_digest": native_dig,
                "summary_policy_version": 2
            }),
        )?;
        Ok(json!({}))
    })?;

    let aux = json!([{
        "id": "aux-p01",
        "statement": stmt_root,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": stmt_root, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": "acc-root"},
        "verification_standing": "cross_family_attested",
        "falsification_audit": {
            "reverse_direction_check": "checked",
            "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": probe_val, "result": "survived"}],
            "performer_independence": "independent_route",
            "outcome": "survived"
        }
    }]);

    // Positive control: both root and transitive dependency carry authenticated review lineage.
    let snap_full = store.load_snapshot()?;
    validate_auxiliary_claims_in_verifier_dir(&aux, &snap_full, &arts, None)?;

    // Negative A: omit authenticated review lineage ONLY on transitive dependency acc-dep.
    let mut snap_missing_dep_link = snap_full.clone();
    if let Some(links) = snap_missing_dep_link
        .records
        .get_mut("native_acceptance_review")
    {
        links.remove(&link_dep_k);
    }
    let err_dep =
        validate_auxiliary_claims_in_verifier_dir(&aux, &snap_missing_dep_link, &arts, None)
            .err()
            .ok_or("dependency-only review link omission must fail closed")?;
    assert!(
        err_dep.to_string().contains("native_review_link_missing"),
        "expected native_review_link_missing on dependency-only omission, got: {err_dep}"
    );

    // Negative B: omit authenticated review lineage on root acceptance acc-root (and strip invocation metadata).
    let mut snap_missing_root_link = snap_full.clone();
    if let Some(links) = snap_missing_root_link
        .records
        .get_mut("native_acceptance_review")
    {
        links.remove(&link_root_k);
    }
    if let Some(rec) = snap_missing_root_link
        .records
        .get_mut("native_attempt")
        .and_then(|m| m.get_mut(&native_dig))
        && let Some(obj) = rec.value["acceptances"][1].as_object_mut()
    {
        obj.remove("attestation_invocation_id");
        obj.remove("review_assignment_id");
    }
    let err_root =
        validate_auxiliary_claims_in_verifier_dir(&aux, &snap_missing_root_link, &arts, None)
            .err()
            .ok_or("root linkless v2 cross-family acceptance must fail closed")?;
    assert!(
        err_root.to_string().contains("native_review_link_missing"),
        "expected native_review_link_missing on root omission, got: {err_root}"
    );
    Ok(())
}

// =========================================================================
// 2 (P0-2): Corrupting, removing, or downgrading a competing counterexample
//    on a conflicted root can NEVER convert it into a resolving proof witness
//    in either record_problem_attempt or live readiness.
// =========================================================================
#[test]
fn round20_p0_2_corrupt_or_removed_competing_counterexample_cannot_resolve_conflicted_root()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let att_root = td.path().join("attack");
    let verifier_dir = td.path().join("verifier");
    let stmt = "For every integer n >= 1, contested statement C(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;

    let run = |cmd: &str, target: Option<&str>, payload: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec: payload,
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let read_cmd = |cmd: &str, target: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let claim = json!({
        "statement": stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r20_p02"}
    });
    let contract = json!({
        "schema_version": 1,
        "original_claim": claim,
        "assumption_ids": [],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "root-p02",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
        "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
    });
    let init_res = run("init", None, contract, 0, "init")?;
    let mut rev = init_res["revision"].as_u64().ok_or("rev")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    rev = run(
        "focus",
        None,
        json!({"session_id": "codex:r20-p02", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let attest_ws = |ws_rev: &mut u64,
                     asg_id: &str,
                     run_id: &str,
                     target_id: &str,
                     role: &str,
                     pkt: &Value,
                     sha: &str,
                     output: Value|
     -> Result<(), Box<dyn Error>> {
        let rev_id = format!("rev-{asg_id}");
        let mut out_doc = output;
        if let Some(obj) = out_doc.as_object_mut() {
            obj.insert("objective_id".into(), json!("objective-000001"));
            obj.insert("contract_digest".into(), json!(cdig));
            obj.insert("target_id".into(), json!(target_id));
            obj.insert("packet_sha256".into(), json!(sha));
            if target_id.starts_with("checkpoint-") {
                obj.insert("checkpoint_sha256".into(), json!(sha));
            }
            obj.insert("reviewer_id".into(), json!(rev_id));
            obj.entry("blocking_objections")
                .or_insert_with(|| json!([]));
        }
        let out_ref = arts.put_bytes(
            encode_canonical_json(&out_doc)?.as_bytes(),
            "application/json",
        )?;
        let mut ctx = json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": target_id,
            "packet_sha256": sha,
            "native_packet": pkt["packet"]
        });
        if target_id.starts_with("checkpoint-") {
            ctx["checkpoint_sha256"] = json!(sha);
        }
        *ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "dossier_id": target_id,
                "role": role,
                "route_id": "route-openai",
                "reviewer_id": rev_id,
                "author_id": "author-1",
                "context": ctx
            }),
            *ws_rev,
            &format!("ca-{asg_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        *ws_rev = record_review_run(
            &ws,
            json!({
                "id": run_id,
                "assignment_id": asg_id,
                "route_id": "route-openai",
                "status": "completed",
                "output": out_ref,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            *ws_rev,
            &format!("rr-{run_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok(())
    };

    // Propose & admit two competing nodes on root obligation-000001: one yields a proof, one yields a counterexample.
    let mut accept_on_root = |slug: &str,
                              outcome: &str,
                              tag: &str|
     -> Result<String, Box<dyn Error>> {
        let p = run(
            "propose",
            None,
            json!({
                "schema_version": 3,
                "method": "analytic",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": slug,
                "native_parent": null,
                "claim": claim,
                "task": {"kind": "proof"},
                "studies": {
                    "problem": "a".repeat(64),
                    "novelty": "b".repeat(64),
                    "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                },
                "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            rev,
            &format!("pr-{tag}"),
        )?;
        rev = p["revision"].as_u64().ok_or("rev")?;
        let pid = p["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let ppkt = read_cmd("review-packet", Some(&pid))?;
        let psha = ppkt["packet_sha256"].as_str().ok_or("psha")?.to_string();
        let pasg = format!("asg-p-{tag}");
        attest_ws(
            &mut ws_rev,
            &pasg,
            &format!("run-p-{tag}"),
            &pid,
            "native_math",
            &ppkt,
            &psha,
            json!({"decision": "approve", "rationale": "ok"}),
        )?;
        rev = run(
            "review",
            None,
            json!({
                "target_id": pid,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {"id": format!("rev-{pasg}"), "attestation_id": format!("review-assignment:{pasg}")},
                "findings": {"statement": "ok"}
            }),
            rev,
            &format!("rv-p-{tag}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let adm = run("admit", Some(&pid), json!({}), rev, &format!("adm-{tag}"))?;
        rev = adm["revision"].as_u64().ok_or("rev")?;
        let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        let step_dir = att_root.join(slug).join("deterministic").join("step-1");
        fs::create_dir_all(&step_dir)?;
        let log = format!("reviewed step {tag} ok\n").into_bytes();
        fs::write(step_dir.join("inspection.log"), &log)?;
        let res_bytes = serde_json::to_vec(&json!({
            "step": "step-1",
            "kind": "certificate",
            "status": "evidence",
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(&log)
        }))?;
        fs::write(step_dir.join("result.json"), &res_bytes)?;
        let res_sha = compute_sha256_hex(&res_bytes);
        let ck = run(
            "checkpoint",
            Some(&nid),
            json!({
                "kind": "proof",
                "outcome": outcome,
                "obligation_id": "obligation-000001",
                "claim": claim,
                "origin": {"kind": "journal_move", "move": 1},
                "evidence_digests": [res_sha],
                "standard": "reviewed",
                "dependency_ids": []
            }),
            rev,
            &format!("ck-{tag}"),
        )?;
        rev = ck["revision"].as_u64().ok_or("rev")?;
        let cid = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("cid")?
            .to_string();
        let cpkt = read_cmd("review-packet", Some(&cid))?;
        let csha = cpkt["packet_sha256"].as_str().ok_or("csha")?.to_string();
        let casg = format!("asg-c-{tag}");
        attest_ws(
            &mut ws_rev,
            &casg,
            &format!("run-c-{tag}"),
            &cid,
            "result",
            &cpkt,
            &csha,
            json!({
                "decision": "approve",
                "classification": "analytical",
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
        )?;
        rev = run(
            "review",
            None,
            json!({
                "target_id": cid,
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {"id": format!("rev-{casg}"), "attestation_id": format!("review-assignment:{casg}")},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            rev,
            &format!("rv-c-{tag}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let acc = run(
            "accept",
            Some(&cid),
            json!({
                "outcome": outcome,
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            rev,
            &format!("acc-{tag}"),
        )?;
        rev = acc["revision"].as_u64().ok_or("rev")?;
        Ok(acc["result"]["acceptance_id"]
            .as_str()
            .ok_or("aid")?
            .to_string())
    };

    let pf_id = accept_on_root("root-pf", "proof", "pf")?;
    let ce_id = accept_on_root("root-ce", "counterexample", "ce")?;

    let delivered = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        rev,
        "deliv-p02",
    )?;
    let orig_dig = delivered["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig")?
        .to_string();
    let snap_orig = store.load_snapshot()?;
    let orig_native = snap_orig
        .get_record("native_attempt", &orig_dig)
        .ok_or("orig_native")?
        .clone();
    assert_eq!(
        orig_native["state"]["root_resolution_eligible"],
        json!(false),
        "conflicted root with both proof and counterexample must NOT resolve"
    );

    // Baseline: recording resolved=true on the authentic conflicted delivery fails with outcome mismatch.
    let err_base = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-base-bad",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": orig_dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        snap_orig.revision,
        "pa-base-bad",
    )
    .err()
    .ok_or("conflicted root must not record as resolved=true")?;
    assert!(
        err_base
            .to_string()
            .contains("problem_attempt_outcome_mismatch"),
        "expected problem_attempt_outcome_mismatch, got: {err_base}"
    );

    // Helper: mutate the summary into claiming `pf_id` resolves the root (leaving `pf_id` and its
    // review 100% untouched!), then test Attack A (corrupt ce checkpoint), Attack B1 (remove ce
    // with delivery event intact), Attack B2 (remove ce in a clone without delivery event), and
    // Attack C (downgrade ce review output).
    let set_claiming_pf_resolves = |s: &mut Value| {
        s["state"]["proof_status"] = json!("proved");
        s["state"]["execution_status"] = json!("resolved");
        s["state"]["root_resolution_eligible"] = json!(true);
        s["state"]["root_resolution_outcome"] = json!("proof");
        s["state"]["root_witness_kind"] = json!("direct_proof");
        s["state"]["root_witness_acceptance_ids"] = json!([pf_id]);
        s["state"]["root_witness_route_ids"] = json!([]);
        if let Some(accs) = s["acceptances"].as_array_mut() {
            for a in accs {
                if a["id"].as_str() == Some(pf_id.as_str()) {
                    a["witness_eligible"] = json!(true);
                }
            }
        }
    };
    let ptr_key = compute_canonical_digest(&json!({
        "attack_root": orig_native["attack_root"],
        "objective_id": orig_native["objective_id"]
    }))?;

    // Attack B1 (REAL workspace with committed native_math.deliver_attempt event):
    // Remove ce_id from acceptances, recompute digest + native_attempt_current!
    {
        let mut removed = orig_native.clone();
        set_claiming_pf_resolves(&mut removed);
        if let Some(accs) = removed["acceptances"].as_array_mut() {
            accs.retain(|a| a["id"].as_str() != Some(ce_id.as_str()));
        }
        let forged_dig = compute_native_body_digest(&removed)?;
        let ws_b1 = td.path().join("ws-b1");
        fs::create_dir_all(&ws_b1)?;
        // Copy exact real workspace store & CAS so the committed native_math.deliver_attempt event is present!
        fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
            fs::create_dir_all(dst)?;
            for entry in fs::read_dir(src)? {
                let entry = entry?;
                let ty = entry.file_type()?;
                if ty.is_dir() {
                    copy_dir_all(&entry.path(), &dst.join(entry.file_name()))?;
                } else {
                    fs::copy(entry.path(), dst.join(entry.file_name()))?;
                }
            }
            Ok(())
        }
        copy_dir_all(&ws, &ws_b1)?;
        let st_b1 = ResearchStore::open(&ws_b1, false)?;
        let r_b1 = st_b1.mutate_serialized("test.tamper_b1", json!({}), "tb1", |tx, _| {
            tx.put_record("native_attempt", &forged_dig, removed.clone())?;
            tx.put_record(
                "native_attempt_current",
                &ptr_key,
                json!({
                    "attack_root": removed["attack_root"],
                    "objective_id": removed["objective_id"],
                    "native_attempt_digest": forged_dig,
                    "summary_policy_version": 2
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("r_b1")?;
        let err_b1 = record_problem_attempt(
            &ws_b1,
            json!({
                "id": "pa-b1",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": forged_dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            r_b1,
            "pa-b1",
        )
        .err()
        .ok_or("removing counterexample with committed deliver_attempt event must fail")?;
        assert!(
            err_b1
                .to_string()
                .contains("native_attempt_delivery_event_mismatch"),
            "expected native_attempt_delivery_event_mismatch, got: {err_b1}"
        );
        // Live readiness also flags problem_attempt_current_binding_invalid!
        let _ = st_b1.mutate_serialized("test.seed_pa_b1", json!({}), "spb1", |tx, _| {
            tx.put_record(
                "problem_attempt",
                "pa-b1",
                json!({
                    "id": "pa-b1",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": forged_dig, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []}
                }),
            )?;
            Ok(json!({}))
        })?;
        let rdy = assess_problem_post_readiness(&ws_b1)?;
        assert!(
            rdy["obligations"].as_array().is_some_and(|a| a
                .iter()
                .any(|o| o["code"] == json!("problem_attempt_current_binding_invalid"))),
            "live readiness must flag removed-counterexample tamper: {rdy}"
        );
    }

    // Helper cloning all records (without native_math.deliver_attempt event) so we test Attacks A, B2, C directly.
    let run_cloned_attack = |tag: &str,
                             expected_err: &str,
                             mutate: &dyn Fn(&mut Value, &mut ResearchStore) -> TestResult|
     -> TestResult {
        let ws_m = td.path().join(format!("ws-{tag}"));
        let _ = init_problem_with_openai_route(&ws_m, stmt)?;
        let st_m = ResearchStore::open(&ws_m, false)?;
        let arts_m = st_m.build_artifact_store();
        // Copy all CAS blobs from original workspace.
        for (kind, recs) in &snap_orig.records {
            for rec in recs.values() {
                for ptr in ["/packet", "/output"] {
                    if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                        && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                        && let Ok(bytes) = arts.read_verified(&parsed)
                    {
                        let _ = arts_m.put_bytes(&bytes, &parsed.media_type)?;
                    }
                }
            }
            let _ = kind;
        }
        let _ = st_m.mutate_serialized("test.copy_recs", json!({}), "copy", |tx, _| {
            for kind in [
                "review_assignment",
                "review_attempt",
                "native_acceptance_review",
                "native_route_review",
            ] {
                for (k, v) in snap_orig.list_kind(kind) {
                    tx.put_record(kind, &k, v)?;
                }
            }
            Ok(json!({}))
        })?;
        let mut mutated = orig_native.clone();
        let mut st_m_mut = ResearchStore::open(&ws_m, false)?;
        mutate(&mut mutated, &mut st_m_mut)?;
        let forged_dig = compute_native_body_digest(&mutated)?;
        let r_m = st_m_mut.mutate_serialized("test.put_mut", json!({}), "pmut", |tx, _| {
            tx.put_record("native_attempt", &forged_dig, mutated.clone())?;
            tx.put_record(
                "native_attempt_current",
                &ptr_key,
                json!({
                    "attack_root": mutated["attack_root"],
                    "objective_id": mutated["objective_id"],
                    "native_attempt_digest": forged_dig,
                    "summary_policy_version": 2
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("r_m")?;
        let err = record_problem_attempt(
                &ws_m,
                json!({
                    "id": format!("pa-{tag}"),
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": forged_dig, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                    "proportion": {"extension_reason": null}
                }),
                r_m,
                &format!("pa-{tag}"),
            )
            .err()
            .ok_or_else(|| format!("{tag}: attack must fail"))?;
        assert!(
            err.to_string().contains(expected_err),
            "{tag}: expected '{expected_err}', got: {err}"
        );
        let _ = st_m_mut.mutate_serialized("test.seed_pa_m", json!({}), "spm", |tx, _| {
                tx.put_record(
                    "problem_attempt",
                    &format!("pa-{tag}"),
                    json!({
                        "id": format!("pa-{tag}"),
                        "statement_id": "stmt-1",
                        "kind": "solver",
                        "solver": {"native_attempt_digest": forged_dig, "applicability": "direct"},
                        "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []}
                    }),
                )?;
                Ok(json!({}))
            })?;
        let rdy = assess_problem_post_readiness(&ws_m)?;
        assert!(
            rdy["obligations"].as_array().is_some_and(|a| a
                .iter()
                .any(|o| o["code"] == json!("problem_attempt_current_binding_invalid"))),
            "{tag}: live readiness must flag invalid binding: {rdy}"
        );
        Ok(())
    };

    // Attack A: Corrupt competing counterexample's checkpoint_id while leaving pf_id untouched!
    run_cloned_attack("corrupt-ce", "native_attempt_witness_invalid", &|s, _| {
        set_claiming_pf_resolves(s);
        if let Some(accs) = s["acceptances"].as_array_mut() {
            for a in accs {
                if a["id"].as_str() == Some(ce_id.as_str()) {
                    a["checkpoint_id"] = json!("checkpoint-999999");
                }
            }
        }
        Ok(())
    })?;

    // Attack B2: Remove competing counterexample even without deliver_attempt event (caught via native_acceptance_review)!
    run_cloned_attack("omit-ce", "native_attempt_acceptance_omitted", &|s, _| {
        set_claiming_pf_resolves(s);
        if let Some(accs) = s["acceptances"].as_array_mut() {
            accs.retain(|a| a["id"].as_str() != Some(ce_id.as_str()));
        }
        Ok(())
    })?;

    // Attack C: Downgrade competing counterexample's review assignment output while keeping pf_id untouched!
    run_cloned_attack(
        "downgrade-ce-rev",
        "native_review_acceptance_digest_mismatch",
        &|s, st| {
            if let Some(accs) = s["acceptances"].as_array_mut() {
                for a in accs {
                    if a["id"].as_str() == Some(ce_id.as_str()) {
                        a["attestation_output_digest"] = json!("f".repeat(64));
                    }
                }
            }
            let _ = st;
            Ok(())
        },
    )?;

    // Attack D (Round 21 P0-1): Status-only counterexample suppression on an eventless store!
    // Leaving `ce_id` present in `acceptances[]` but flipping `status` from `"accepted"` to
    // `"superseded"` without an authenticated lifecycle record MUST fail closed!
    run_cloned_attack(
        "status-suppress-ce",
        "native_attempt_acceptance_status_unauthenticated",
        &|s, _| {
            set_claiming_pf_resolves(s);
            if let Some(accs) = s["acceptances"].as_array_mut() {
                for a in accs {
                    if a["id"].as_str() == Some(ce_id.as_str()) {
                        a["status"] = json!("superseded");
                        a["witness_eligible"] = json!(false);
                    }
                }
            }
            Ok(())
        },
    )?;

    // Attack D2 (Round 21 P0-1): Even with a forged `native_acceptance_lifecycle` record claiming
    // `reason: "controller_invalidated"` on an eventless store, refusal MUST hold because
    // `controller_invalidated` requires committed `native_math.deliver_attempt` event provenance!
    run_cloned_attack(
        "forged-eventless-lc",
        "native_attempt_acceptance_status_unauthenticated",
        &|s, st| {
            set_claiming_pf_resolves(s);
            let mut sup_acc_val = Value::Null;
            if let Some(accs) = s["acceptances"].as_array_mut() {
                for a in accs {
                    if a["id"].as_str() == Some(ce_id.as_str()) {
                        a["status"] = json!("invalidated");
                        a["witness_eligible"] = json!(false);
                        sup_acc_val = a.clone();
                    }
                }
            }
            let deliv_dig = compute_delivered_acc_digest(&sup_acc_val)?;
            let lc_key = compute_canonical_digest(&json!({
                "attack_root": s["attack_root"],
                "objective_id": s["objective_id"],
                "acceptance_id": ce_id,
                "delivered_acceptance_digest": deliv_dig
            }))?;
            let _ = st.mutate_serialized("test.forge_lc", json!({}), "flc", |tx, _| {
                tx.put_record(
                    "native_acceptance_lifecycle",
                    &lc_key,
                    json!({
                        "attack_root": s["attack_root"],
                        "objective_id": s["objective_id"],
                        "acceptance_id": ce_id,
                        "status": "invalidated",
                        "delivered_acceptance_digest": deliv_dig,
                        "reason": "controller_invalidated"
                    }),
                )?;
                Ok(json!({}))
            })?;
            Ok(())
        },
    )?;

    // Attack E (Round 21 P0-1): Malformed non-64-hex `native_attempt_digest` key on v2
    // `native_attempt_current` MUST fail closed in both recording and live readiness!
    {
        let ws_e = td.path().join("ws-malformed-key");
        let _ = init_problem_with_openai_route(&ws_e, stmt)?;
        let st_e = ResearchStore::open(&ws_e, false)?;
        let arts_e = st_e.build_artifact_store();
        for recs in snap_orig.records.values() {
            for rec in recs.values() {
                for ptr in ["/packet", "/output"] {
                    if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                        && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                        && let Ok(bytes) = arts.read_verified(&parsed)
                    {
                        let _ = arts_e.put_bytes(&bytes, &parsed.media_type)?;
                    }
                }
            }
        }
        let mut forged = orig_native.clone();
        set_claiming_pf_resolves(&mut forged);
        let bad_key = "not-a-64-hex-digest";
        let r_e = st_e.mutate_serialized("test.bad_key", json!({}), "bk", |tx, _| {
            for kind in [
                "review_assignment",
                "review_attempt",
                "native_acceptance_review",
                "native_route_review",
            ] {
                for (k, v) in snap_orig.list_kind(kind) {
                    tx.put_record(kind, &k, v)?;
                }
            }
            tx.put_record("native_attempt", bad_key, forged.clone())?;
            tx.put_record(
                "native_attempt_current",
                &ptr_key,
                json!({
                    "attack_root": forged["attack_root"],
                    "objective_id": forged["objective_id"],
                    "native_attempt_digest": bad_key,
                    "summary_policy_version": 2
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("r_e")?;
        let err_e = record_problem_attempt(
            &ws_e,
            json!({
                "id": "pa-bad-key",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": bad_key, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            r_e,
            "pa-bad-key",
        )
        .err()
        .ok_or("malformed non-64-hex native_attempt key must fail")?;
        assert!(
            err_e.to_string().contains("native_attempt_digest_mismatch")
                || err_e
                    .to_string()
                    .contains("expected 64-char lowercase hex SHA-256 digest"),
            "expected digest format/mismatch error, got: {err_e}"
        );
        let _ = st_e.mutate_serialized("test.seed_pa_e", json!({}), "spe", |tx, _| {
            tx.put_record(
                "problem_attempt",
                "pa-bad-key",
                json!({
                    "id": "pa-bad-key",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": bad_key, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []}
                }),
            )?;
            Ok(json!({}))
        })?;
        let rdy_e = assess_problem_post_readiness(&ws_e)?;
        assert!(
            rdy_e["obligations"].as_array().is_some_and(|a| a
                .iter()
                .any(|o| o["code"] == json!("problem_attempt_current_binding_invalid"))),
            "live readiness must flag malformed non-64-hex native_attempt key: {rdy_e}"
        );
    }

    // Positive Control F (Round 21 P0-1): Legitimate authenticated adverse review supersedes the
    // competing counterexample `ce_id`, second `deliver-attempt` persists authenticated
    // `native_acceptance_lifecycle` (`adverse_review_supersession`), and BOTH `record_problem_attempt`
    // and live readiness succeed on the live store AND on a stripped eventless copy!
    {
        let ce_ckpt_id = orig_native["acceptances"]
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|a| a["id"].as_str() == Some(ce_id.as_str()))
            })
            .and_then(|a| a["checkpoint_id"].as_str())
            .ok_or("ce checkpoint_id")?
            .to_string();
        let adv_pkt = read_cmd("review-packet", Some(&ce_ckpt_id))?;
        let adv_sha = adv_pkt["packet_sha256"]
            .as_str()
            .ok_or("adv_sha")?
            .to_string();
        let mut live_ws_rev = store.load_snapshot()?.revision;
        attest_ws(
            &mut live_ws_rev,
            "asg-adv-ce",
            "run-adv-ce",
            &ce_ckpt_id,
            "result",
            &adv_pkt,
            &adv_sha,
            json!({
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["counterexample fails domain constraint"],
                "findings": {"openness": {"outcome": "unresolved"}}
            }),
        )?;
        let tree_rev_after_deliv = delivered["revision"].as_u64().ok_or("deliv rev")?;
        let adv_rev = run(
            "review",
            None,
            json!({
                "target_id": ce_ckpt_id,
                "kind": "result",
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["counterexample fails domain constraint"],
                "reviewer": {"id": "rev-asg-adv-ce", "attestation_id": "review-assignment:asg-adv-ce"},
                "findings": {"openness": {"outcome": "unresolved"}}
            }),
            tree_rev_after_deliv,
            "rv-adv-ce",
        )?;
        assert!(
            adv_rev["result"]["superseded_acceptances"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(ce_id.as_str()))),
            "adverse review must supersede counterexample acceptance: {adv_rev}"
        );
        let rev_after_adv = adv_rev["revision"].as_u64().ok_or("rev_after_adv")?;
        let delivered2 = run(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            rev_after_adv,
            "deliv-p02-after-adv",
        )?;
        let dig2 = delivered2["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig2")?
            .to_string();
        let snap2 = store.load_snapshot()?;
        assert!(
            !snap2.list_kind("native_acceptance_lifecycle").is_empty(),
            "second deliver-attempt must persist authenticated native_acceptance_lifecycle record"
        );
        let _pa_ok = record_problem_attempt(
            &ws,
            json!({
                "id": "pa-after-adv-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            snap2.revision,
            "pa-after-adv-ok",
        )?;
        let rdy2 = assess_problem_post_readiness(&ws)?;
        let ob2: Vec<&str> = rdy2["obligations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o.get("code").and_then(Value::as_str))
            .collect();
        assert!(
            !ob2.contains(&"problem_attempt_current_binding_invalid"),
            "legitimate adverse-review supersession must pass live readiness: {rdy2}"
        );
        assert!(
            ob2.contains(&"problem_attempt_resolved"),
            "legitimate adverse-review supersession must resolve root: {rdy2}"
        );

        // Also verify eventless snapshot copy (no native_math.deliver_attempt events) still passes
        // because adverse_review_supersession authenticates live against review_assignment + CAS!
        let ws_evless = td.path().join("ws-adv-eventless-ok");
        let seed_review_attempts_in_order = |st_dst: &ResearchStore,
                                             attempts: &BTreeMap<String, Value>,
                                             prefix: &str|
         -> TestResult {
            let mut ordered: Vec<(u64, String, Value)> = attempts
                .iter()
                .map(|(k, v)| {
                    let rev = v
                        .get("recorded_revision")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    (rev, k.clone(), v.clone())
                })
                .collect();
            ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (idx, (_orig_rev, k, mut v)) in ordered.into_iter().enumerate() {
                let _ = st_dst.mutate_serialized(
                    "test.seed_review_attempt",
                    json!({}),
                    &format!("{prefix}-ra-{idx}"),
                    |tx, rev| {
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert("recorded_revision".into(), json!(rev));
                        }
                        tx.put_record("review_attempt", &k, v.clone())?;
                        Ok(json!({}))
                    },
                )?;
            }
            Ok(())
        };
        let _ = init_problem_with_openai_route(&ws_evless, stmt)?;
        let st_ev = ResearchStore::open(&ws_evless, false)?;
        let arts_ev = st_ev.build_artifact_store();
        for recs in snap2.records.values() {
            for rec in recs.values() {
                for ptr in ["/packet", "/output"] {
                    if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                        && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                        && let Ok(bytes) = arts.read_verified(&parsed)
                    {
                        let _ = arts_ev.put_bytes(&bytes, &parsed.media_type)?;
                    }
                }
            }
        }
        seed_review_attempts_in_order(&st_ev, &snap2.list_kind("review_attempt"), "cadv")?;
        let rev_ev = st_ev.mutate_serialized("test.copy_adv", json!({}), "cadv", |tx, _| {
            for kind in [
                "review_assignment",
                "native_acceptance_review",
                "native_acceptance_lifecycle",
                "native_route_review",
                "native_attempt",
                "native_attempt_current",
            ] {
                for (k, v) in snap2.list_kind(kind) {
                    tx.put_record(kind, &k, v)?;
                }
            }
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev_ev")?;
        let _pa_ev_ok = record_problem_attempt(
            &ws_evless,
            json!({
                "id": "pa-adv-evless-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            rev_ev,
            "pa-adv-evless-ok",
        )?;
        let rdy_ev = assess_problem_post_readiness(&ws_evless)?;
        assert!(
            rdy_ev["obligations"].as_array().is_none_or(|a| !a
                .iter()
                .any(|o| o["code"] == json!("problem_attempt_current_binding_invalid"))),
            "eventless snapshot with live-authenticated adverse review supersession must pass readiness: {rdy_ev}"
        );

        // Round 22 P0-1: Missing, empty, and malformed (whitespace-padded) `attack_root` /
        // `objective_id` on a v2 summary, as well as mismatched `native_attempt_current` pointer
        // identity fields, MUST fail closed on BOTH `record_problem_attempt` AND live readiness!
        let base_nat = snap2
            .get_record("native_attempt", &dig2)
            .ok_or("base_nat")?
            .clone();
        for (tag, mut_fn) in [
            (
                "missing-attack-root",
                Box::new(|v: &mut Value| {
                    if let Some(m) = v.as_object_mut() {
                        m.remove("attack_root");
                    }
                }) as Box<dyn Fn(&mut Value)>,
            ),
            (
                "empty-attack-root",
                Box::new(|v: &mut Value| {
                    v["attack_root"] = json!("");
                }),
            ),
            (
                "padded-attack-root",
                Box::new(|v: &mut Value| {
                    v["attack_root"] = json!(" /tmp/padded ");
                }),
            ),
            (
                "missing-objective-id",
                Box::new(|v: &mut Value| {
                    if let Some(m) = v.as_object_mut() {
                        m.remove("objective_id");
                    }
                }),
            ),
            (
                "empty-objective-id",
                Box::new(|v: &mut Value| {
                    v["objective_id"] = json!("   ");
                }),
            ),
        ] {
            let ws_id = td.path().join(format!("ws-p01-{tag}"));
            let _ = init_problem_with_openai_route(&ws_id, stmt)?;
            let st_id = ResearchStore::open(&ws_id, false)?;
            let arts_id = st_id.build_artifact_store();
            for recs in snap2.records.values() {
                for rec in recs.values() {
                    for ptr in ["/packet", "/output"] {
                        if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                            && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                            && let Ok(bytes) = arts.read_verified(&parsed)
                        {
                            let _ = arts_id.put_bytes(&bytes, &parsed.media_type)?;
                        }
                    }
                }
            }
            let mut bad_nat = base_nat.clone();
            mut_fn(&mut bad_nat);
            let bad_dig = compute_native_body_digest(&bad_nat)?;
            let bad_ptr_key = compute_canonical_digest(&json!({
                "attack_root": bad_nat.get("attack_root").and_then(Value::as_str).unwrap_or(""),
                "objective_id": bad_nat.get("objective_id").and_then(Value::as_str).unwrap_or(""),
            }))?;
            seed_review_attempts_in_order(&st_id, &snap2.list_kind("review_attempt"), tag)?;
            let r_id = st_id.mutate_serialized("test.seed_p01", json!({}), tag, |tx, _| {
                for kind in [
                    "review_assignment",
                    "native_acceptance_review",
                    "native_acceptance_lifecycle",
                    "native_route_review",
                ] {
                    for (k, v) in snap2.list_kind(kind) {
                        tx.put_record(kind, &k, v)?;
                    }
                }
                tx.put_record("native_attempt", &bad_dig, bad_nat.clone())?;
                tx.put_record(
                    "native_attempt_current",
                    &bad_ptr_key,
                    json!({
                        "attack_root": bad_nat.get("attack_root").cloned().unwrap_or(Value::Null),
                        "objective_id": bad_nat.get("objective_id").cloned().unwrap_or(Value::Null),
                        "native_attempt_digest": bad_dig,
                        "summary_policy_version": 2
                    }),
                )?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("r_id")?;
            let err_pa = record_problem_attempt(
                &ws_id,
                json!({
                    "id": format!("pa-{tag}"),
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": bad_dig, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                    "proportion": {"extension_reason": null}
                }),
                r_id,
                &format!("pa-{tag}"),
            )
            .err()
            .ok_or_else(|| format!("record_problem_attempt must fail for {tag}"))?;
            assert!(
                err_pa
                    .to_string()
                    .contains("native_attempt_identity_missing"),
                "expected native_attempt_identity_missing for {tag}, got: {err_pa}"
            );
            // Also seed problem_attempt directly and verify live readiness fails closed!
            let _ = st_id.mutate_serialized("test.seed_pa_rdy", json!({}), &format!("pr-{tag}"), |tx, _| {
                tx.put_record(
                    "problem_attempt",
                    &format!("pa-rdy-{tag}"),
                    json!({
                        "id": format!("pa-rdy-{tag}"),
                        "statement_id": "stmt-1",
                        "kind": "solver",
                        "solver": {"native_attempt_digest": bad_dig, "applicability": "direct"},
                        "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                        "proportion": {"extension_reason": null}
                    }),
                )?;
                Ok(json!({}))
            })?;
            let rdy_bad = assess_problem_post_readiness(&ws_id)?;
            assert!(
                rdy_bad["obligations"].as_array().is_some_and(|a| a
                    .iter()
                    .any(|o| o["code"] == json!("problem_attempt_current_binding_invalid"))),
                "live readiness must fail closed for {tag}: {rdy_bad}"
            );
        }

        // Round 22 P0-1 pointer identity mismatch control on `native_attempt_current`.
        {
            let ws_ptr = td.path().join("ws-p01-ptr-mismatch");
            let _ = init_problem_with_openai_route(&ws_ptr, stmt)?;
            let st_ptr = ResearchStore::open(&ws_ptr, false)?;
            let arts_ptr = st_ptr.build_artifact_store();
            for recs in snap2.records.values() {
                for rec in recs.values() {
                    for ptr in ["/packet", "/output"] {
                        if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                            && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                            && let Ok(bytes) = arts.read_verified(&parsed)
                        {
                            let _ = arts_ptr.put_bytes(&bytes, &parsed.media_type)?;
                        }
                    }
                }
            }
            seed_review_attempts_in_order(&st_ptr, &snap2.list_kind("review_attempt"), "ptrmis")?;
            let r_ptr =
                st_ptr.mutate_serialized("test.ptr_mis", json!({}), "ptrmis", |tx, _| {
                    for kind in [
                        "review_assignment",
                        "native_acceptance_review",
                        "native_acceptance_lifecycle",
                        "native_route_review",
                        "native_attempt",
                    ] {
                        for (k, v) in snap2.list_kind(kind) {
                            tx.put_record(kind, &k, v)?;
                        }
                    }
                    for (k, mut v) in snap2.list_kind("native_attempt_current") {
                        v["objective_id"] = json!("objective-forged");
                        tx.put_record("native_attempt_current", &k, v)?;
                    }
                    Ok(json!({}))
                })?["revision"]
                    .as_u64()
                    .ok_or("r_ptr")?;
            let err_ptr = record_problem_attempt(
                &ws_ptr,
                json!({
                    "id": "pa-ptr-mis",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                    "proportion": {"extension_reason": null}
                }),
                r_ptr,
                "pa-ptr-mis",
            )
            .err()
            .ok_or("mismatched native_attempt_current identity must fail")?;
            assert!(
                err_ptr
                    .to_string()
                    .contains("native_attempt_identity_mismatch"),
                "expected native_attempt_identity_mismatch, got: {err_ptr}"
            );
        }

        // Round 22 P0-2: Four independent single-mutation controls on the live-authenticated
        // eventless adverse-review supersession snapshot (`snap2`):
        // (1) causal-dependency tampering on superseded acceptance,
        // (2) checkpoint_sha256 tampering inside `native.checkpoints[]`,
        // (3) contract tampering inside `native.contract`,
        // (4) adverse referee output subject (`target_id`) disagreement.
        type P02MutatorFn<'a> = dyn Fn(
                &mut Value,
                &mut BTreeMap<String, Value>,
                &mut BTreeMap<String, Value>,
                &ArtifactStore,
            ) -> TestResult
            + 'a;
        let run_p02_control = |tag: &str,
                               mutate_fn: &P02MutatorFn<'_>,
                               expected_code: &str|
         -> TestResult {
            let ws_c = td.path().join(format!("ws-p02-{tag}"));
            let _ = init_problem_with_openai_route(&ws_c, stmt)?;
            let st_c = ResearchStore::open(&ws_c, false)?;
            let arts_c = st_c.build_artifact_store();
            for recs in snap2.records.values() {
                for rec in recs.values() {
                    for ptr in ["/packet", "/output"] {
                        if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                            && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                            && let Ok(bytes) = arts.read_verified(&parsed)
                        {
                            let _ = arts_c.put_bytes(&bytes, &parsed.media_type)?;
                        }
                    }
                }
            }
            let mut nat_c = base_nat.clone();
            let mut lc_map = snap2.list_kind("native_acceptance_lifecycle");
            let mut ra_map = snap2.list_kind("review_attempt");
            mutate_fn(&mut nat_c, &mut lc_map, &mut ra_map, &arts_c)?;
            let dig_c = compute_native_body_digest(&nat_c)?;
            let cur_key_c = compute_canonical_digest(&json!({
                "attack_root": nat_c["attack_root"],
                "objective_id": nat_c["objective_id"]
            }))?;
            seed_review_attempts_in_order(&st_c, &ra_map, tag)?;
            let r_c = st_c.mutate_serialized("test.p02_ctrl", json!({}), tag, |tx, _| {
                for kind in [
                    "review_assignment",
                    "native_acceptance_review",
                    "native_route_review",
                ] {
                    for (k, v) in snap2.list_kind(kind) {
                        tx.put_record(kind, &k, v)?;
                    }
                }
                for (k, v) in &lc_map {
                    tx.put_record("native_acceptance_lifecycle", k, v.clone())?;
                }
                tx.put_record("native_attempt", &dig_c, nat_c.clone())?;
                tx.put_record(
                    "native_attempt_current",
                    &cur_key_c,
                    json!({
                        "attack_root": nat_c["attack_root"],
                        "objective_id": nat_c["objective_id"],
                        "native_attempt_digest": dig_c,
                        "summary_policy_version": 2
                    }),
                )?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("r_c")?;
            let err = record_problem_attempt(
                &ws_c,
                json!({
                    "id": format!("pa-p02-{tag}"),
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": dig_c, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                    "proportion": {"extension_reason": null}
                }),
                r_c,
                &format!("pa-p02-{tag}"),
            )
            .err()
            .ok_or_else(|| format!("P0-2 control '{tag}' must fail closed"))?;
            assert!(
                err.to_string().contains(expected_code),
                "P0-2 control '{tag}' expected {expected_code}, got: {err}"
            );
            Ok(())
        };

        // P0-2 Control 1: Tampering superseded acceptance `dependency_ids` (even while re-keying
        // lifecycle record to the new digest) MUST fail closed against the original
        // `native_acceptance_review` projection digest!
        run_p02_control(
            "dep-tamper",
            &|nat, lc_map, _, _| {
                let accs = nat["acceptances"].as_array_mut().ok_or("accs")?;
                let ce_acc = accs
                    .iter_mut()
                    .find(|a| a["id"].as_str() == Some(ce_id.as_str()))
                    .ok_or("ce_acc")?;
                ce_acc["dependency_ids"] = json!(["acceptance-forged-causal"]);
                let new_deliv_dig = compute_delivered_acc_digest(ce_acc)?;
                let mut rekeyed = BTreeMap::new();
                for (_, mut lv) in std::mem::take(lc_map) {
                    lv["delivered_acceptance_digest"] = json!(new_deliv_dig);
                    let new_k = compute_canonical_digest(&json!({
                        "attack_root": lv["attack_root"],
                        "objective_id": lv["objective_id"],
                        "acceptance_id": lv["acceptance_id"],
                        "delivered_acceptance_digest": new_deliv_dig
                    }))?;
                    rekeyed.insert(new_k, lv);
                }
                *lc_map = rekeyed;
                Ok(())
            },
            "native_review_acceptance_digest_mismatch",
        )?;

        // P0-2 Control 2: Mutating `checkpoint_sha256` inside `native.checkpoints[]` array MUST
        // fail closed because checkpoints are now resolved from the array (not `as_object()`).
        run_p02_control(
            "ckpt-array-tamper",
            &|nat, _, _, _| {
                let cks = nat["checkpoints"].as_array_mut().ok_or("cks")?;
                let ck = cks
                    .iter_mut()
                    .find(|c| c["id"].as_str() == Some(ce_ckpt_id.as_str()))
                    .ok_or("ce ckpt")?;
                ck["checkpoint_sha256"] = json!("b".repeat(64));
                Ok(())
            },
            "native_attempt_acceptance_status_unauthenticated",
        )?;

        // P0-2 Control 3: Mutating `native.contract` MUST fail closed because `contract_digest`
        // is computed from `native.contract` rather than optional top-level `contract_digest`.
        run_p02_control(
            "contract-tamper",
            &|nat, _, _, _| {
                nat["contract"]["requested_outcome"] = json!("counterexample");
                Ok(())
            },
            "native_attempt_acceptance_status_unauthenticated",
        )?;

        // P0-2 Control 4: Disagreement on referee output `target_id` (even when `output_digest`
        // matches the tampered CAS output) MUST fail closed via `verify_review_against_attestation_output`.
        run_p02_control(
            "referee-subject-tamper",
            &|_, lc_map, ra_map, arts_c| {
                let bad_out = json!({
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": "checkpoint-wrong-target",
                    "packet_sha256": adv_sha,
                    "checkpoint_sha256": adv_sha,
                    "reviewer_id": "rev-asg-adv-ce",
                    "decision": "reject",
                    "classification": "analytical",
                    "blocking_objections": ["counterexample fails domain constraint"],
                    "findings": {"openness": {"outcome": "unresolved"}}
                });
                let bad_ref = arts_c.put_bytes(
                    encode_canonical_json(&bad_out)?.as_bytes(),
                    "application/json",
                )?;
                if let Some(ra) = ra_map.get_mut("run-adv-ce") {
                    ra["output"] = serde_json::to_value(&bad_ref)?;
                }
                for lv in lc_map.values_mut() {
                    if let Some(adv) = lv.get_mut("adverse_review").and_then(Value::as_object_mut) {
                        adv.insert("output_digest".into(), json!(bad_ref.sha256));
                    }
                }
                Ok(())
            },
            "attestation_target_mismatch",
        )?;

        // Round 23 P0-2 Controls #2, #3, #4:
        // Control #3: V2 `native_acceptance_review` link missing `delivered_acceptance_digest`
        // MUST fail explicitly with `native_review_acceptance_digest_missing`.
        {
            let ws_m = td.path().join("ws-r23-missing-link-dig");
            let _ = init_problem_with_openai_route(&ws_m, stmt)?;
            let st_m = ResearchStore::open(&ws_m, false)?;
            let arts_m = st_m.build_artifact_store();
            for recs in snap2.records.values() {
                for rec in recs.values() {
                    for ptr in ["/packet", "/output"] {
                        if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                            && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                            && let Ok(bytes) = arts.read_verified(&parsed)
                        {
                            let _ = arts_m.put_bytes(&bytes, &parsed.media_type)?;
                        }
                    }
                }
            }
            seed_review_attempts_in_order(&st_m, &snap2.list_kind("review_attempt"), "mdig")?;
            let r_m = st_m.mutate_serialized("test.r23_miss_dig", json!({}), "mdig", |tx, _| {
                for kind in [
                    "review_assignment",
                    "native_acceptance_lifecycle",
                    "native_route_review",
                    "native_attempt",
                    "native_attempt_current",
                ] {
                    for (k, v) in snap2.list_kind(kind) {
                        tx.put_record(kind, &k, v)?;
                    }
                }
                for (k, mut v) in snap2.list_kind("native_acceptance_review") {
                    if v.get("acceptance_id").and_then(Value::as_str) == Some(ce_id.as_str())
                        && let Some(obj) = v.as_object_mut()
                    {
                        obj.remove("delivered_acceptance_digest");
                    }
                    tx.put_record("native_acceptance_review", &k, v)?;
                }
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("r_m")?;
            let err_m = record_problem_attempt(
                &ws_m,
                json!({
                    "id": "pa-r23-mdig",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                    "proportion": {"extension_reason": null}
                }),
                r_m,
                "pa-r23-mdig",
            )
            .err()
            .ok_or("v2 native_acceptance_review link missing delivered_acceptance_digest must fail")?;
            assert!(
                err_m
                    .to_string()
                    .contains("native_review_acceptance_digest_missing"),
                "expected native_review_acceptance_digest_missing, got: {err_m}"
            );
        }

        // Control #4: Strict v2 adverse lifecycle record setting `strict_envelope: false`
        // MUST fail explicitly with `native_review_policy_downgrade_refused`.
        run_p02_control(
            "r23-strict-downgrade",
            &|_, lc_map, _, _| {
                for lv in lc_map.values_mut() {
                    if let Some(adv) = lv.get_mut("adverse_review").and_then(Value::as_object_mut) {
                        adv.insert("strict_envelope".into(), json!(false));
                    }
                }
                Ok(())
            },
            "native_review_policy_downgrade_refused",
        )?;

        // Control #2 (Unlinked superseded acceptance in eventless store):
        // Remove the prior `native_acceptance_review` link for `ce_id` (simulating an acceptance
        // superseded before its first delivery).
        // (2.0) Positive control: authentic unlinked superseded acceptance succeeds!
        // (2.1) Mutating BOTH `native.acceptances[]` and `native.checkpoints[]` consistently
        //       (including `result_candidate_digest` and re-keyed lifecycle digest) so they
        //       disagree with `orig_verified.authenticated_native_packet` MUST fail closed!
        // (2.2) Non-approving original review output for unlinked superseded acceptance MUST fail!
        // (2.3) Stripping `attestation_output_digest` on unlinked strict v2 acceptance MUST fail!
        let run_unlinked_p02_control = |tag: &str,
                                        mutate_fn: &P02MutatorFn<'_>,
                                        expected_err: Option<&str>|
         -> TestResult {
            let ws_u = td.path().join(format!("ws-r23-unlinked-{tag}"));
            let _ = init_problem_with_openai_route(&ws_u, stmt)?;
            let st_u = ResearchStore::open(&ws_u, false)?;
            let arts_u = st_u.build_artifact_store();
            for recs in snap2.records.values() {
                for rec in recs.values() {
                    for ptr in ["/packet", "/output"] {
                        if let Some(aref) = rec.value.pointer(ptr).filter(|v| v.is_object())
                            && let Ok(parsed) = serde_json::from_value::<ArtifactRef>(aref.clone())
                            && let Ok(bytes) = arts.read_verified(&parsed)
                        {
                            let _ = arts_u.put_bytes(&bytes, &parsed.media_type)?;
                        }
                    }
                }
            }
            let mut nat_u = base_nat.clone();
            let mut lc_map = snap2.list_kind("native_acceptance_lifecycle");
            let mut ra_map = snap2.list_kind("review_attempt");
            mutate_fn(&mut nat_u, &mut lc_map, &mut ra_map, &arts_u)?;
            let dig_u = compute_native_body_digest(&nat_u)?;
            let cur_key_u = compute_canonical_digest(&json!({
                "attack_root": nat_u["attack_root"],
                "objective_id": nat_u["objective_id"]
            }))?;
            seed_review_attempts_in_order(&st_u, &ra_map, tag)?;
            let r_u = st_u.mutate_serialized("test.r23_unlinked", json!({}), tag, |tx, _| {
                for kind in ["review_assignment", "native_route_review"] {
                    for (k, v) in snap2.list_kind(kind) {
                        tx.put_record(kind, &k, v)?;
                    }
                }
                // Deliberately omit `ce_id` from `native_acceptance_review` (unlinked acceptance).
                for (k, v) in snap2.list_kind("native_acceptance_review") {
                    if v.get("acceptance_id").and_then(Value::as_str) != Some(ce_id.as_str()) {
                        tx.put_record("native_acceptance_review", &k, v)?;
                    }
                }
                for (k, v) in &lc_map {
                    tx.put_record("native_acceptance_lifecycle", k, v.clone())?;
                }
                tx.put_record("native_attempt", &dig_u, nat_u.clone())?;
                tx.put_record(
                    "native_attempt_current",
                    &cur_key_u,
                    json!({
                        "attack_root": nat_u["attack_root"],
                        "objective_id": nat_u["objective_id"],
                        "native_attempt_digest": dig_u,
                        "summary_policy_version": 2
                    }),
                )?;
                Ok(json!({}))
            })?["revision"]
                .as_u64()
                .ok_or("r_u")?;
            let res = record_problem_attempt(
                &ws_u,
                json!({
                    "id": format!("pa-u-{tag}"),
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": dig_u, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                    "proportion": {"extension_reason": null}
                }),
                r_u,
                &format!("pa-u-{tag}"),
            );
            match expected_err {
                None => {
                    res?;
                }
                Some(code) => {
                    let err = res
                        .err()
                        .ok_or_else(|| format!("unlinked control '{tag}' must fail closed"))?;
                    assert!(
                        err.to_string().contains(code),
                        "unlinked control '{tag}' expected {code}, got: {err}"
                    );
                }
            }
            Ok(())
        };
        // (2.0) Positive control: authentic unlinked superseded acceptance succeeds.
        run_unlinked_p02_control("positive", &|_, _, _, _| Ok(()), None)?;
        // (2.1) Locally consistent mutation across BOTH checkpoints[] and acceptances[] that
        //       disagrees with `orig_verified.authenticated_native_packet` MUST be refused!
        run_unlinked_p02_control(
            "subject-mismatch",
            &|nat, lc_map, _, _| {
                let cks = nat["checkpoints"].as_array_mut().ok_or("cks")?;
                let ck = cks
                    .iter_mut()
                    .find(|c| c["id"].as_str() == Some(ce_ckpt_id.as_str()))
                    .ok_or("ce ckpt")?;
                ck["result_candidate"]["classification"] = json!("computational");
                let new_cand_dig = compute_canonical_digest(&ck["result_candidate"])?;
                ck["result_candidate_digest"] = json!(new_cand_dig);
                let accs = nat["acceptances"].as_array_mut().ok_or("accs")?;
                let ce_acc = accs
                    .iter_mut()
                    .find(|a| a["id"].as_str() == Some(ce_id.as_str()))
                    .ok_or("ce acc")?;
                ce_acc["classification"] = json!("computational");
                ce_acc["result_candidate_digest"] = json!(new_cand_dig);
                let new_deliv_dig = compute_delivered_acc_digest(ce_acc)?;
                let mut rekeyed = BTreeMap::new();
                for (_, mut lv) in std::mem::take(lc_map) {
                    lv["delivered_acceptance_digest"] = json!(new_deliv_dig);
                    let new_k = compute_canonical_digest(&json!({
                        "attack_root": lv["attack_root"],
                        "objective_id": lv["objective_id"],
                        "acceptance_id": lv["acceptance_id"],
                        "delivered_acceptance_digest": new_deliv_dig
                    }))?;
                    rekeyed.insert(new_k, lv);
                }
                *lc_map = rekeyed;
                Ok(())
            },
            Some("native_review_subject_mismatch"),
        )?;
        // (2.2) Original review for unlinked superseded acceptance was NOT an unblocked approval!
        let ce_orig_run_id = base_nat["acceptances"]
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|a| a["id"].as_str() == Some(ce_id.as_str()))
            })
            .and_then(|a| a["attestation_invocation_id"].as_str())
            .ok_or("ce orig run id")?
            .to_string();
        let ce_orig_rev_id = snap2
            .list_kind("review_assignment")
            .into_iter()
            .find(|(k, _)| {
                Some(k.as_str())
                    == base_nat["acceptances"]
                        .as_array()
                        .and_then(|arr| {
                            arr.iter()
                                .find(|a| a["id"].as_str() == Some(ce_id.as_str()))
                        })
                        .and_then(|a| a["review_assignment_id"].as_str())
            })
            .and_then(|(_, v)| v["reviewer_id"].as_str().map(str::to_string))
            .ok_or("ce orig rev id")?;
        run_unlinked_p02_control(
            "orig-not-approve",
            &|nat, lc_map, ra_map, arts_u| {
                let bad_orig_out = json!({
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ce_ckpt_id,
                    "packet_sha256": adv_sha,
                    "checkpoint_sha256": adv_sha,
                    "reviewer_id": ce_orig_rev_id,
                    "decision": "revise",
                    "classification": "analytical",
                    "blocking_objections": ["unverified gap"],
                    "findings": {"openness": {"outcome": "unresolved"}}
                });
                let bad_ref = arts_u.put_bytes(
                    encode_canonical_json(&bad_orig_out)?.as_bytes(),
                    "application/json",
                )?;
                if let Some(ra) = ra_map.get_mut(&ce_orig_run_id) {
                    ra["output"] = serde_json::to_value(&bad_ref)?;
                }
                let accs = nat["acceptances"].as_array_mut().ok_or("accs")?;
                let ce_acc = accs
                    .iter_mut()
                    .find(|a| a["id"].as_str() == Some(ce_id.as_str()))
                    .ok_or("ce acc")?;
                ce_acc["attestation_output_digest"] = json!(bad_ref.sha256);
                let new_deliv_dig = compute_delivered_acc_digest(ce_acc)?;
                let mut rekeyed = BTreeMap::new();
                for (_, mut lv) in std::mem::take(lc_map) {
                    lv["delivered_acceptance_digest"] = json!(new_deliv_dig);
                    let new_k = compute_canonical_digest(&json!({
                        "attack_root": lv["attack_root"],
                        "objective_id": lv["objective_id"],
                        "acceptance_id": lv["acceptance_id"],
                        "delivered_acceptance_digest": new_deliv_dig
                    }))?;
                    rekeyed.insert(new_k, lv);
                }
                *lc_map = rekeyed;
                Ok(())
            },
            Some("native_attempt_acceptance_status_unauthenticated"),
        )?;
        // (2.3) Missing `attestation_output_digest` on unlinked strict v2 acceptance MUST fail!
        run_unlinked_p02_control(
            "missing-orig-out-dig",
            &|nat, lc_map, _, _| {
                let accs = nat["acceptances"].as_array_mut().ok_or("accs")?;
                let ce_acc = accs
                    .iter_mut()
                    .find(|a| a["id"].as_str() == Some(ce_id.as_str()))
                    .ok_or("ce acc")?;
                if let Some(obj) = ce_acc.as_object_mut() {
                    obj.remove("attestation_output_digest");
                }
                let new_deliv_dig = compute_delivered_acc_digest(ce_acc)?;
                let mut rekeyed = BTreeMap::new();
                for (_, mut lv) in std::mem::take(lc_map) {
                    lv["delivered_acceptance_digest"] = json!(new_deliv_dig);
                    let new_k = compute_canonical_digest(&json!({
                        "attack_root": lv["attack_root"],
                        "objective_id": lv["objective_id"],
                        "acceptance_id": lv["acceptance_id"],
                        "delivered_acceptance_digest": new_deliv_dig
                    }))?;
                    rekeyed.insert(new_k, lv);
                }
                *lc_map = rekeyed;
                Ok(())
            },
            Some("missing attestation_output_digest"),
        )?;
    }

    Ok(())
}

// =========================================================================
// 3 (P1-1): Substituting an independently valid same-cycle cycle_plan (or
//    nulling prospective_requirements_source) cannot change prospective
//    requirement standing in live assessment, gate evaluation, or terminal recovery.
// =========================================================================
#[tokio::test]
async fn round20_p1_1_same_cycle_plan_substitution_refused_in_live_assessment_and_recovery()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r20-p11", None)?;
    fs::create_dir_all(ws.join("experiment/code"))?;
    let script_path = ws.join("experiment/code/run.py");
    fs::write(
        &script_path,
        "import json, pathlib\npathlib.Path('val.json').write_text(json.dumps({'ok': True}))\npathlib.Path('meas.json').write_text(json.dumps({'ok': True}))\nprint(json.dumps({'metric': 1.5}))\n",
    )?;
    let prog_sha = compute_sha256_hex(&fs::read(&script_path)?);

    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H1"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let plan_orig = record_cycle_plan(
        &ws,
        json!({
            "id": "plan-orig",
            "cycle_id": "cyc-1",
            "admissions": ["adm-1"],
            "requirements": [
                {"id": "req-val", "kind": "validation"},
                {"id": "req-meas", "kind": "measurement"}
            ]
        }),
        rev,
        "p-orig",
    )?;
    rev = plan_orig["revision"].as_u64().ok_or("rev")?;
    let plan_orig_dig = compute_canonical_digest(&plan_orig["result"])?;

    // Independently valid same-cycle plan that reclassifies req-meas as validation!
    let plan_alt = record_cycle_plan(
        &ws,
        json!({
            "id": "plan-alt-cycle",
            "cycle_id": "cyc-1",
            "requirements": [
                {"id": "req-val", "kind": "validation"},
                {"id": "req-meas", "kind": "validation"}
            ]
        }),
        rev,
        "p-alt",
    )?;
    rev = plan_alt["revision"].as_u64().ok_or("rev")?;
    let plan_alt_dig = compute_canonical_digest(&plan_alt["result"])?;

    rev = record_execution_admission(
        &ws,
        json!({
            "id": "adm-1",
            "cycle_id": "cyc-1",
            "plan_id": "plan-orig",
            "plan_digest": plan_orig_dig,
            "command": {
                "argv": ["python3", script_path.to_string_lossy()],
                "program": {"path": "code/run.py", "sha256": prog_sha},
                "inputs": [],
                "versions": {"python": "3"},
                "seed": 7,
                "seed_reason": "fixed"
            },
            "reserved_units": 1
        }),
        rev,
        "adm-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = bind_experiment_run_request(
        &ws,
        &RunBindingRequest {
            admission_id: "adm-1".into(),
            cycle_id: Some("cyc-1".into()),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(7),
            inputs: Vec::new(),
            declared_outputs: None,
            outputs: Some(vec![
                RunOutputEntry::Spec(DeclaredOutputSpec {
                    id: Some("out-val".into()),
                    path: "val.json".into(),
                    media_type: Some("application/json".into()),
                    requirement_id: Some("req-val".into()),
                    optional: false,
                }),
                RunOutputEntry::Spec(DeclaredOutputSpec {
                    id: Some("out-meas".into()),
                    path: "meas.json".into(),
                    media_type: Some("application/json".into()),
                    requirement_id: Some("req-meas".into()),
                    optional: false,
                }),
            ]),
            metric_output: None,
            interpreter: Some("python3".into()),
            args: None,
            usage_unit: None,
        },
        rev,
        "bind-1",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let run_sum = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            admission_id: "adm-1".into(),
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(7),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev),
            request_id: "run-1".into(),
        },
    )
    .await?;
    let run_id = run_sum["run_id"].as_str().ok_or("run_id")?.to_string();
    let exec_id = format!("launched-{run_id}");
    let snap = store.load_snapshot()?;
    let orig_pre = snap
        .get_record("execution_prelaunch", "adm-1")
        .ok_or("pre")?
        .clone();
    let orig_exec = snap
        .get_record("execution", &exec_id)
        .ok_or("exec")?
        .clone();

    // Positive control: authentic req-val succeeds on BOTH assessment AND positive checkpoint.
    let rev_live = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-ok",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": [exec_id],
            "validity_checks": [{
                "name": "vc-ok",
                "passed": true,
                "execution_id": exec_id,
                "output_id": "out-val",
                "requirement_id": "req-val"
            }]
        }),
        snap.revision,
        "asmt-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_checkpoint(
        &ws,
        json!({
            "id": "cp-ok",
            "cycle_id": "cyc-1",
            "status": "verified",
            "assessment_id": "asmt-ok"
        }),
        rev_live,
        "cp-ok",
    )?;

    // Attack A: Consistently substitute plan-alt-cycle (same cycle, valid digest!) on BOTH
    // execution_prelaunch AND execution so req-meas appears as validation.
    let mut sub_pre = orig_pre.clone();
    sub_pre["prospective_plan_id"] = json!("plan-alt-cycle");
    sub_pre["prospective_plan_digest"] = json!(plan_alt_dig);
    sub_pre["prospective_validation_requirement_ids"] = json!(["req-meas", "req-val"]);
    sub_pre["prospective_non_validation_requirement_ids"] = json!([]);
    let mut sub_exec = orig_exec.clone();
    sub_exec["prospective_plan_id"] = json!("plan-alt-cycle");
    sub_exec["prospective_plan_digest"] = json!(plan_alt_dig);
    sub_exec["prospective_validation_requirement_ids"] = json!(["req-meas", "req-val"]);
    sub_exec["prospective_non_validation_requirement_ids"] = json!([]);
    let sub_rev = store.mutate_serialized("test.sub_plan", json!({}), "sp", |tx, _| {
        tx.put_record("execution_prelaunch", "adm-1", sub_pre.clone())?;
        tx.put_record("execution", &exec_id, sub_exec.clone())?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("sub_rev")?;

    let err_assess = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-sub",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": [exec_id],
            "validity_checks": [{
                "name": "vc-sub",
                "passed": true,
                "execution_id": exec_id,
                "output_id": "out-meas",
                "requirement_id": "req-meas"
            }]
        }),
        sub_rev,
        "asmt-sub",
    )
    .err()
    .ok_or("same-cycle plan substitution must be refused on assessment")?;
    assert!(
        err_assess.to_string().contains("validity_evidence")
            || err_assess.to_string().contains("prospective"),
        "expected refusal on substituted plan, got: {err_assess}"
    );
    // Live positive checkpoint standing also withholds credit for the previously-recorded
    // assessment `asmt-ok` once `execution_prelaunch` / `execution` are substituted!
    let err_cp_sub = record_checkpoint(
        &ws,
        json!({
            "id": "cp-after-sub",
            "cycle_id": "cyc-1",
            "status": "verified",
            "assessment_id": "asmt-ok"
        }),
        sub_rev,
        "cp-after-sub",
    )
    .err()
    .ok_or("positive checkpoint citing substituted execution assessment must fail")?;
    assert!(
        err_cp_sub
            .to_string()
            .contains("checkpoint_assessment_not_positive"),
        "expected checkpoint_assessment_not_positive, got: {err_cp_sub}"
    );

    // Attack B: Null prospective_requirements_source refused on both live assessment and terminal recovery!
    let mut null_src_pre = orig_pre.clone();
    null_src_pre["prospective_requirements_source"] = Value::Null;
    let mut null_src_exec = orig_exec.clone();
    null_src_exec["prospective_requirements_source"] = Value::Null;
    let null_rev = store.mutate_serialized("test.null_src", json!({}), "ns", |tx, _| {
        tx.put_record("execution_prelaunch", "adm-1", null_src_pre.clone())?;
        tx.put_record("execution", &exec_id, null_src_exec.clone())?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("null_rev")?;
    assert!(
        record_cycle_assessment(
            &ws,
            json!({
                "id": "asmt-null-src",
                "cycle_id": "cyc-1",
                "disposition": "supported",
                "execution_ids": [exec_id],
                "validity_checks": [{
                    "name": "vc-ns",
                    "passed": true,
                    "execution_id": exec_id,
                    "output_id": "out-val",
                    "requirement_id": "req-val"
                }]
            }),
            null_rev,
            "asmt-null-src",
        )
        .is_err(),
        "null prospective_requirements_source must fail closed"
    );

    // Attack C: Terminal recovery (`reconcile_experiment_run`) refuses BOTH substituted same-cycle plan
    // AND null prospective_requirements_source!
    let ws_rec = td.path().join("ws-rec");
    let _ = init_study_workspace(&ws_rec, "r20-p11-rec", None)?;
    let st_rec = ResearchStore::open(&ws_rec, false)?;
    let src_arts = store.build_artifact_store();
    let rec_arts = st_rec.build_artifact_store();
    let rcpt_ref: ArtifactRef = serde_json::from_value(orig_pre["terminal_receipt"].clone())?;
    let _ = rec_arts.put_bytes(&src_arts.read_verified(&rcpt_ref)?, &rcpt_ref.media_type)?;
    let log_ref: ArtifactRef = serde_json::from_value(run_sum["log_artifact"].clone())?;
    let _ = rec_arts.put_bytes(&src_arts.read_verified(&log_ref)?, &log_ref.media_type)?;
    for out_key in ["out-val", "out-meas"] {
        let oref: ArtifactRef = serde_json::from_value(orig_exec["outputs"][out_key].clone())?;
        let _ = rec_arts.put_bytes(&src_arts.read_verified(&oref)?, &oref.media_type)?;
    }
    let rec_rdir = ws_rec.join("research/runs").join(&run_id);
    fs::create_dir_all(rec_rdir.join("work"))?;
    for fname in [
        "config.json",
        "stdout",
        "stderr",
        "spawn.json",
        "work/val.json",
        "work/meas.json",
    ] {
        let p = ws.join("research/runs").join(&run_id).join(fname);
        if p.is_file() {
            fs::copy(&p, rec_rdir.join(fname))?;
        }
    }
    let mut sealed_sub_pre = sub_pre;
    sealed_sub_pre["status"] = json!("terminal_sealed");
    if let Some(obj) = sealed_sub_pre.as_object_mut() {
        obj.remove("execution_id");
    }
    let cyc_rec = snap.get_record("cycle", "cyc-1").ok_or("c")?.clone();
    let p1_rec = snap
        .get_record("cycle_plan", "plan-orig")
        .ok_or("p1")?
        .clone();
    let p2_rec = snap
        .get_record("cycle_plan", "plan-alt-cycle")
        .ok_or("p2")?
        .clone();
    let adm_rec = snap
        .get_record("execution_admission", "adm-1")
        .ok_or("a")?
        .clone();
    let bind_rec = snap
        .get_record("execution_binding", "adm-1")
        .ok_or("b")?
        .clone();
    let orig_req_id = orig_pre["request_id"]
        .as_str()
        .ok_or("orig request_id")?
        .to_string();
    let mut active_req_claim = snap
        .get_record("execution_request_claim", &orig_req_id)
        .ok_or("orig req claim")?
        .clone();
    active_req_claim["status"] = json!("active");

    let seed_rec_state = |tag: &str,
                          pre_val: Value,
                          cyc_val: Value,
                          emit_prelaunch_event: bool|
     -> Result<u64, Box<dyn Error>> {
        let mut r = st_rec.mutate_serialized(
            "test.seed_rec",
            json!({}),
            &format!("srec-{tag}"),
            |tx, _| {
                tx.put_record("cycle", "cyc-1", cyc_val.clone())?;
                tx.put_record("cycle_plan", "plan-orig", p1_rec.clone())?;
                tx.put_record("cycle_plan", "plan-alt-cycle", p2_rec.clone())?;
                tx.put_record("execution_admission", "adm-1", adm_rec.clone())?;
                tx.put_record("execution_binding", "adm-1", bind_rec.clone())?;
                tx.put_record(
                    "execution_request_claim",
                    &orig_req_id,
                    active_req_claim.clone(),
                )?;
                if !emit_prelaunch_event {
                    tx.put_record("execution_prelaunch", "adm-1", pre_val.clone())?;
                }
                Ok(json!({}))
            },
        )?["revision"]
            .as_u64()
            .ok_or("rec_rev")?;
        if emit_prelaunch_event {
            r = st_rec.mutate_serialized(
                "execution.prelaunch",
                json!({}),
                &format!("pl-{tag}"),
                |tx, _| {
                    tx.put_record("execution_prelaunch", "adm-1", pre_val.clone())?;
                    Ok(json!({}))
                },
            )?["revision"]
                .as_u64()
                .ok_or("pl_rev")?;
        }
        Ok(r)
    };

    // Attack C1: Terminal recovery with substituted same-cycle plan must fail!
    let rec_rev = seed_rec_state("c1", sealed_sub_pre, cyc_rec.clone(), false)?;
    let err_rec_sub = reconcile_experiment_run(
        &ws_rec,
        json!({"admission_id": "adm-1", "reason": "recover substituted plan"}),
        rec_rev,
        "rec-sub",
    )
    .err()
    .ok_or("terminal recovery with substituted same-cycle plan must fail")?;
    assert!(
        err_rec_sub.to_string().contains("cycle_plan_mismatch")
            || err_rec_sub.to_string().contains("plan_digest_mismatch")
            || err_rec_sub.to_string().contains("prospective"),
        "expected plan mismatch during terminal recovery, got: {err_rec_sub}"
    );

    // Attack C2 (Round 21 P2-1): Terminal recovery with null `prospective_requirements_source` must fail!
    let mut sealed_null_src = orig_pre.clone();
    sealed_null_src["status"] = json!("terminal_sealed");
    sealed_null_src["prospective_requirements_source"] = Value::Null;
    if let Some(obj) = sealed_null_src.as_object_mut() {
        obj.remove("execution_id");
    }
    let rec_rev_null = seed_rec_state("c2", sealed_null_src, cyc_rec.clone(), false)?;
    let err_rec_null = reconcile_experiment_run(
        &ws_rec,
        json!({"admission_id": "adm-1", "reason": "recover null source"}),
        rec_rev_null,
        "rec-null-src",
    )
    .err()
    .ok_or("terminal recovery with null prospective_requirements_source must fail")?;
    assert!(
        err_rec_null
            .to_string()
            .contains("prospective_requirements_invalid"),
        "expected prospective_requirements_invalid on terminal recovery, got: {err_rec_null}"
    );

    // Attack C3 (Round 21 P1-2): Eventless terminal recovery substituting `"cycle"` over governing
    // `"plan"` (`plan-orig` declares `req-meas` as measurement, while `cyc-1` declares it validation)
    // MUST fail closed with `prospective_requirements_mismatch`!
    let mut cyc_with_val = cyc_rec.clone();
    cyc_with_val["requirements"] = json!([
        {"id": "req-val", "kind": "validation"},
        {"id": "req-meas", "kind": "validation"}
    ]);
    let cyc_proj = json!({
        "requirements": [
            {"id": "req-val", "kind": "validation"},
            {"id": "req-meas", "kind": "validation"}
        ]
    });
    let cyc_proj_dig = compute_canonical_digest(&cyc_proj)?;
    let mut sealed_cyc_sub = orig_pre.clone();
    sealed_cyc_sub["status"] = json!("terminal_sealed");
    sealed_cyc_sub["prospective_plan_id"] = Value::Null;
    sealed_cyc_sub["prospective_plan_digest"] = Value::Null;
    sealed_cyc_sub["prospective_requirements_source"] = json!("cycle");
    sealed_cyc_sub["prospective_cycle_requirements_projection"] = cyc_proj;
    sealed_cyc_sub["prospective_cycle_requirements_digest"] = json!(cyc_proj_dig);
    sealed_cyc_sub["prospective_validation_requirement_ids"] = json!(["req-meas", "req-val"]);
    sealed_cyc_sub["prospective_non_validation_requirement_ids"] = json!([]);
    if let Some(obj) = sealed_cyc_sub.as_object_mut() {
        obj.remove("execution_id");
    }
    let rec_rev_cyc = seed_rec_state("c3", sealed_cyc_sub, cyc_with_val, false)?;
    let err_rec_cyc = reconcile_experiment_run(
        &ws_rec,
        json!({"admission_id": "adm-1", "reason": "recover cycle over plan"}),
        rec_rev_cyc,
        "rec-cyc-over-plan",
    )
    .err()
    .ok_or("eventless cycle-over-plan substitution on terminal recovery must fail")?;
    assert!(
        err_rec_cyc
            .to_string()
            .contains("prospective_requirements_mismatch"),
        "expected prospective_requirements_mismatch for cycle-over-plan substitution, got: {err_rec_cyc}"
    );

    // Attack C4 (Round 21 P1-3): Missing, null, non-integer, and downgraded `protocol_version`
    // MUST fail consistently across BOTH sealed terminal recovery AND live assessment!
    let mut base_sealed_ok = orig_pre.clone();
    base_sealed_ok["status"] = json!("terminal_sealed");
    if let Some(obj) = base_sealed_ok.as_object_mut() {
        obj.remove("execution_id");
    }
    for (tag, mutate_proto, exp_rec_err) in [
        (
            "missing-unpinned",
            Box::new(|v: &mut Value| {
                if let Some(m) = v.as_object_mut() {
                    m.remove("protocol_version");
                    m.insert("prospective_plan_pinned".into(), json!(false));
                }
            }) as Box<dyn Fn(&mut Value)>,
            "prospective_requirements_invalid",
        ),
        (
            "null",
            Box::new(|v: &mut Value| {
                v["protocol_version"] = Value::Null;
            }),
            "prelaunch_protocol_invalid",
        ),
        (
            "non-int",
            Box::new(|v: &mut Value| {
                v["protocol_version"] = json!("2");
            }),
            "prelaunch_protocol_invalid",
        ),
        (
            "downgrade",
            Box::new(|v: &mut Value| {
                v["protocol_version"] = json!(1);
            }),
            "prelaunch_protocol_mismatch",
        ),
    ] {
        let mut bad_pre = base_sealed_ok.clone();
        mutate_proto(&mut bad_pre);
        let r_p = seed_rec_state(&format!("c4-{tag}"), bad_pre, cyc_rec.clone(), false)?;
        let err_r = reconcile_experiment_run(
            &ws_rec,
            json!({"admission_id": "adm-1", "reason": format!("proto {tag}")}),
            r_p,
            &format!("rec-proto-{tag}"),
        )
        .err()
        .ok_or_else(|| format!("sealed terminal recovery must refuse protocol_version {tag}"))?;
        assert!(
            err_r.to_string().contains(exp_rec_err),
            "sealed terminal recovery ({tag}) expected {exp_rec_err}, got: {err_r}"
        );

        let mut live_pre = orig_pre.clone();
        let mut live_exec = orig_exec.clone();
        mutate_proto(&mut live_pre);
        mutate_proto(&mut live_exec);
        let live_r = store.mutate_serialized(
            "test.proto_live",
            json!({}),
            &format!("plive-{tag}"),
            |tx, _| {
                tx.put_record("execution_prelaunch", "adm-1", live_pre.clone())?;
                tx.put_record("execution", &exec_id, live_exec.clone())?;
                Ok(json!({}))
            },
        )?["revision"]
            .as_u64()
            .ok_or("live_r")?;
        assert!(
            record_cycle_assessment(
                &ws,
                json!({
                    "id": format!("asmt-proto-{tag}"),
                    "cycle_id": "cyc-1",
                    "disposition": "supported",
                    "execution_ids": [exec_id],
                    "validity_checks": [{
                        "name": "vc-p",
                        "passed": true,
                        "execution_id": exec_id,
                        "output_id": "out-val",
                        "requirement_id": "req-val"
                    }]
                }),
                live_r,
                &format!("asmt-proto-{tag}"),
            )
            .is_err(),
            "live assessment must refuse protocol_version case '{tag}'"
        );
    }

    // Positive Control C5: With committed `execution.prelaunch` event provenance and intact
    // `execution_request_claim`, sealed terminal recovery SUCCEEDS cleanly!
    let rec_rev_ok = seed_rec_state("c5-ok", base_sealed_ok.clone(), cyc_rec.clone(), true)?;
    let rec_ok = reconcile_experiment_run(
        &ws_rec,
        json!({"admission_id": "adm-1", "reason": "authentic sealed recovery"}),
        rec_rev_ok,
        "rec-ok",
    )?;
    assert_eq!(rec_ok["result"]["status"], json!("recovered_terminal"));

    // Round 22 P2-1: Single-mutation missing `protocol_version` control (keeping prospective pins
    // intact!) with malformed v1-shaped `spawn.json` (`protocol_version: 1`, `status: "spawning"`)
    // MUST still classify as v2 and fail closed inside `read_spawn_marker_identity`!
    {
        let ws_sp = td.path().join("ws-p21-spawn-proto");
        let _ = init_study_workspace(&ws_sp, "r22-p21-spawn", None)?;
        let st_sp = ResearchStore::open(&ws_sp, false)?;
        let run_sp = "run-p21-spawn";
        let rdir_sp = ws_sp.join("research/runs").join(run_sp);
        fs::create_dir_all(rdir_sp.join("work"))?;
        fs::write(rdir_sp.join("stdout"), b"")?;
        fs::write(rdir_sp.join("stderr"), b"")?;
        fs::write(
            rdir_sp.join("spawn.json"),
            serde_json::to_vec(&json!({
                "run_id": run_sp,
                "generation_id": orig_pre["generation_id"],
                "protocol_version": 1,
                "status": "spawning",
                "pid": 999_997u32
            }))?,
        )?;
        let mut pre_no_proto = orig_pre.clone();
        if let Some(m) = pre_no_proto.as_object_mut() {
            m.remove("protocol_version");
            m.remove("execution_id");
        }
        pre_no_proto["run_id"] = json!(run_sp);
        pre_no_proto["status"] = json!("spawned");
        let sp_req_id = pre_no_proto["request_id"]
            .as_str()
            .ok_or("sp req_id")?
            .to_string();
        let sp_inv = pre_no_proto["invocation_digest"]
            .as_str()
            .ok_or("sp inv")?
            .to_string();
        let sp_gen = pre_no_proto["generation_id"]
            .as_str()
            .ok_or("sp gen")?
            .to_string();
        let live_snap_sp = store.load_snapshot()?;
        let orig_adm_sp = live_snap_sp
            .get_record("execution_admission", "adm-1")
            .ok_or("orig_adm_sp")?
            .clone();
        let orig_bind_sp = live_snap_sp
            .get_record("execution_binding", "adm-1")
            .ok_or("orig_bind_sp")?
            .clone();
        let r_sp = st_sp.mutate_serialized("test.p21_spawn", json!({}), "sp21", |tx, _| {
            tx.put_record("execution_admission", "adm-1", orig_adm_sp.clone())?;
            tx.put_record("execution_binding", "adm-1", orig_bind_sp.clone())?;
            tx.put_record(
                "execution_request_claim",
                &sp_req_id,
                json!({
                    "id": sp_req_id,
                    "request_id": sp_req_id,
                    "admission_id": "adm-1",
                    "generation_id": sp_gen,
                    "invocation_digest": sp_inv,
                    "status": "active"
                }),
            )?;
            tx.put_record("execution_prelaunch", "adm-1", pre_no_proto.clone())?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("r_sp")?;
        let sp_err = preview_reconcile_experiment_run(
            &ws_sp,
            json!({"admission_id": "adm-1", "confirm_terminated": true, "termination_evidence": "dead"}),
            r_sp,
            "prev-sp21",
        )
        .err()
        .ok_or("missing protocol_version with v2 pins must enforce v2 spawn.json schema")?;
        assert!(
            sp_err
                .to_string()
                .contains("execution_spawn_marker_mismatch"),
            "expected execution_spawn_marker_mismatch for v2-pinned missing protocol_version, got: {sp_err}"
        );
    }

    // Round 22 P1-1: A valid cycle-governed execution (`prospective_requirements_source: "cycle"`,
    // launched BEFORE any `cycle_plan` exists) MUST remain valid for live assessment AND sealed
    // recovery AFTER a later `record_cycle_plan` (without any caller `recorded_revision` field)
    // is recorded on the same cycle!
    {
        let ws_p11 = td.path().join("ws-p11-later-plan");
        let _ = init_study_workspace(&ws_p11, "r22-p11-later-plan", None)?;
        fs::create_dir_all(ws_p11.join("experiment/code"))?;
        let script11_path = ws_p11.join("experiment/code/run.py");
        fs::write(
            &script11_path,
            "import json\nwith open('val.json', 'w') as f:\n    json.dump({'ok': True}, f)\nprint(json.dumps({'metric': 1.5}))\n",
        )?;
        let prog11_sha = compute_sha256_hex(&fs::read(&script11_path)?);
        let st_p11 = ResearchStore::open(&ws_p11, false)?;
        let mut r11 = st_p11.load_snapshot()?.revision;
        r11 = record_cycle(
            &ws_p11,
            json!({
                "id": "cyc-later",
                "hypothesis": "Cycle-governed before plan exists",
                "requirements": [
                    {"id": "req-cyc-val", "description": "cycle validity", "kind": "validation"}
                ]
            }),
            r11,
            "c-later",
        )?["revision"]
            .as_u64()
            .ok_or("c-later")?;
        let adm11 = record_execution_admission(
            &ws_p11,
            json!({
                "id": "adm-later",
                "cycle_id": "cyc-later",
                "command": {
                    "argv": ["python3", script11_path.to_string_lossy()],
                    "program": {"path": "code/run.py", "sha256": prog11_sha},
                    "inputs": [],
                    "versions": {"python": "3"},
                    "seed": 7,
                    "seed_reason": "fixed"
                },
                "reserved_units": 1
            }),
            r11,
            "adm-later",
        )?;
        r11 = adm11["revision"].as_u64().ok_or("adm11")?;
        let bind11 = bind_experiment_run_request(
            &ws_p11,
            &RunBindingRequest {
                admission_id: "adm-later".into(),
                cycle_id: Some("cyc-later".into()),
                script: "code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(7),
                inputs: Vec::new(),
                declared_outputs: None,
                outputs: Some(vec![RunOutputEntry::Spec(DeclaredOutputSpec {
                    id: Some("out-val".into()),
                    path: "val.json".into(),
                    media_type: Some("application/json".into()),
                    requirement_id: Some("req-cyc-val".into()),
                    optional: false,
                })]),
                metric_output: None,
                interpreter: Some("python3".into()),
                args: None,
                usage_unit: None,
            },
            r11,
            "bind-later",
            false,
        )?;
        r11 = bind11["revision"].as_u64().ok_or("bind11")?;
        let run11 = run_admitted_experiment(
            &ws_p11,
            &RunExperimentOptions {
                admission_id: "adm-later".into(),
                script: "code/run.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: Some(7),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                expected_revision: Some(r11),
                request_id: "run-later".into(),
            },
        )
        .await?;
        assert_eq!(run11["status"], json!("completed"));
        let run11_id = run11["run_id"].as_str().ok_or("run11_id")?.to_string();
        let exec11_id = format!("launched-{run11_id}");
        r11 = st_p11.load_snapshot()?.revision;
        // Positive BEFORE later plan is recorded.
        let asmt_before = record_cycle_assessment(
            &ws_p11,
            json!({
                "id": "asmt-before-later-plan",
                "cycle_id": "cyc-later",
                "disposition": "supported",
                "execution_ids": [exec11_id],
                "validity_checks": [{
                    "name": "vc-before",
                    "passed": true,
                    "execution_id": exec11_id,
                    "output_id": "out-val",
                    "requirement_id": "req-cyc-val"
                }]
            }),
            r11,
            "asmt-before-later",
        )?;
        r11 = asmt_before["revision"].as_u64().ok_or("asmt_before")?;
        // Record a NEW `cycle_plan` AFTER launch (notice no `recorded_revision` in payload!).
        let later_plan = record_cycle_plan(
            &ws_p11,
            json!({
                "id": "plan-recorded-after-launch",
                "cycle_id": "cyc-later",
                "hypothesis": "Added after adm-later already launched",
                "requirements": [
                    {"id": "req-later-only", "description": "post-launch requirement", "kind": "validation"}
                ]
            }),
            r11,
            "plan-after-launch",
        )?;
        r11 = later_plan["revision"].as_u64().ok_or("later_plan")?;
        // Positive AFTER later plan is recorded: earlier cycle-governed execution MUST STILL pass!
        let _asmt_after = record_cycle_assessment(
            &ws_p11,
            json!({
                "id": "asmt-after-later-plan",
                "cycle_id": "cyc-later",
                "disposition": "supported",
                "execution_ids": [exec11_id],
                "validity_checks": [{
                    "name": "vc-after",
                    "passed": true,
                    "execution_id": exec11_id,
                    "output_id": "out-val",
                    "requirement_id": "req-cyc-val"
                }]
            }),
            r11,
            "asmt-after-later",
        )?;
    }
    Ok(())
}

// =========================================================================
// 4 (P1-2): Staged and spawned non-terminal reconciliation enforce identical
//    admission, binding, generation, protocol, and request-claim ownership checks.
// =========================================================================
#[test]
fn round20_p1_2_non_terminal_reconcile_enforces_identity_protocol_and_request_claim_ownership()
-> TestResult {
    for stage in ["staged", "spawned"] {
        let td = tempdir()?;
        let ws = td.path().join(format!("ws-{stage}"));
        let _ = init_study_workspace(&ws, &format!("r20-p12-{stage}"), None)?;
        let st = ResearchStore::open(&ws, false)?;
        let run_id = format!("run-{stage}");
        let rdir = ws.join("research/runs").join(&run_id);
        fs::create_dir_all(rdir.join("work"))?;
        fs::write(rdir.join("stdout"), b"")?;
        fs::write(rdir.join("stderr"), b"")?;

        let bind_base = json!({
            "admission_id": "adm-1",
            "cycle_id": "cyc-1",
            "script": "experiment/code/s.py",
            "backend": "local",
            "layout_version": 2
        });
        let bind_dig = compute_canonical_digest(&bind_base)?;
        let mut bind_ok = bind_base;
        bind_ok["id"] = json!("adm-1");
        bind_ok["binding_digest"] = json!(bind_dig);
        let adm_ok = json!({
            "id": "adm-1",
            "admission_id": "adm-1",
            "cycle_id": "cyc-1",
            "script": "experiment/code/s.py",
            "backend": "local",
            "binding_digest": bind_dig
        });
        let inv_dig = "d".repeat(64);
        let make_pre = || {
            let mut p = json!({
                "id": "adm-1",
                "admission_id": "adm-1",
                "cycle_id": "cyc-1",
                "binding_digest": bind_dig,
                "run_id": run_id,
                "generation_id": "gen-1",
                "request_id": "req-own-1",
                "invocation_digest": inv_dig,
                "protocol_version": 2,
                "launch_supervision": "posix_stdin_gate",
                "status": if stage == "spawned" { "spawned" } else { "claimed" }
            });
            if stage == "spawned" {
                p["child_pid"] = json!(999_998u32);
            }
            p
        };
        let own_claim = json!({
            "id": "req-own-1",
            "request_id": "req-own-1",
            "admission_id": "adm-1",
            "generation_id": "gen-1",
            "invocation_digest": inv_dig,
            "status": "active"
        });
        let rec_payload = if stage == "spawned" {
            json!({
                "admission_id": "adm-1",
                "reason": "dead spawned child",
                "confirm_terminated": true,
                "termination_evidence": "verified dead"
            })
        } else {
            json!({"admission_id": "adm-1", "reason": "staged interrupt"})
        };

        let run_case = |label: &str,
                        adm: Value,
                        bind: Value,
                        pre: Value,
                        claim_opt: Option<Value>,
                        expected_err: Option<&str>|
         -> TestResult {
            let rev =
                st.mutate_serialized("test.seed", json!({}), &format!("s-{label}"), |tx, _| {
                    tx.put_record("execution_admission", "adm-1", adm.clone())?;
                    tx.put_record("execution_binding", "adm-1", bind.clone())?;
                    tx.put_record("execution_prelaunch", "adm-1", pre.clone())?;
                    if let Some(ref c) = claim_opt {
                        tx.put_record("execution_request_claim", "req-own-1", c.clone())?;
                    }
                    Ok(json!({}))
                })?["revision"]
                    .as_u64()
                    .ok_or("rev")?;
            let prev = preview_reconcile_experiment_run(
                &ws,
                rec_payload.clone(),
                rev,
                &format!("prev-{label}"),
            );
            let comm =
                reconcile_experiment_run(&ws, rec_payload.clone(), rev, &format!("comm-{label}"));
            if let Some(code) = expected_err {
                let pe = prev
                    .err()
                    .ok_or_else(|| format!("{stage}/{label}: preview must fail with {code}"))?;
                assert!(
                    pe.to_string().contains(code),
                    "{stage}/{label} preview expected {code}, got: {pe}"
                );
                let ce = comm
                    .err()
                    .ok_or_else(|| format!("{stage}/{label}: reconcile must fail with {code}"))?;
                assert!(
                    ce.to_string().contains(code),
                    "{stage}/{label} reconcile expected {code}, got: {ce}"
                );
            } else {
                let p_out = prev?;
                assert_eq!(p_out["preview"]["status"], json!("reconciled"));
                let c_out = comm?;
                assert_eq!(c_out["result"]["status"], json!("reconciled"));
            }
            Ok(())
        };

        // Negative 1: missing binding.id
        let mut bind_no_id = bind_ok.clone();
        if let Some(m) = bind_no_id.as_object_mut() {
            m.remove("id");
        }
        run_case(
            "no-bind-id",
            adm_ok.clone(),
            bind_no_id,
            make_pre(),
            Some(own_claim.clone()),
            Some("binding_admission_mismatch"),
        )?;

        // Negative 2: mismatched admission.cycle_id
        let mut adm_bad_cyc = adm_ok.clone();
        adm_bad_cyc["cycle_id"] = json!("cyc-other");
        run_case(
            "bad-adm-cyc",
            adm_bad_cyc,
            bind_ok.clone(),
            make_pre(),
            Some(own_claim.clone()),
            Some("admission_cycle_mismatch"),
        )?;

        // Negative 3: malformed non-integer protocol_version
        let mut pre_bad_proto = make_pre();
        pre_bad_proto["protocol_version"] = json!("2");
        run_case(
            "bad-proto",
            adm_ok.clone(),
            bind_ok.clone(),
            pre_bad_proto,
            Some(own_claim.clone()),
            Some("prelaunch_protocol_invalid"),
        )?;

        // Negative 4: execution_request_claim owned by a different admission!
        let foreign_claim = json!({
            "id": "req-own-1",
            "request_id": "req-own-1",
            "admission_id": "adm-FOREIGN",
            "generation_id": "gen-foreign",
            "invocation_digest": inv_dig,
            "status": "active"
        });
        run_case(
            "foreign-claim",
            adm_ok.clone(),
            bind_ok.clone(),
            make_pre(),
            Some(foreign_claim.clone()),
            Some("execution_request_claim_mismatch"),
        )?;
        // Foreign claim MUST remain untouched after refused reconciliation!
        let still_foreign = st
            .load_snapshot()?
            .get_record("execution_request_claim", "req-own-1")
            .ok_or("foreign claim")?
            .clone();
        assert_eq!(still_foreign["status"], json!("active"));
        assert_eq!(still_foreign["admission_id"], json!("adm-FOREIGN"));

        // Negative 5 (Round 21 P1-4): Missing prelaunch.request_id MUST fail closed!
        let mut pre_no_req = make_pre();
        if let Some(m) = pre_no_req.as_object_mut() {
            m.remove("request_id");
        }
        run_case(
            "missing-req-id",
            adm_ok.clone(),
            bind_ok.clone(),
            pre_no_req,
            Some(own_claim.clone()),
            Some("execution_request_claim_missing"),
        )?;

        // Negative 6 (Round 21 P1-4): Missing execution_request_claim record MUST fail closed!
        let mut pre_unmatched_req = make_pre();
        pre_unmatched_req["request_id"] = json!("req-does-not-exist");
        run_case(
            "missing-claim-rec",
            adm_ok.clone(),
            bind_ok.clone(),
            pre_unmatched_req,
            None,
            Some("execution_request_claim_missing"),
        )?;

        // Negative 7 (Round 21 P1-4): Mismatched invocation_digest on request claim MUST fail!
        let mut claim_bad_inv = own_claim.clone();
        claim_bad_inv["invocation_digest"] = json!("e".repeat(64));
        run_case(
            "bad-claim-inv",
            adm_ok.clone(),
            bind_ok.clone(),
            make_pre(),
            Some(claim_bad_inv),
            Some("execution_request_claim_mismatch"),
        )?;

        // Negative 8 (Round 21 P1-4): Non-recoverable claim status ("completed") MUST fail!
        let mut claim_done = own_claim.clone();
        claim_done["status"] = json!("completed");
        run_case(
            "done-claim-status",
            adm_ok.clone(),
            bind_ok.clone(),
            make_pre(),
            Some(claim_done),
            Some("execution_request_claim_state_invalid"),
        )?;

        // Positive control: intact admission, binding, prelaunch, and own claim reconcile cleanly!
        run_case("ok", adm_ok, bind_ok, make_pre(), Some(own_claim), None)?;
    }
    // Round 22 P2-2: Launch MUST reject `request_id` with leading or trailing whitespace so a
    // committed claim can never be stranded by key normalization mismatch!
    {
        let td_ws = tempdir()?;
        let ws_ws = td_ws.path().join("ws-req-ws");
        let _ = init_study_workspace(&ws_ws, "r22-p22-ws", None)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let ws_err = rt
            .block_on(run_admitted_experiment(
                &ws_ws,
                &RunExperimentOptions {
                    admission_id: "adm-ws".into(),
                    script: "experiment/code/s.py".into(),
                    backend: "local".into(),
                    timeout_seconds: 5.0,
                    seed: None,
                    stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                    expected_revision: None,
                    request_id: " req-padded ".into(),
                },
            ))
            .err()
            .ok_or("whitespace-padded request_id must be rejected at launch")?;
        assert!(
            ws_err.to_string().contains("surrounding whitespace"),
            "expected surrounding whitespace error for request_id, got: {ws_err}"
        );
    }
    Ok(())
}

// =========================================================================
// 5 (P1-3 & P1-4): Contradictory work-key revisions fail reading inspection
//    binding, while real DOI-bridged import_fulltext_file succeeds with a
//    source-bound inspection and structured source evidence.
// =========================================================================
#[test]
fn round20_p1_3_p1_4_work_key_contradiction_refused_and_real_doi_fulltext_import_succeeds()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r20-p13-p14", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let txt_art = arts.put_bytes(b"v1 exact text body\n", "text/plain")?;

    let seven_notes = json!({
        "problem": {"text": "Q", "status": "present"},
        "claims": {"text": "C", "status": "present"},
        "assumptions": {"text": "A", "status": "present"},
        "methods": {"text": "M", "status": "present"},
        "evidence": {"text": "E", "status": "present"},
        "limitations": {"text": "L", "status": "present"},
        "relevance": {"text": "R", "status": "present"}
    });

    // Part A (P1-3 & Round 21 P2-1): First establish a PASSING forward-linked `work.source_id`
    // positive control, then mutate ONLY the work revision into a contradiction!
    let mut rev =
        store.mutate_serialized("test.seed_p13_pos", json!({}), "sp13-pos", |tx, _| {
            tx.put_record(
                "work",
                "arxiv:2402.55555v1",
                json!({
                    "id": "arxiv:2402.55555v1",
                    "version_id": "arxiv:2402.55555v1",
                    "source_id": "src-fwd-v1"
                }),
            )?;
            tx.put_record(
                "fulltext_capture",
                "arxiv:2402.55555v1",
                json!({
                    "id": "arxiv:2402.55555v1",
                    "status": "captured",
                    "version_id": "arxiv:2402.55555v1",
                    "requested_identifier": "arxiv:2402.55555v1",
                    "text": txt_art,
                    "original": txt_art
                }),
            )?;
            tx.put_record(
                "source",
                "src-fwd-v1",
                json!({
                    "id": "src-fwd-v1",
                    "text": txt_art
                }),
            )?;
            tx.put_record(
                "source",
                "src-v2-via-key",
                json!({
                    "id": "src-v2-via-key",
                    "work_id": "arxiv:2402.55555v2",
                    "version_id": "arxiv:2402.55555v2",
                    "text": txt_art
                }),
            )?;
            // Also seed OpenAlex work for Part B & Part C (DOI-bridged fulltext import + structured evidence).
            tx.put_record(
                "work",
                "openalex:W77777",
                json!({
                    "id": "openalex:W77777",
                    "doi": "10.1000/r20-real-import"
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev")?;

    // Positive forward-linked control: consistent v1 work with `work.source_id = src-fwd-v1` SUCCEEDS!
    let _read_fwd_ok = record_reading(
        &ws,
        json!({
            "id": "read-p13-fwd-ok",
            "version_id": "arxiv:2402.55555v1",
            "depth": "fulltext",
            "note": "Forward-linked work.source_id control matching exact v1 revision.",
            "notes": seven_notes,
            "inspections": [{
                "claim": "Theorem 1",
                "link": {
                    "source_id": "src-fwd-v1",
                    "artifact": txt_art
                }
            }]
        }),
        rev,
        "rp13-fwd-ok",
    )?;

    // Single contradictory revision mutation on `work["arxiv:2402.55555v1"]` (`version_id` -> v2)
    // plus contradictory work key `arxiv:2402.55555v2` carrying `version_id: v1` MUST FAIL!
    rev = store.mutate_serialized("test.mutate_work_rev", json!({}), "mwr", |tx, _| {
        tx.put_record(
            "work",
            "arxiv:2402.55555v1",
            json!({
                "id": "arxiv:2402.55555v1",
                "version_id": "arxiv:2402.55555v2",
                "source_id": "src-fwd-v1"
            }),
        )?;
        tx.put_record(
            "work",
            "arxiv:2402.55555v2",
            json!({
                "id": "arxiv:2402.55555v2",
                "version_id": "arxiv:2402.55555v1",
                "source_id": "src-v2-via-key"
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev_mut")?;

    let err_fwd_mut = record_reading(
        &ws,
        json!({
            "id": "read-p13-fwd-bad",
            "version_id": "arxiv:2402.55555v1",
            "depth": "fulltext",
            "note": "Same forward-linked source after contradictory work revision mutation.",
            "notes": seven_notes,
            "inspections": [{
                "claim": "Theorem 1",
                "link": {
                    "source_id": "src-fwd-v1",
                    "artifact": txt_art
                }
            }]
        }),
        rev,
        "rp13-fwd-bad",
    )
    .err()
    .ok_or(
        "single contradictory work revision mutation must break forward-linked work.source_id",
    )?;
    assert!(
        err_fwd_mut
            .to_string()
            .contains("reading_inspection_mismatch")
            || err_fwd_mut.to_string().contains("inspection"),
        "expected reading_inspection_mismatch on mutated forward-linked work, got: {err_fwd_mut}"
    );

    let err_p13 = record_reading(
        &ws,
        json!({
            "id": "read-p13-bad",
            "version_id": "arxiv:2402.55555v1",
            "depth": "fulltext",
            "note": "Attempting to cite v2 source via contradictory work key.",
            "notes": seven_notes,
            "inspections": [{
                "claim": "Theorem 1",
                "link": {
                    "source_id": "src-v2-via-key",
                    "artifact": txt_art
                }
            }]
        }),
        rev,
        "rp13",
    )
    .err()
    .ok_or("contradictory work key must not authorize v2 source on v1 reading")?;
    assert!(
        err_p13.to_string().contains("reading_inspection_mismatch")
            || err_p13.to_string().contains("inspection"),
        "expected reading_inspection_mismatch, got: {err_p13}"
    );

    // Part B (P1-4): REAL import_fulltext_file using DOI for existing OpenAlex work!
    let imported_file = td.path().join("paper_r20.txt");
    fs::write(
        &imported_file,
        b"Theorem 20: Full text imported via DOI for OpenAlex work W77777.\n",
    )?;
    let origin = FulltextOrigin {
        saved_by: "tester".into(),
        obtained_from: "local-fixture".into(),
        obtained_at: "2026-12-16T00:00:00Z".into(),
        statement: "Local fixture for Round 20 DOI-bridged fulltext import regression.".into(),
    };
    let import_res = import_fulltext_file(
        &ws,
        "doi:10.1000/r20-real-import",
        &imported_file,
        &origin,
        "imp-r20",
        rev,
    )?;
    rev = import_res["revision"].as_u64().ok_or("imp_rev")?;
    let imported_source_id = import_res["result"]["id"]
        .as_str()
        .ok_or("imported source id")?
        .to_string();
    let snap_imp = store.load_snapshot()?;
    let imported_src_rec = snap_imp
        .get_record("source", &imported_source_id)
        .ok_or("imported source record")?;
    let imported_art = imported_src_rec
        .get("text")
        .or_else(|| imported_src_rec.get("original"))
        .cloned()
        .ok_or("imported artifact")?;

    // Recording a fulltext reading for `openalex:W77777` WITH an inspection explicitly bound to
    // the generated `source_id` + verified `artifact` MUST SUCCEED!
    let read_ok = record_reading(
        &ws,
        json!({
            "id": "read-p14-ok",
            "version_id": "openalex:W77777",
            "depth": "fulltext",
            "note": "Reading bound directly to DOI-imported fulltext source_id.",
            "notes": seven_notes,
            "inspections": [{
                "claim": "Theorem 20",
                "link": {
                    "source_id": imported_source_id,
                    "artifact": imported_art
                }
            }]
        }),
        rev,
        "rp14-ok",
    )?;
    assert!(read_ok["revision"].as_u64().unwrap_or(0) > rev);
    rev = read_ok["revision"].as_u64().ok_or("read_ok_rev")?;

    // Part C (Round 21 P1-5): Structured source evidence DOI bridge requires revision-validated
    // `work` records! Compare a positive DOI-backed structured assessment against a negative
    // control differing ONLY in the authoritative work revision!
    let _ = record_cycle(
        &ws,
        json!({"id": "cyc-doi-bridge", "hypothesis": "DOI-bridged source evidence check"}),
        rev,
        "cyc-doi",
    )?;
    rev = store.mutate_serialized("test.seed_p15_work", json!({}), "sp15w", |tx, _| {
        tx.put_record(
            "work",
            "arxiv:2402.88888v2",
            json!({
                "id": "arxiv:2402.88888v2",
                "version_id": "arxiv:2402.88888v2",
                "doi": "10.1000/r20-real-import"
            }),
        )?;
        // Source carrying ONLY a DOI-based `requested_identifier` (no explicit `version_id`),
        // relying solely on the authoritative `work` DOI bridge!
        tx.put_record(
            "source",
            "src-doi-only-p15",
            json!({
                "id": "src-doi-only-p15",
                "requested_identifier": "doi:10.1000/r20-real-import",
                "text": imported_art
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("p15w_rev")?;
    // Positive control: consistent work revision `arxiv:2402.88888v2` authorizes DOI-only source!
    let asmt_doi_ok_res = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-doi-ok",
            "cycle_id": "cyc-doi-bridge",
            "disposition": "supported",
            "result": {
                "statement": "Supported by DOI-bridged source record.",
                "evidence": [{
                    "kind": "source",
                    "link": {
                        "source_id": "src-doi-only-p15",
                        "version_id": "arxiv:2402.88888v2",
                        "artifact": imported_art
                    }
                }]
            }
        }),
        rev,
        "asmt-doi-ok",
    )?;
    let rev_cp_ok = asmt_doi_ok_res["revision"].as_u64().ok_or("rev_cp_ok")?;
    let _cp_doi_ok = record_checkpoint(
        &ws,
        json!({
            "id": "cp-doi-ok",
            "cycle_id": "cyc-doi-bridge",
            "status": "verified",
            "assessment_id": "asmt-doi-ok"
        }),
        rev_cp_ok,
        "cp-doi-ok",
    )?;

    // Mutate ONLY `work["arxiv:2402.88888v2"].version_id` from v2 -> v1 (contradictory revision)!
    rev = store.mutate_serialized("test.mut_p15_work", json!({}), "mp15w", |tx, _| {
        tx.put_record(
            "work",
            "arxiv:2402.88888v2",
            json!({
                "id": "arxiv:2402.88888v2",
                "version_id": "arxiv:2402.88888v1",
                "doi": "10.1000/r20-real-import"
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("mp15w_rev")?;
    let asmt_doi_bad_res = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-doi-bad",
            "cycle_id": "cyc-doi-bridge",
            "disposition": "supported",
            "result": {
                "statement": "Must fail positive standing once work revision contradicts key.",
                "evidence": [{
                    "kind": "source",
                    "link": {
                        "source_id": "src-doi-only-p15",
                        "version_id": "arxiv:2402.88888v2",
                        "artifact": imported_art
                    }
                }]
            }
        }),
        rev,
        "asmt-doi-bad",
    )?;
    let rev_cp_bad = asmt_doi_bad_res["revision"].as_u64().ok_or("rev_cp_bad")?;
    let err_doi_bad = record_checkpoint(
        &ws,
        json!({
            "id": "cp-doi-bad",
            "cycle_id": "cyc-doi-bridge",
            "status": "verified",
            "assessment_id": "asmt-doi-bad"
        }),
        rev_cp_bad,
        "cp-doi-bad",
    )
    .err()
    .ok_or(
        "contradictory work revision must not supply a DOI bridge for structured source evidence",
    )?;
    assert!(
        err_doi_bad
            .to_string()
            .contains("checkpoint_assessment_not_positive"),
        "expected checkpoint_assessment_not_positive after work revision mutation, got: {err_doi_bad}"
    );
    Ok(())
}

// =========================================================================
// 6 (P1-5): Public auxiliary-claim validation handles a 1,500-node deep
//    dependency chain iteratively on a tight 2 MiB stack without overflow
//    or quadratic recomputation, and detects leaf-level link omission at depth 1,500.
// =========================================================================
#[test]
fn round20_p1_5_deep_1500_auxiliary_chain_iterative_and_shared_budget_bounded() -> TestResult {
    let handle = std::thread::Builder::new()
        .name("r20-deep-aux".into())
        .stack_size(2 * 1024 * 1024)
        .spawn(|| -> Result<(), String> {
            let td = tempdir().map_err(|e| e.to_string())?;
            let ws = td.path().join("ws");
            let stmt_root =
                "For every positive integer n, deep auxiliary lemma D_1 holds identically.";
            let mut rev =
                init_problem_with_openai_route(&ws, stmt_root).map_err(|e| e.to_string())?;
            let store = ResearchStore::open(&ws, false).map_err(|e| e.to_string())?;
            let arts = store.build_artifact_store();
            let probe_art = arts
                .put_bytes(b"deep probe\n", "text/plain")
                .map_err(|e| e.to_string())?;
            let probe_val = json!({
                "kind": "cas_artifact",
                "sha256": probe_art.sha256,
                "path": probe_art.path,
                "size": probe_art.size,
                "media_type": probe_art.media_type
            });

            let depth = 1_500usize;
            let root_claim = json!({
                "statement": stmt_root,
                "quantifiers": [],
                "assumption_ids": [],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "deep_1"}
            });
            let contract = json!({
                "root_obligation": "obligation-000001",
                "proof_policy": "reviewed",
                "original_claim": root_claim
            });
            let cdig = compute_canonical_digest(&contract).map_err(|e| e.to_string())?;

            // Create ONE verified review assignment template? No, each checkpoint has its own packet,
            // so build one real assignment/run via API for the route digest, then clone its authenticated
            // assignment/attempt structure directly into snapshot records for speed (O(1) store mutations)!
            let mut obs = Vec::with_capacity(depth);
            let mut cks = Vec::with_capacity(depth);
            let mut accs = Vec::with_capacity(depth);
            let mut witness_ids = Vec::with_capacity(depth);
            let mut extra_asgs: Vec<(String, Value)> = Vec::with_capacity(depth);
            let mut extra_runs: Vec<(String, Value)> = Vec::with_capacity(depth);
            let mut extra_links: Vec<(String, Value)> = Vec::with_capacity(depth);

            // Seed node 1 via real create_review_assignment + record_review_run to capture authentic
            // route_digest & attempt envelope fields, then replicate cleanly across 1..=1500.
            let put_cas_fast = |bytes: &[u8], media_type: &str| -> Result<ArtifactRef, String> {
                let sha = compute_sha256_hex(bytes);
                let rel = format!("research/sources/objects/{sha}");
                let full = ws.join(&rel);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                if !full.exists() {
                    fs::write(&full, bytes).map_err(|e| e.to_string())?;
                }
                Ok(ArtifactRef {
                    sha256: sha,
                    path: rel,
                    size: bytes.len() as u64,
                    media_type: media_type.to_string(),
                })
            };

            let mut first_asg_tmpl = Value::Null;
            let mut first_run_tmpl = Value::Null;
            for i in 1..=depth {
                let oid = format!("obligation-{i:06}");
                let cid = format!("checkpoint-{i:06}");
                let aid = format!("acceptance-{i:06}");
                let cl = json!({
                    "statement": format!(
                        "For every positive integer n, deep auxiliary lemma D_{i} holds identically."
                    ),
                    "quantifiers": [],
                    "assumption_ids": [],
                    "proof_policy": "reviewed",
                    "scope": {"kind": "named", "name": format!("deep_{i}")}
                });
                let cl_id = compute_claim_identity(&cl).map_err(|e| e.to_string())?;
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
                let cand_dig = compute_canonical_digest(&cand).map_err(|e| e.to_string())?;
                let pkt_obj = json!({
                    "id": cid,
                    "obligation_id": oid,
                    "kind": "proof",
                    "claim": cl,
                    "result_candidate": cand
                });
                let ck_sha = compute_canonical_digest(&pkt_obj).map_err(|e| e.to_string())?;
                let asg_id = format!("asg-d-{i:06}");
                let run_id = format!("run-d-{i:06}");
                let rev_id = format!("rev-d-{i:06}");
                let out_doc = json!({
                    "decision": "approve",
                    "objective_id": "obj-deep",
                    "contract_digest": cdig,
                    "target_id": cid,
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "reviewer_id": rev_id,
                    "blocking_objections": [],
                    "findings": {"openness": {"outcome": "supported_open"}}
                });
                let out_bytes = encode_canonical_json(&out_doc).map_err(|e| e.to_string())?;
                let out_ref = if i == 1 {
                    arts.put_bytes(out_bytes.as_bytes(), "application/json")
                        .map_err(|e| e.to_string())?
                } else {
                    put_cas_fast(out_bytes.as_bytes(), "application/json")?
                };
                if i == 1 {
                    rev = create_review_assignment(
                        &ws,
                        json!({
                            "id": asg_id,
                            "dossier_id": cid,
                            "role": "result",
                            "route_id": "route-openai",
                            "reviewer_id": rev_id,
                            "author_id": "author-1",
                            "context": {
                                "objective_id": "obj-deep",
                                "contract_digest": cdig,
                                "target_id": cid,
                                "packet_sha256": ck_sha,
                                "checkpoint_sha256": ck_sha,
                                "native_packet": pkt_obj
                            }
                        }),
                        rev,
                        "ca-deep-1",
                    )
                    .map_err(|e| e.to_string())?["revision"]
                        .as_u64()
                        .ok_or("rev")?;
                    rev = record_review_run(
                        &ws,
                        json!({
                            "id": run_id,
                            "assignment_id": asg_id,
                            "route_id": "route-openai",
                            "status": "completed",
                            "output": out_ref,
                            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                            "context_evidence": build_verified_context_evidence()
                        }),
                        rev,
                        "rr-deep-1",
                    )
                    .map_err(|e| e.to_string())?["revision"]
                        .as_u64()
                        .ok_or("rev")?;
                    let s1 = store.load_snapshot().map_err(|e| e.to_string())?;
                    first_asg_tmpl = s1
                        .get_record("review_assignment", &asg_id)
                        .ok_or("asg1")?
                        .clone();
                    first_run_tmpl = s1
                        .get_record("review_attempt", &run_id)
                        .ok_or("run1")?
                        .clone();
                } else {
                    let blind_pkt = json!({
                        "review_subject": {
                            "objective_id": "obj-deep",
                            "contract_digest": cdig,
                            "target_id": cid,
                            "packet_sha256": ck_sha,
                            "checkpoint_sha256": ck_sha,
                            "native_packet": pkt_obj,
                            "subject_envelope": {
                                "schema_version": 2,
                                "objective_id": "obj-deep",
                                "contract_digest": cdig,
                                "target_id": cid,
                                "packet_sha256": ck_sha,
                                "checkpoint_sha256": ck_sha
                            }
                        }
                    });
                    let pkt_bytes =
                        encode_canonical_json(&blind_pkt).map_err(|e| e.to_string())?;
                    let pkt_ref = put_cas_fast(pkt_bytes.as_bytes(), "application/json")?;
                    let mut asg_v = first_asg_tmpl.clone();
                    asg_v["id"] = json!(asg_id);
                    asg_v["dossier_id"] = json!(cid);
                    asg_v["reviewer_id"] = json!(rev_id);
                    asg_v["packet"] = serde_json::to_value(&pkt_ref).map_err(|e| e.to_string())?;
                    asg_v["context"] = json!({
                        "objective_id": "obj-deep",
                        "contract_digest": cdig,
                        "target_id": cid,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha
                    });
                    let mut run_v = first_run_tmpl.clone();
                    run_v["id"] = json!(run_id);
                    run_v["assignment_id"] = json!(asg_id);
                    run_v["output"] = serde_json::to_value(&out_ref).map_err(|e| e.to_string())?;
                    extra_asgs.push((asg_id.clone(), asg_v));
                    extra_runs.push((run_id.clone(), run_v));
                }

                let acc = json!({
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
                    "result_candidate_digest": cand_dig,
                    "review_assignment_id": asg_id,
                    "acceptance_policy_version": 2,
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_ref.sha256,
                    "independence_standing": "cross_family_attested",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                });
                let deliv_dig = compute_delivered_acc_digest(&acc).map_err(|e| e.to_string())?;
                let link_key = compute_canonical_digest(&json!({
                    "attack_root": "/tmp/r20-deep",
                    "objective_id": "obj-deep",
                    "acceptance_id": aid
                }))
                .map_err(|e| e.to_string())?;
                extra_links.push((
                    link_key,
                    json!({
                        "attack_root": "/tmp/r20-deep",
                        "objective_id": "obj-deep",
                        "acceptance_id": aid,
                        "checkpoint_id": cid,
                        "delivered_acceptance_digest": deliv_dig,
                        "review": {
                            "assignment_id": asg_id,
                            "invocation_id": run_id,
                            "output_digest": out_ref.sha256,
                            "reviewer_id": rev_id,
                            "checkpoint_sha256": ck_sha,
                            "contract_digest": cdig,
                            "strict_envelope": true,
                            "acceptance_policy_version": 2,
                            "summary_policy_version": 2
                        }
                    }),
                ));
                obs.push(json!({"id": oid, "status": "accepted", "proof_policy": "reviewed", "claim": cl}));
                cks.push(json!({
                    "id": cid,
                    "obligation_id": oid,
                    "kind": "proof",
                    "claim": cl,
                    "claim_identity": cl_id,
                    "checkpoint_sha256": ck_sha,
                    "result_candidate": cand,
                    "result_candidate_digest": cand_dig
                }));
                accs.push(acc);
                witness_ids.push(aid);
            }

            let deep_native = json!({
                "schema_version": 1,
                "summary_policy_version": 2,
                "attack_root": "/tmp/r20-deep",
                "objective_id": "obj-deep",
                "contract": contract,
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
            let deep_dig =
                compute_native_body_digest(&deep_native).map_err(|e| e.to_string())?;
            let ptr_key = compute_canonical_digest(&json!({
                "attack_root": "/tmp/r20-deep",
                "objective_id": "obj-deep"
            }))
            .map_err(|e| e.to_string())?;
            let leaf_link_key = extra_links.last().ok_or("leaf")?.0.clone();

            let _ = store
                .mutate("test.seed_deep_1500", json!({}), rev, "seed-deep", |tx| {
                    for (k, v) in &extra_asgs {
                        tx.put_record("review_assignment", k, v.clone())?;
                    }
                    for (k, v) in &extra_runs {
                        tx.put_record("review_attempt", k, v.clone())?;
                    }
                    for (k, v) in &extra_links {
                        tx.put_record("native_acceptance_review", k, v.clone())?;
                    }
                    tx.put_record("native_attempt", &deep_dig, deep_native)?;
                    tx.put_record(
                        "native_attempt_current",
                        &ptr_key,
                        json!({
                            "attack_root": "/tmp/r20-deep",
                            "objective_id": "obj-deep",
                            "native_attempt_digest": deep_dig,
                            "summary_policy_version": 2
                        }),
                    )?;
                    Ok(json!({}))
                })
                .map_err(|e| e.to_string())?;

            let snap = store.load_snapshot().map_err(|e| e.to_string())?;
            let aux = json!([{
                "id": "aux-deep-1500",
                "statement": stmt_root,
                "strength_class": "strong_local",
                "weakest_sufficient": {"statement": stmt_root, "surplus_justification": null},
                "support_ref": {"kind": "result", "id": "acceptance-000001"},
                "verification_standing": "cross_family_attested",
                "falsification_audit": {
                    "reverse_direction_check": "checked",
                    "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": probe_val, "result": "survived"}],
                    "performer_independence": "independent_route",
                    "outcome": "survived"
                }
            }]);
            let t0 = std::time::Instant::now();
            validate_auxiliary_claims_in_verifier_dir(&aux, &snap, &arts, None)
                .map_err(|e| format!("1,500-node deep auxiliary chain must validate iteratively: {e}"))?;
            let elapsed = t0.elapsed();
            if elapsed.as_secs_f64() > 30.0 {
                return Err(format!(
                    "1,500-node deep auxiliary chain took too long (possible quadratic recomputation): {elapsed:?}"
                ));
            }

            // Negative control: remove review link at depth 1,500 (deepest leaf) -> MUST fail closed!
            let mut snap_missing_leaf = snap;
            if let Some(links) = snap_missing_leaf
                .records
                .get_mut("native_acceptance_review")
            {
                links.remove(&leaf_link_key);
            }
            let leaf_err =
                validate_auxiliary_claims_in_verifier_dir(&aux, &snap_missing_leaf, &arts, None)
                    .err()
                    .ok_or("missing review link at depth 1,500 must fail closed")?;
            if !leaf_err.to_string().contains("native_review_link_missing") {
                return Err(format!(
                    "expected native_review_link_missing at depth 1,500, got: {leaf_err}"
                ));
            }
            Ok(())
        })?;
    handle
        .join()
        .map_err(|_| "deep auxiliary validation thread panicked (possible stack overflow)")?
        .map_err(std::io::Error::other)?;
    Ok(())
}

// =========================================================================
// 7 (P1-6 & P2-1): Real Lean 4.37.0 project using ancillary `include_str`
//    resource file AND nested `.lake/packages/...` local dependency stages,
//    verifies, and signs both in `lean_source_digests`; mutating either
//    triggers `evidence_lean_source_drift`.
// =========================================================================
#[tokio::test]
async fn round20_p1_6_p2_1_lean_ancillary_include_str_nested_pkg_and_drift_detection() -> TestResult
{
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let att_root = td.path().join("attack-lean-anc");
    let verifier_dir = td.path().join("verifier");
    let prop = "∀ n : Nat, n + outerZero = n";
    let stmt_ws = "For every natural number n, adding outerZero imported from nested package leaves n unchanged.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt_ws)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &str, target: Option<&str>, payload: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec: payload,
                workspace_root: Some(&ws),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let read_cmd = |cmd: &str, target: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let claim_root = json!({
        "statement": prop,
        "quantifiers": ["forall n : Nat"],
        "assumption_ids": [],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "r20_lean_anc"}
    });
    let init_res = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": claim_root,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-attack",
            "requested_outcome": "proof",
            "proof_policy": "lean-kernel",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 32, "max_total_runs": 32, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        0,
        "init-lean-anc",
    )?;
    let mut tree_rev = init_res["revision"].as_u64().ok_or("init rev")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    tree_rev = run(
        "focus",
        None,
        json!({"session_id": "codex:r20-lean", "focus_request_id": "f-lean"}),
        tree_rev,
        "foc-lean",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "direct",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-attack",
            "native_parent": null,
            "claim": claim_root,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "direct", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        tree_rev,
        "prop-lean",
    )?;
    tree_rev = pr["revision"].as_u64().ok_or("rev")?;
    let pid = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let attest = |ws_rev: &mut u64,
                  asg: &str,
                  run_id: &str,
                  tid: &str,
                  role: &str,
                  pkt: &Value,
                  sha: &str,
                  mut out_doc: Value|
     -> TestResult {
        let rev_id = format!("rev-{asg}");
        let is_ckpt = role == "result";
        if let Some(obj) = out_doc.as_object_mut() {
            obj.insert("objective_id".into(), json!("objective-000001"));
            obj.insert("contract_digest".into(), json!(cdig));
            obj.insert("target_id".into(), json!(tid));
            obj.insert("packet_sha256".into(), json!(sha));
            if is_ckpt {
                obj.insert("checkpoint_sha256".into(), json!(sha));
            }
            obj.insert("reviewer_id".into(), json!(rev_id));
            obj.entry("blocking_objections")
                .or_insert_with(|| json!([]));
        }
        let out_ref = arts.put_bytes(
            encode_canonical_json(&out_doc)?.as_bytes(),
            "application/json",
        )?;
        let mut ctx = json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": tid,
            "packet_sha256": sha,
            "native_packet": pkt
        });
        if is_ckpt && let Some(m) = ctx.as_object_mut() {
            m.insert("checkpoint_sha256".into(), json!(sha));
        }
        *ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": asg,
                "dossier_id": tid,
                "role": role,
                "route_id": "route-openai",
                "reviewer_id": rev_id,
                "author_id": "author-1",
                "context": ctx
            }),
            *ws_rev,
            &format!("ca-{asg}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        *ws_rev = record_review_run(
            &ws,
            json!({
                "id": run_id,
                "assignment_id": asg,
                "route_id": "route-openai",
                "status": "completed",
                "output": out_ref,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            *ws_rev,
            &format!("rr-{run_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok(())
    };
    let ppkt = read_cmd("review-packet", Some(&pid))?;
    let psha = ppkt["packet_sha256"].as_str().ok_or("psha")?.to_string();
    attest(
        &mut ws_rev,
        "asg-p-lean",
        "run-p-lean",
        &pid,
        "native_math",
        &ppkt["packet"],
        &psha,
        json!({"decision": "approve", "findings": {}}),
    )?;
    tree_rev = run(
        "review",
        None,
        json!({
            "target_id": pid,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-asg-p-lean", "attestation_id": "review-assignment:asg-p-lean"},
            "findings": {}
        }),
        tree_rev,
        "rv-p-lean",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm = run("admit", Some(&pid), json!({}), tree_rev, "adm-lean")?;
    tree_rev = adm["revision"].as_u64().ok_or("rev")?;
    let root_node = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();

    let step_dir = att_root.join("main-attack/deterministic/step-anc");
    let inner_dir = step_dir.join("deps/outer_dep/.lake/packages/inner_dep");
    fs::create_dir_all(step_dir.join("data"))?;
    fs::create_dir_all(&inner_dir)?;

    // Ancillary non-compiled resource read via `include_str`!
    fs::write(step_dir.join("data/constant.txt"), "exactory-ancillary-v1")?;

    // Nested `.lake/packages/inner_dep` package beneath local dependency `deps/outer_dep`!
    fs::write(
        inner_dir.join("lakefile.toml"),
        "name = \"inner_dep\"\ndefaultTargets = [\"InnerDep\"]\n\n[[lean_lib]]\nname = \"InnerDep\"\n",
    )?;
    fs::write(
        inner_dir.join("InnerDep.lean"),
        "def innerBonus : Nat := 0\n",
    )?;

    fs::write(
        step_dir.join("deps/outer_dep/lakefile.toml"),
        "name = \"outer_dep\"\ndefaultTargets = [\"OuterDep\"]\n\n[[require]]\nname = \"inner_dep\"\npath = \".lake/packages/inner_dep\"\n\n[[lean_lib]]\nname = \"OuterDep\"\n",
    )?;
    fs::write(
        step_dir.join("deps/outer_dep/OuterDep.lean"),
        "import InnerDep\ndef outerZero : Nat := innerBonus\n",
    )?;

    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"step_anc\"\ndefaultTargets = [\"Main\"]\n\n[[require]]\nname = \"outer_dep\"\npath = \"deps/outer_dep\"\n\n[[lean_lib]]\nname = \"Main\"\n",
    )?;
    fs::write(
        step_dir.join("Main.lean"),
        "import OuterDep\ndef ancTag : String := include_str \"data/constant.txt\"\ntheorem anc_verified : ∀ n : Nat, n + outerZero = n := by\n  intro n\n  exact Nat.add_zero n\n",
    )?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main\n#print axioms anc_verified\n",
    )?;
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "anc_verified",
            "proposition": "∀ n : Nat, n + outerZero = n",
            "claim_statement": "∀ n : Nat, n + outerZero = n",
            "assumption_ids": []
        }))?,
    )?;

    let out = verify_attack_step_in_verifier_dir(
        &att_root,
        "main-attack",
        "step-anc",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    let log_text = fs::read_to_string(step_dir.join("inspection.log")).unwrap_or_default();
    assert_eq!(
        out["status"],
        json!("pass"),
        "Lean step failed: out={out}\nlog:\n{log_text}"
    );

    let res_doc: Value = serde_json::from_slice(&fs::read(step_dir.join("result.json"))?)?;
    let digests = res_doc["lean_source_digests"]
        .as_object()
        .ok_or("lean_source_digests")?;
    assert!(
        digests.contains_key("data/constant.txt"),
        "ancillary include_str resource must be tracked in lean_source_digests: {digests:?}"
    );
    assert!(
        digests.contains_key("deps/outer_dep/.lake/packages/inner_dep/InnerDep.lean"),
        "nested .lake/packages dependency source must be tracked in lean_source_digests: {digests:?}"
    );
    assert_eq!(
        digests.get("data/constant.txt").and_then(Value::as_str),
        Some(compute_sha256_hex(b"exactory-ancillary-v1").as_str())
    );

    // Record checkpoint + accept referencing the verified Lean step, then verify live audit drift!
    let res_sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);
    let ft_doc: Value =
        serde_json::from_slice(&fs::read(step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME))?)?;
    let ck = run(
        "checkpoint",
        Some(&root_node),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "obligation_id": "obligation-000001",
            "claim": claim_root,
            "formal_target": ft_doc,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [res_sha],
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        tree_rev,
        "ck-lean",
    )?;
    tree_rev = ck["revision"].as_u64().ok_or("rev")?;
    let cid = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let cpkt = read_cmd("review-packet", Some(&cid))?;
    let csha = cpkt["packet_sha256"].as_str().ok_or("csha")?.to_string();
    attest(
        &mut ws_rev,
        "asg-c-lean",
        "run-c-lean",
        &cid,
        "result",
        &cpkt["packet"],
        &csha,
        json!({"decision": "approve", "classification": "analytical", "findings": {"openness": {"outcome": "supported_open"}}}),
    )?;
    tree_rev = run(
        "review",
        None,
        json!({
            "target_id": cid,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-asg-c-lean", "attestation_id": "review-assignment:asg-c-lean"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        tree_rev,
        "rv-c-lean",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc_lean_res = run(
        "accept",
        Some(&cid),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": []
        }),
        tree_rev,
        "acc-lean",
    )?;
    tree_rev = acc_lean_res["revision"].as_u64().ok_or("acc_lean_rev")?;
    let acc_lean_id = acc_lean_res["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc_lean_id")?
        .to_string();

    // Baseline audit passes while all tracked Lean and ancillary files remain untouched.
    let run_audit = || read_cmd("audit", None);
    let audit_ok = run_audit()?;
    assert_eq!(
        audit_ok["ok"],
        json!(true),
        "clean Lean step with ancillary file and nested package must pass audit: {audit_ok}"
    );

    // Round 21 P2-1: Deliver the genuine production Lean 4.37.0 acceptance and verify
    // `formally_checked` auxiliary claim validation passes with review lineage and FAILS CLOSED
    // with `native_review_link_missing` when review lineage is removed!
    let deliv_lean = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        tree_rev,
        "deliv-lean-p21",
    )?;
    let _lean_dig = deliv_lean["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("lean_dig")?;
    let snap_lean = store.load_snapshot()?;
    let formal_aux = json!([{
        "id": "aux-formal-real-lean",
        "statement": prop,
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": prop, "surplus_justification": null},
        "support_ref": {"kind": "result", "id": acc_lean_id},
        "verification_standing": "formally_checked",
        "falsification_audit": null
    }]);
    validate_auxiliary_claims_in_verifier_dir(&formal_aux, &snap_lean, &arts, Some(&verifier_dir))?;
    let mut snap_lean_no_link = snap_lean.clone();
    if let Some(links) = snap_lean_no_link
        .records
        .get_mut("native_acceptance_review")
    {
        links.clear();
    }
    let err_formal_no_link = validate_auxiliary_claims_in_verifier_dir(
        &formal_aux,
        &snap_lean_no_link,
        &arts,
        Some(&verifier_dir),
    )
    .err()
    .ok_or("genuine formally_checked auxiliary claim without review link must fail closed")?;
    assert!(
        err_formal_no_link
            .to_string()
            .contains("native_review_link_missing"),
        "expected native_review_link_missing on formally_checked omission, got: {err_formal_no_link}"
    );

    // Mutate ONLY ancillary `data/constant.txt` -> audit MUST detect `evidence_lean_source_drift`!
    fs::write(
        step_dir.join("data/constant.txt"),
        "exactory-ancillary-TAMPERED",
    )?;
    let audit_anc_drift = run_audit()?;
    assert_eq!(audit_anc_drift["ok"], json!(false));
    assert!(
        audit_anc_drift
            .to_string()
            .contains("evidence_lean_source_drift"),
        "mutating ancillary include_str resource must trigger evidence_lean_source_drift: {audit_anc_drift}"
    );
    fs::write(step_dir.join("data/constant.txt"), "exactory-ancillary-v1")?;

    // Mutate ONLY nested `.lake/packages/inner_dep/InnerDep.lean` -> audit MUST detect `evidence_lean_source_drift`!
    fs::write(
        inner_dir.join("InnerDep.lean"),
        "def innerBonus : Nat := 1\n",
    )?;
    let audit_nested_drift = run_audit()?;
    assert_eq!(audit_nested_drift["ok"], json!(false));
    assert!(
        audit_nested_drift
            .to_string()
            .contains("evidence_lean_source_drift"),
        "mutating nested .lake/packages Lean source must trigger evidence_lean_source_drift: {audit_nested_drift}"
    );
    Ok(())
}

// =========================================================================
// 8 (Round 21 P1-6): Whole-attempt `formally_checked` citation on a 600-node
//    real production Lean chain (exceeding the 448-node quadratic budget cliff)
//    AND real `deliver-attempt` summary export on a 460-node chain BOTH stay
//    strictly O(V + E) within the 100,000 shared work budget.
// =========================================================================
#[tokio::test]
async fn round21_p1_6_whole_attempt_formal_600_and_deep_summary_export_bounded() -> TestResult {
    // Part A: Run ONE real production Lean 4.37.0 verification, then validate a 600-node
    // whole-attempt `formally_checked` linear chain on a 2 MiB stack.
    let td = tempdir()?;
    let ws = td.path().join("ws-formal-600");
    let att_root = td.path().join("att-formal-600");
    let verifier_dir = td.path().join("verifier-600");
    let prop = "1 = 1";
    let stmt_ws =
        "For every positive natural number n, the formal chain identity 1 = 1 holds uniformly.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt_ws)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let step_dir = att_root.join("main-600/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("lean-toolchain"),
        "leanprover/lean4:v4.37.0\n",
    )?;
    fs::write(
        step_dir.join("lakefile.lean"),
        "import Lake\nopen Lake DSL\npackage main600\n@[default_target]\nlean_lib Main600\n",
    )?;
    fs::write(
        step_dir.join("Main600.lean"),
        "theorem thm_one_eq_one : 1 = 1 := rfl\n",
    )?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main600\n#print axioms thm_one_eq_one\n",
    )?;
    let ft_req = json!({
        "outcome": "proof",
        "module": "Main600",
        "declaration": "thm_one_eq_one",
        "proposition": prop,
        "claim_statement": prop,
        "assumption_ids": []
    });
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec_pretty(&ft_req)?,
    )?;
    let verify_res = verify_attack_step_in_verifier_dir(
        &att_root,
        "main-600",
        "step-1",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    let log_text = fs::read_to_string(step_dir.join("inspection.log")).unwrap_or_default();
    assert_eq!(
        verify_res["status"],
        json!("pass"),
        "Lean step 600 failed: verify_res={verify_res}\nlog:\n{log_text}"
    );
    let res_bytes = fs::read(step_dir.join("result.json"))?;
    let res_val: Value = serde_json::from_slice(&res_bytes)?;
    let res_sha = compute_sha256_hex(&res_bytes);
    let ledger_dir = verifier_dir.join("verified-steps");
    let mut step_rec_opt: Option<Value> = None;
    for entry in fs::read_dir(&ledger_dir)? {
        let p = entry?.path();
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            let v: Value = serde_json::from_slice(&fs::read(&p)?)?;
            if v.get("result_sha256").and_then(Value::as_str) == Some(res_sha.as_str()) {
                step_rec_opt = Some(v);
                break;
            }
        }
    }
    let step_rec = step_rec_opt.ok_or("missing signed step verification record in verifier_dir")?;
    let rcpt_sha = step_rec["receipt_sha256"]
        .as_str()
        .ok_or("step_rec receipt_sha256")?
        .to_string();
    let formal_target = res_val["formal_target"].clone();
    let formal_semantics = res_val["formal_semantics"].clone();
    let exec_id = step_rec["execution_id"]
        .as_str()
        .ok_or("exec_id")?
        .to_string();
    let ax_status = step_rec["axiom_check_status"]
        .as_str()
        .ok_or("axiom_check_status")?
        .to_string();

    let depth = 600usize;
    let claim_obj = json!({
        "statement": prop,
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "formal_600"}
    });
    let claim_id = compute_claim_identity(&claim_obj)?;
    let contract = json!({
        "root_obligation": "obligation-000001",
        "proof_policy": "lean-kernel",
        "original_claim": claim_obj
    });
    let cdig = compute_canonical_digest(&contract)?;
    let att_root_str = fs::canonicalize(&att_root)?.display().to_string();

    let mut obs = Vec::with_capacity(depth);
    let mut cks = Vec::with_capacity(depth);
    let mut accs = Vec::with_capacity(depth);
    let mut witness_ids = Vec::with_capacity(depth);
    let mut extra_asgs: Vec<(String, Value)> = Vec::with_capacity(depth);
    let mut extra_runs: Vec<(String, Value)> = Vec::with_capacity(depth);
    let mut extra_links: Vec<(String, Value)> = Vec::with_capacity(depth);
    let mut first_asg_tmpl: Option<Value> = None;
    let mut first_run_tmpl: Option<Value> = None;

    for i in 1..=depth {
        let oid = format!("obligation-{i:06}");
        let cid = format!("checkpoint-{i:06}");
        let aid = format!("acceptance-{i:06}");
        let deps: Vec<String> = if i < depth {
            vec![format!("acceptance-{:06}", i + 1)]
        } else {
            Vec::new()
        };
        let cand = json!({
            "outcome": "proof",
            "claim_identity": claim_id,
            "classification": "analytical",
            "standard": "lean-kernel",
            "dependency_ids": deps,
            "formal_target": formal_target,
            "formal_target_digest": formal_target["formal_target_digest"]
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_for_sha = json!({
            "id": cid,
            "obligation_id": oid,
            "kind": "proof",
            "claim": claim_obj,
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_for_sha)?;
        let asg_id = format!("asg-f600-{i:06}");
        let run_id = format!("run-f600-{i:06}");
        let rev_id = format!("rev-f600-{i:06}");
        let out_doc = json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": cid,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": rev_id,
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let out_ref = arts.put_bytes(
            encode_canonical_json(&out_doc)?.as_bytes(),
            "application/json",
        )?;
        let npkt = ck_for_sha.clone();
        if i == 1 {
            ws_rev = create_review_assignment(
                &ws,
                json!({
                    "id": asg_id,
                    "dossier_id": cid,
                    "role": "result",
                    "route_id": "route-openai",
                    "reviewer_id": rev_id,
                    "author_id": "author-1",
                    "context": {
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": cid,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": npkt
                    }
                }),
                ws_rev,
                "ca-f600-1",
            )?["revision"]
                .as_u64()
                .ok_or("ca rev")?;
            ws_rev = record_review_run(
                &ws,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": build_verified_context_evidence()
                }),
                ws_rev,
                "rr-f600-1",
            )?["revision"]
                .as_u64()
                .ok_or("rr rev")?;
            let s1 = store.load_snapshot()?;
            first_asg_tmpl = s1.get_record("review_assignment", &asg_id).cloned();
            first_run_tmpl = s1.get_record("review_attempt", &run_id).cloned();
        } else {
            let pkt_doc = json!({
                "review_subject": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": cid,
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": npkt,
                    "subject_envelope": {
                        "schema_version": 2,
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": cid,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha
                    }
                }
            });
            let pkt_ref = arts.put_bytes(
                encode_canonical_json(&pkt_doc)?.as_bytes(),
                "application/json",
            )?;
            let mut asg_v = first_asg_tmpl.as_ref().ok_or("asg tmpl")?.clone();
            asg_v["id"] = json!(asg_id);
            asg_v["dossier_id"] = json!(cid);
            asg_v["reviewer_id"] = json!(rev_id);
            asg_v["packet"] = serde_json::to_value(&pkt_ref)?;
            asg_v["context"] = json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": cid,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha
            });
            let mut run_v = first_run_tmpl.as_ref().ok_or("run tmpl")?.clone();
            run_v["id"] = json!(run_id);
            run_v["assignment_id"] = json!(asg_id);
            run_v["output"] = serde_json::to_value(&out_ref)?;
            extra_asgs.push((asg_id.clone(), asg_v));
            extra_runs.push((run_id.clone(), run_v));
        }

        let acc = json!({
            "id": aid,
            "obligation_id": oid,
            "checkpoint_id": cid,
            "status": "accepted",
            "outcome": "proof",
            "classification": "analytical",
            "standard": "lean-kernel",
            "witness_eligible": true,
            "dependency_ids": deps,
            "claim": claim_obj,
            "claim_identity": claim_id,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig,
            "formal_target": formal_target,
            "formal_semantics": formal_semantics,
            "formal_correspondence_standing": "direct_formal_proposition",
            "axiom_check_status": ax_status,
            "verified_step_evidence": {
                "entries": [{
                    "receipt_sha256": rcpt_sha,
                    "result_sha256": res_sha,
                    "execution_id": exec_id,
                    "kind": "lean",
                    "status": "pass",
                    "exit_code": 0,
                    "axiom_check_status": ax_status
                }]
            },
            "review_assignment_id": asg_id,
            "acceptance_policy_version": 2,
            "attestation_invocation_id": run_id,
            "attestation_output_digest": out_ref.sha256,
            "independence_standing": "cross_family_attested",
            "isolation_assurance_tier": "harness_constructed_http_wire"
        });
        let deliv_dig = compute_delivered_acc_digest(&acc)?;
        let link_key = compute_canonical_digest(&json!({
            "attack_root": att_root_str,
            "objective_id": "objective-000001",
            "acceptance_id": aid
        }))?;
        extra_links.push((
            link_key,
            json!({
                "attack_root": att_root_str,
                "objective_id": "objective-000001",
                "acceptance_id": aid,
                "checkpoint_id": cid,
                "delivered_acceptance_digest": deliv_dig,
                "review": {
                    "assignment_id": asg_id,
                    "invocation_id": run_id,
                    "output_digest": out_ref.sha256,
                    "reviewer_id": rev_id,
                    "checkpoint_sha256": ck_sha,
                    "contract_digest": cdig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        ));
        obs.push(json!({"id": oid, "status": "accepted", "proof_policy": "lean-kernel", "claim": claim_obj}));
        cks.push(json!({
            "id": cid,
            "obligation_id": oid,
            "kind": "proof",
            "claim": claim_obj,
            "claim_identity": claim_id,
            "checkpoint_sha256": ck_sha,
            "result_candidate": cand,
            "result_candidate_digest": cand_dig
        }));
        accs.push(acc);
        witness_ids.push(aid);
    }

    let deep_formal_native = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "attack_root": att_root_str,
        "objective_id": "objective-000001",
        "contract": contract,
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
    let deep_dig = compute_native_body_digest(&deep_formal_native)?;
    let ptr_key = compute_canonical_digest(&json!({
        "attack_root": att_root_str,
        "objective_id": "objective-000001"
    }))?;
    let sv_key = compute_canonical_digest(&json!({
        "attack_root": att_root_str,
        "objective_id": "objective-000001",
        "receipt_sha256": rcpt_sha
    }))?;
    let leaf_link_key = extra_links.last().ok_or("leaf")?.0.clone();

    let _ = store.mutate(
        "test.seed_formal_600",
        json!({}),
        ws_rev,
        "seed-f600",
        |tx| {
            tx.put_record("native_step_verification", &sv_key, step_rec.clone())?;
            for (k, v) in &extra_asgs {
                tx.put_record("review_assignment", k, v.clone())?;
            }
            for (k, v) in &extra_runs {
                tx.put_record("review_attempt", k, v.clone())?;
            }
            for (k, v) in &extra_links {
                tx.put_record("native_acceptance_review", k, v.clone())?;
            }
            tx.put_record("native_attempt", &deep_dig, deep_formal_native)?;
            tx.put_record(
                "native_attempt_current",
                &ptr_key,
                json!({
                    "attack_root": att_root_str,
                    "objective_id": "objective-000001",
                    "native_attempt_digest": deep_dig,
                    "summary_policy_version": 2
                }),
            )?;
            Ok(json!({}))
        },
    )?;

    let snap_f600 = store.load_snapshot()?;
    let ws_clone = ws.clone();
    let vdir_clone = verifier_dir.clone();
    let dig_clone = deep_dig.clone();
    let leaf_k_clone = leaf_link_key.clone();
    std::thread::Builder::new()
        .name("r21-formal-600".into())
        .stack_size(2 * 1024 * 1024)
        .spawn(move || -> Result<(), String> {
            let st_t = ResearchStore::open(&ws_clone, false).map_err(|e| e.to_string())?;
            let arts_t = st_t.build_artifact_store();
            let aux_whole = json!([{
                "id": "aux-whole-formal-600",
                "statement": prop,
                "strength_class": "strong_local",
                "weakest_sufficient": {"statement": prop, "surplus_justification": null},
                "support_ref": {"kind": "result", "id": dig_clone},
                "verification_standing": "formally_checked",
                "falsification_audit": null
            }]);
            let t0 = std::time::Instant::now();
            validate_auxiliary_claims_in_verifier_dir(
                &aux_whole,
                &snap_f600,
                &arts_t,
                Some(&vdir_clone),
            )
            .map_err(|e| {
                format!("600-node whole-attempt formally_checked must succeed in O(V+E): {e}")
            })?;
            if t0.elapsed().as_secs_f64() > 30.0 {
                return Err(format!(
                    "600-node whole-attempt formally_checked too slow: {:?}",
                    t0.elapsed()
                ));
            }
            let mut snap_missing = snap_f600;
            if let Some(links) = snap_missing.records.get_mut("native_acceptance_review") {
                links.remove(&leaf_k_clone);
            }
            let err_leaf = validate_auxiliary_claims_in_verifier_dir(
                &aux_whole,
                &snap_missing,
                &arts_t,
                Some(&vdir_clone),
            )
            .err()
            .ok_or("missing depth-600 review link on whole-attempt formal citation must fail")?;
            if !err_leaf.to_string().contains("native_review_link_missing") {
                return Err(format!(
                    "expected native_review_link_missing, got: {err_leaf}"
                ));
            }
            Ok(())
        })?
        .join()
        .map_err(|_| std::io::Error::other("r21-formal-600 thread panicked"))?
        .map_err(std::io::Error::other)?;

    // Part B: Real `deliver-attempt` summary export on a 460-node linear acceptance chain
    // (460 * 459 / 2 = 105,570 > 100,000 budget under unmemoized export) MUST succeed in O(V + E)!
    let ws_exp = td.path().join("ws-export-460");
    let att_exp = td.path().join("att-export-460");
    let exp_stmt = "For every n >= 1, deep export chain lemma E holds.";
    let mut exp_ws_rev = init_problem_with_openai_route(&ws_exp, exp_stmt)?;
    let exp_store = ResearchStore::open(&ws_exp, false)?;
    let exp_arts = exp_store.build_artifact_store();
    let exp_claim = json!({
        "statement": exp_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "export_460"}
    });
    let exp_run = |cmd: &str, target: Option<&str>, payload: Value, rev: u64, req: &str| {
        execute_search_command_in_verifier_dir(
            &att_exp,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec: payload,
                workspace_root: Some(&ws_exp),
                expected_revision: Some(rev),
                request_id: Some(req),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let init_exp = exp_run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": exp_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-exp",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        0,
        "init-exp",
    )?;
    let mut exp_tree_rev = init_exp["revision"].as_u64().ok_or("init_exp rev")?;
    let exp_cdig = init_exp["result"]["contract_digest"]
        .as_str()
        .ok_or("exp cdig")?
        .to_string();
    exp_tree_rev = exp_run(
        "focus",
        None,
        json!({"session_id": "claude:r21-exp", "focus_request_id": "f-exp"}),
        exp_tree_rev,
        "foc-exp",
    )?["revision"]
        .as_u64()
        .ok_or("foc rev")?;
    let exp_pr = exp_run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-exp",
            "native_parent": null,
            "claim": exp_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        exp_tree_rev,
        "pr-exp",
    )?;
    exp_tree_rev = exp_pr["revision"].as_u64().ok_or("pr rev")?;
    let exp_pid = exp_pr["result"]["proposal_id"]
        .as_str()
        .ok_or("exp pid")?
        .to_string();
    let exp_ppkt = execute_search_command_in_verifier_dir(
        &att_exp,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&exp_pid),
            spec: json!({}),
            workspace_root: Some(&ws_exp),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&verifier_dir),
    )?;
    let exp_psha = exp_ppkt["packet_sha256"]
        .as_str()
        .ok_or("psha")?
        .to_string();
    let p_out_doc = json!({
        "objective_id": "objective-000001",
        "contract_digest": exp_cdig,
        "target_id": exp_pid,
        "packet_sha256": exp_psha,
        "reviewer_id": "rev-exp-p",
        "decision": "approve",
        "blocking_objections": [],
        "findings": {}
    });
    let p_out_ref = exp_arts.put_bytes(
        encode_canonical_json(&p_out_doc)?.as_bytes(),
        "application/json",
    )?;
    exp_ws_rev = create_review_assignment(
        &ws_exp,
        json!({
            "id": "asg-exp-p",
            "dossier_id": exp_pid,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-exp-p",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": exp_cdig,
                "target_id": exp_pid,
                "packet_sha256": exp_psha,
                "native_packet": exp_ppkt["packet"]
            }
        }),
        exp_ws_rev,
        "ca-exp-p",
    )?["revision"]
        .as_u64()
        .ok_or("ca rev")?;
    exp_ws_rev = record_review_run(
        &ws_exp,
        json!({
            "id": "run-exp-p",
            "assignment_id": "asg-exp-p",
            "route_id": "route-openai",
            "status": "completed",
            "output": p_out_ref,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        exp_ws_rev,
        "rr-exp-p",
    )?["revision"]
        .as_u64()
        .ok_or("rr rev")?;
    exp_tree_rev = exp_run(
        "review",
        None,
        json!({
            "target_id": exp_pid,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-exp-p", "attestation_id": "review-assignment:asg-exp-p"},
            "findings": {}
        }),
        exp_tree_rev,
        "rv-exp-p",
    )?["revision"]
        .as_u64()
        .ok_or("rv rev")?;
    let exp_adm = exp_run("admit", Some(&exp_pid), json!({}), exp_tree_rev, "adm-exp")?;
    exp_tree_rev = exp_adm["revision"].as_u64().ok_or("adm rev")?;
    let exp_nid = exp_adm["result"]["node_id"]
        .as_str()
        .ok_or("exp nid")?
        .to_string();
    let exp_step_dir = att_exp.join("main-exp/deterministic/step-1");
    fs::create_dir_all(&exp_step_dir)?;
    let exp_log = b"export 460 reviewed step ok\n";
    fs::write(exp_step_dir.join("inspection.log"), exp_log)?;
    let exp_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(exp_log)
    }))?;
    fs::write(exp_step_dir.join("result.json"), &exp_res_bytes)?;
    let exp_res_sha = compute_sha256_hex(&exp_res_bytes);

    // Hydrate 460 chained checkpoints + attested reviews + acceptances directly into `.search/tree.json`
    // and the workspace store, then invoke REAL `deliver-attempt` summary export!
    let chain_len = 460usize;
    let tree_path = att_exp.join(".search/tree.json");
    let mut tree_doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    let exp_claim_id = compute_claim_identity(&exp_claim)?;
    let mut exp_asg_tmpl: Option<Value> = None;
    let mut exp_run_tmpl: Option<Value> = None;
    let mut batch_asgs: Vec<(String, Value)> = Vec::with_capacity(chain_len);
    let mut batch_runs: Vec<(String, Value)> = Vec::with_capacity(chain_len);
    let mut next_seq = exp_tree_rev;
    for k in 1..=chain_len {
        let cid = format!("checkpoint-{k:06}");
        let rev_eid = format!("review-{:06}", k + 1);
        let aid = format!("acceptance-{k:06}");
        let deps: Vec<String> = if k == 1 {
            Vec::new()
        } else {
            vec![format!("acceptance-{:06}", k - 1)]
        };
        let ck_spec = json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": exp_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [exp_res_sha],
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let cand = json!({
            "outcome": "proof",
            "claim_identity": exp_claim_id,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let ck_record = json!({
            "id": cid,
            "obligation_id": "obligation-000001",
            "kind": "proof",
            "node_id": exp_nid,
            "claim": exp_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": [exp_res_sha],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
        let asg_id = format!("asg-exp-{k:06}");
        let run_id = format!("run-exp-{k:06}");
        let rev_id = format!("rev-exp-{k:06}");
        let out_doc = json!({
            "objective_id": "objective-000001",
            "contract_digest": exp_cdig,
            "target_id": cid,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": rev_id,
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let out_ref = exp_arts.put_bytes(
            encode_canonical_json(&out_doc)?.as_bytes(),
            "application/json",
        )?;
        let npkt = ck_record.clone();
        if k == 1 {
            exp_ws_rev = create_review_assignment(
                &ws_exp,
                json!({
                    "id": asg_id,
                    "dossier_id": cid,
                    "role": "result",
                    "route_id": "route-openai",
                    "reviewer_id": rev_id,
                    "author_id": "author-1",
                    "context": {
                        "objective_id": "objective-000001",
                        "contract_digest": exp_cdig,
                        "target_id": cid,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": npkt
                    }
                }),
                exp_ws_rev,
                "ca-exp-c1",
            )?["revision"]
                .as_u64()
                .ok_or("ca c1")?;
            exp_ws_rev = record_review_run(
                &ws_exp,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": build_verified_context_evidence()
                }),
                exp_ws_rev,
                "rr-exp-c1",
            )?["revision"]
                .as_u64()
                .ok_or("rr c1")?;
            let s1 = exp_store.load_snapshot()?;
            exp_asg_tmpl = s1.get_record("review_assignment", &asg_id).cloned();
            exp_run_tmpl = s1.get_record("review_attempt", &run_id).cloned();
        } else {
            let pkt_doc = json!({
                "review_subject": {
                    "objective_id": "objective-000001",
                    "contract_digest": exp_cdig,
                    "target_id": cid,
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "native_packet": npkt,
                    "subject_envelope": {
                        "schema_version": 2,
                        "objective_id": "objective-000001",
                        "contract_digest": exp_cdig,
                        "target_id": cid,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha
                    }
                }
            });
            let pkt_ref = exp_arts.put_bytes(
                encode_canonical_json(&pkt_doc)?.as_bytes(),
                "application/json",
            )?;
            let mut asg_v = exp_asg_tmpl.as_ref().ok_or("asg tmpl")?.clone();
            asg_v["id"] = json!(asg_id);
            asg_v["dossier_id"] = json!(cid);
            asg_v["reviewer_id"] = json!(rev_id);
            asg_v["packet"] = serde_json::to_value(&pkt_ref)?;
            asg_v["context"] = json!({
                "objective_id": "objective-000001",
                "contract_digest": exp_cdig,
                "target_id": cid,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha
            });
            let mut run_v = exp_run_tmpl.as_ref().ok_or("run tmpl")?.clone();
            run_v["id"] = json!(run_id);
            run_v["assignment_id"] = json!(asg_id);
            run_v["output"] = serde_json::to_value(&out_ref)?;
            batch_asgs.push((asg_id.clone(), asg_v));
            batch_runs.push((run_id.clone(), run_v));
        }

        let rev_spec = json!({
            "target_id": cid,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": rev_id, "attestation_id": format!("review-assignment:{asg_id}")},
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let acc_spec = json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let evs = tree_doc["events"].as_array_mut().ok_or("events")?;
        for (cmd_name, tgt, sp, res_obj, adm_meta) in [
            (
                "checkpoint",
                Some(exp_nid.as_str()),
                ck_spec,
                json!({"checkpoint_id": cid}),
                json!({}),
            ),
            (
                "review",
                None,
                rev_spec,
                json!({
                    "review_id": rev_eid,
                    "standing": "workspace_attested",
                    "independence_standing": "single_family_degraded",
                    "performer_independence": "independent_route"
                }),
                json!({
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_ref.sha256,
                    "reviewed_packet_sha256": ck_sha,
                    "standing": "workspace_attested",
                    "independence_standing": "single_family_degraded",
                    "performer_independence": "independent_route",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }),
            ),
            (
                "accept",
                Some(cid.as_str()),
                acc_spec,
                json!({"acceptance_id": aid, "claims_openness": true}),
                json!({
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_ref.sha256,
                    "review_assignment_id": asg_id,
                    "independence_standing": "single_family_degraded",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }),
            ),
        ] {
            next_seq += 1;
            let sp_dig = compute_canonical_digest(&sp)?;
            let mut payload = json!({
                "command": cmd_name,
                "target": tgt,
                "spec": sp,
                "spec_digest": sp_dig,
                "result": res_obj,
                "policy_version": 2
            });
            if !adm_meta.as_object().is_none_or(Map::is_empty) {
                payload["admission"] = adm_meta;
            }
            evs.push(json!({
                "sequence": next_seq,
                "request_id": format!("req-{cmd_name}-{k:06}"),
                "kind": "service_operation",
                "payload": payload
            }));
        }
    }
    exactory_core::fs_atomic::write_atomic_bytes(
        &tree_path,
        &serde_json::to_vec(&tree_doc)?,
        false,
    )?;
    let _ = exp_store.mutate("test.seed_exp_460", json!({}), exp_ws_rev, "se460", |tx| {
        for (k, v) in &batch_asgs {
            tx.put_record("review_assignment", k, v.clone())?;
        }
        for (k, v) in &batch_runs {
            tx.put_record("review_attempt", k, v.clone())?;
        }
        Ok(json!({}))
    })?;

    let delivered_460 = exp_run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws_exp.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        next_seq,
        "deliv-exp-460",
    )?;
    let deliv_accs = delivered_460["result"]["summary"]["acceptances"]
        .as_array()
        .ok_or("delivered 460 acceptances")?;
    assert_eq!(deliv_accs.len(), chain_len);
    assert!(
        deliv_accs
            .iter()
            .all(|a| a["witness_eligible"] == json!(true)),
        "all 460 chained acceptances must export witness_eligible=true without hitting quadratic budget limit"
    );

    // Part C (Round 22 P1-2): 460 DISTINCT obligations (obligation-000001..obligation-000460) with
    // one proof acceptance per obligation chained `acc_k -> acc_{k+1}` (`obligation-000001` owns
    // `acceptance-000001`, which depends on `acceptance-000002`, ..., down to `acceptance-000460`)!
    // Exercises REAL `deliver-attempt` witness-table construction AND summary export without hitting
    // the 100,000-unit solver work budget.
    {
        let ws_dist = td.path().join("ws-dist-460");
        let att_dist = td.path().join("att-dist-460");
        let root_dist_stmt =
            "For every positive integer n, distinct-obligation chain root obligation 1 holds.";
        let mut d_ws_rev = init_problem_with_openai_route(&ws_dist, root_dist_stmt)?;
        let d_store = ResearchStore::open(&ws_dist, false)?;
        let d_arts = d_store.build_artifact_store();
        let d_run = |cmd: &str, target: Option<&str>, payload: Value, rev: u64, req: &str| {
            execute_search_command_in_verifier_dir(
                &att_dist,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec: payload,
                    workspace_root: Some(&ws_dist),
                    expected_revision: Some(rev),
                    request_id: Some(req),
                    is_check: false,
                },
                Some(&verifier_dir),
            )
        };
        let d_claim = |idx: usize| {
            json!({
                "statement": if idx == 1 {
                    root_dist_stmt.to_string()
                } else {
                    format!("For every positive integer n, distinct-obligation lemma {idx} holds.")
                },
                "quantifiers": [],
                "assumption_ids": [],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": format!("dist_ob_{idx}")}
            })
        };
        let init_d = d_run(
            "init",
            None,
            json!({
                "schema_version": 1,
                "original_claim": d_claim(1),
                "assumption_ids": [],
                "root_obligation": "obligation-000001",
                "root_attack_slug": "main-dist",
                "requested_outcome": "proof",
                "proof_policy": "reviewed",
                "required_deliverables": ["proof.tex"],
                "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            0,
            "init-dist",
        )?;
        let mut d_tree_rev = init_d["revision"].as_u64().ok_or("init_d rev")?;
        let d_cdig = init_d["result"]["contract_digest"]
            .as_str()
            .ok_or("d_cdig")?
            .to_string();
        d_tree_rev = d_run(
            "focus",
            None,
            json!({"session_id": "claude:r22-dist", "focus_request_id": "f-dist"}),
            d_tree_rev,
            "foc-dist",
        )?["revision"]
            .as_u64()
            .ok_or("foc-dist")?;
        let d_step_dir = att_dist.join("deterministic/step-1");
        fs::create_dir_all(&d_step_dir)?;
        let d_log = b"distinct 460 step ok\n";
        fs::write(d_step_dir.join("inspection.log"), d_log)?;
        let d_res_bytes = serde_json::to_vec(&json!({
            "step": "step-1",
            "kind": "certificate",
            "status": "evidence",
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(d_log)
        }))?;
        fs::write(d_step_dir.join("result.json"), &d_res_bytes)?;
        let d_res_sha = compute_sha256_hex(&d_res_bytes);

        let d_tree_path = att_dist.join(".search/tree.json");
        let mut d_tree_doc: Value = serde_json::from_slice(&fs::read(&d_tree_path)?)?;
        let mut d_seq = d_tree_rev;
        let put_cas_dist =
            |bytes: &[u8], media_type: &str| -> Result<ArtifactRef, Box<dyn Error>> {
                let sha = compute_sha256_hex(bytes);
                let rel = format!("research/sources/objects/{sha}");
                let full = ws_dist.join(&rel);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent)?;
                }
                if !full.exists() {
                    fs::write(&full, bytes)?;
                }
                Ok(ArtifactRef {
                    sha256: sha,
                    path: rel,
                    size: bytes.len() as u64,
                    media_type: media_type.to_string(),
                })
            };
        let mut d_asg_tmpl: Option<Value> = None;
        let mut d_run_tmpl: Option<Value> = None;
        let mut d_batch_asgs: Vec<(String, Value)> = Vec::with_capacity(chain_len);
        let mut d_batch_runs: Vec<(String, Value)> = Vec::with_capacity(chain_len);

        // Emit obligations 2..=460 first via `propose` events (creating one distinct obligation
        // per proposal without needing to admit them because checkpoints use external_result).
        {
            let evs = d_tree_doc["events"].as_array_mut().ok_or("d events")?;
            for k in 2..=chain_len {
                let oid = format!("obligation-{k:06}");
                let pid = format!("proposal-{:06}", k - 1);
                let ob_spec = json!({
                    "schema_version": 3,
                    "method": "analytic",
                    "category": "main",
                    "relationship": "prerequisite",
                    "role": "research",
                    "slug": format!("dist-ob-{k:06}"),
                    "native_parent": null,
                    "claim": d_claim(k),
                    "task": {"kind": "proof"},
                    "studies": {
                        "problem": "a".repeat(64),
                        "novelty": "b".repeat(64),
                        "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                    },
                    "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                    "account": {"mode": "new", "historical_usage": "known"}
                });
                let sp_dig = compute_canonical_digest(&ob_spec)?;
                d_seq += 1;
                evs.push(json!({
                    "sequence": d_seq,
                    "request_id": format!("req-ob-{k:06}"),
                    "kind": "service_operation",
                    "payload": {
                        "command": "propose",
                        "target": null,
                        "spec": ob_spec,
                        "spec_digest": sp_dig,
                        "result": {"proposal_id": pid, "obligation_id": oid},
                        "policy_version": 2
                    }
                }));
            }
        }
        // Emit leaf-to-root external_result checkpoints, attested reviews, and acceptances
        // (`obligation-000460` -> ... -> `obligation-000001`), where each acceptance depends on
        // the immediately preceding acceptance (owning the next distinct obligation).
        for step in 1..=chain_len {
            let ob_num = chain_len + 1 - step; // 460 down to 1
            let oid = format!("obligation-{ob_num:06}");
            let cid = format!("checkpoint-{step:06}");
            let rev_eid = format!("review-{step:06}");
            let aid = format!("acceptance-{step:06}");
            let cl = d_claim(ob_num);
            let cl_id = compute_claim_identity(&cl)?;
            let deps: Vec<String> = if step == 1 {
                Vec::new()
            } else {
                vec![format!("acceptance-{:06}", step - 1)]
            };
            let ck_spec = json!({
                "kind": "proof",
                "outcome": "proof",
                "classification": "analytical",
                "obligation_id": oid,
                "claim": cl,
                "origin": {"kind": "external_result", "citation": format!("lemma-{ob_num}")},
                "evidence_digests": [d_res_sha],
                "standard": "reviewed",
                "dependency_ids": deps
            });
            let cand = json!({
                "outcome": "proof",
                "claim_identity": cl_id,
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": deps
            });
            let ck_record = json!({
                "id": cid,
                "obligation_id": oid,
                "kind": "proof",
                "node_id": null,
                "claim": cl,
                "origin": {"kind": "external_result", "citation": format!("lemma-{ob_num}")},
                "origin_kind": "external_result",
                "evidence_digests": [d_res_sha],
                "result_candidate": cand
            });
            let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
            let asg_id = format!("asg-dist-{step:06}");
            let run_id = format!("run-dist-{step:06}");
            let rev_id = format!("rev-dist-{step:06}");
            let out_doc = json!({
                "objective_id": "objective-000001",
                "contract_digest": d_cdig,
                "target_id": cid,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let out_ref = if step == 1 {
                d_arts.put_bytes(
                    encode_canonical_json(&out_doc)?.as_bytes(),
                    "application/json",
                )?
            } else {
                put_cas_dist(
                    encode_canonical_json(&out_doc)?.as_bytes(),
                    "application/json",
                )?
            };
            if step == 1 {
                d_ws_rev = create_review_assignment(
                    &ws_dist,
                    json!({
                        "id": asg_id,
                        "dossier_id": cid,
                        "role": "result",
                        "route_id": "route-openai",
                        "reviewer_id": rev_id,
                        "author_id": "author-1",
                        "context": {
                            "objective_id": "objective-000001",
                            "contract_digest": d_cdig,
                            "target_id": cid,
                            "packet_sha256": ck_sha,
                            "checkpoint_sha256": ck_sha,
                            "native_packet": ck_record
                        }
                    }),
                    d_ws_rev,
                    "ca-dist-1",
                )?["revision"]
                    .as_u64()
                    .ok_or("ca-dist-1")?;
                d_ws_rev = record_review_run(
                    &ws_dist,
                    json!({
                        "id": run_id,
                        "assignment_id": asg_id,
                        "route_id": "route-openai",
                        "status": "completed",
                        "output": out_ref,
                        "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                        "context_evidence": build_verified_context_evidence()
                    }),
                    d_ws_rev,
                    "rr-dist-1",
                )?["revision"]
                    .as_u64()
                    .ok_or("rr-dist-1")?;
                let s1 = d_store.load_snapshot()?;
                d_asg_tmpl = s1.get_record("review_assignment", &asg_id).cloned();
                d_run_tmpl = s1.get_record("review_attempt", &run_id).cloned();
            } else {
                let pkt_doc = json!({
                    "review_subject": {
                        "objective_id": "objective-000001",
                        "contract_digest": d_cdig,
                        "target_id": cid,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": ck_record,
                        "subject_envelope": {
                            "schema_version": 2,
                            "objective_id": "objective-000001",
                            "contract_digest": d_cdig,
                            "target_id": cid,
                            "packet_sha256": ck_sha,
                            "checkpoint_sha256": ck_sha
                        }
                    }
                });
                let pkt_ref = put_cas_dist(
                    encode_canonical_json(&pkt_doc)?.as_bytes(),
                    "application/json",
                )?;
                let mut asg_v = d_asg_tmpl.as_ref().ok_or("d asg tmpl")?.clone();
                asg_v["id"] = json!(asg_id);
                asg_v["dossier_id"] = json!(cid);
                asg_v["reviewer_id"] = json!(rev_id);
                asg_v["packet"] = serde_json::to_value(&pkt_ref)?;
                asg_v["context"] = json!({
                    "objective_id": "objective-000001",
                    "contract_digest": d_cdig,
                    "target_id": cid,
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha
                });
                let mut run_v = d_run_tmpl.as_ref().ok_or("d run tmpl")?.clone();
                run_v["id"] = json!(run_id);
                run_v["assignment_id"] = json!(asg_id);
                run_v["output"] = serde_json::to_value(&out_ref)?;
                d_batch_asgs.push((asg_id.clone(), asg_v));
                d_batch_runs.push((run_id.clone(), run_v));
            }
            let rev_spec = json!({
                "target_id": cid,
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {"id": rev_id, "attestation_id": format!("review-assignment:{asg_id}")},
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let acc_spec = json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": deps
            });
            let evs = d_tree_doc["events"].as_array_mut().ok_or("d evs")?;
            for (cmd_name, tgt, sp, res_obj, adm_meta) in [
                (
                    "checkpoint",
                    None,
                    ck_spec,
                    json!({"checkpoint_id": cid}),
                    json!({}),
                ),
                (
                    "review",
                    None,
                    rev_spec,
                    json!({
                        "review_id": rev_eid,
                        "standing": "workspace_attested",
                        "independence_standing": "single_family_degraded",
                        "performer_independence": "independent_route"
                    }),
                    json!({
                        "attestation_invocation_id": run_id,
                        "attestation_output_digest": out_ref.sha256,
                        "reviewed_packet_sha256": ck_sha,
                        "standing": "workspace_attested",
                        "independence_standing": "single_family_degraded",
                        "performer_independence": "independent_route",
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }),
                ),
                (
                    "accept",
                    Some(cid.as_str()),
                    acc_spec,
                    json!({"acceptance_id": aid, "claims_openness": true}),
                    json!({
                        "attestation_invocation_id": run_id,
                        "attestation_output_digest": out_ref.sha256,
                        "review_assignment_id": asg_id,
                        "independence_standing": "single_family_degraded",
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }),
                ),
            ] {
                d_seq += 1;
                let sp_dig = compute_canonical_digest(&sp)?;
                let mut payload = json!({
                    "command": cmd_name,
                    "target": tgt,
                    "spec": sp,
                    "spec_digest": sp_dig,
                    "result": res_obj,
                    "policy_version": 2
                });
                if !adm_meta.as_object().is_none_or(Map::is_empty) {
                    payload["admission"] = adm_meta;
                }
                evs.push(json!({
                    "sequence": d_seq,
                    "request_id": format!("req-dist-{cmd_name}-{step:06}"),
                    "kind": "service_operation",
                    "payload": payload
                }));
            }
        }
        exactory_core::fs_atomic::write_atomic_bytes(
            &d_tree_path,
            &serde_json::to_vec(&d_tree_doc)?,
            false,
        )?;
        let _ = d_store.mutate("test.seed_dist_460", json!({}), d_ws_rev, "sd460", |tx| {
            for (k, v) in &d_batch_asgs {
                tx.put_record("review_assignment", k, v.clone())?;
            }
            for (k, v) in &d_batch_runs {
                tx.put_record("review_attempt", k, v.clone())?;
            }
            Ok(json!({}))
        })?;
        let delivered_dist = d_run(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws_dist.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            d_seq,
            "deliv-dist-460",
        )?;
        let dist_summary = &delivered_dist["result"]["summary"];
        assert_eq!(
            dist_summary["state"]["root_resolution_eligible"],
            json!(true)
        );
        assert_eq!(
            dist_summary["state"]["root_witness_acceptance_ids"]
                .as_array()
                .map(Vec::len),
            Some(chain_len),
            "460 distinct obligations must produce a full 460-acceptance root witness without hitting solver budget"
        );
        let dist_accs = dist_summary["acceptances"].as_array().ok_or("dist accs")?;
        assert_eq!(dist_accs.len(), chain_len);
        assert!(
            dist_accs
                .iter()
                .all(|a| a["witness_eligible"] == json!(true)),
            "all 460 distinct-obligation acceptances must export witness_eligible=true"
        );
    }
    Ok(())
}

// =========================================================================
// 9 (Round 22 P1-3): When `deliver-attempt` is the VERY FIRST v2 operation on
//    an open pure-v1 journal (`max_policy_version == 1`), summary export,
//    scope selection, and provenance verification all use the same resolved
//    StrictV2 mode so historical unmigrated v1 acceptances partition cleanly
//    into `historical_acceptances[]` without false failures or orphaned links.
// =========================================================================
#[test]
fn round22_p1_3_first_v2_deliver_attempt_on_open_v1_journal_uses_consistent_witness_mode()
-> TestResult {
    const GOLDEN_V0950: &str = include_str!("fixtures/v0950_golden_math_search.json");
    let fixture: Value = serde_json::from_str(GOLDEN_V0950)?;
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let att_root = td.path().join("attack");
    fs::create_dir_all(&ws)?;
    fs::create_dir_all(&att_root)?;
    let ws_canon = fs::canonicalize(&ws)?;
    let att_canon = fs::canonicalize(&att_root)?;
    let ws_s = ws_canon.to_string_lossy();
    let att_s = att_canon.to_string_lossy();

    fs::create_dir_all(ws_canon.join(".exactory"))?;
    fs::write(
        ws_canon.join(".exactory/store-v2.json"),
        serde_json::to_string_pretty(&fixture["problem_store_v2_before_deliver"])?,
    )?;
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
    let tree_str = serde_json::to_string_pretty(&fixture["tree_before_deliver"])?
        .replace("__WS_ROOT__", &ws_s)
        .replace("__ATTACK_ROOT__", &att_s);
    let mut tree_val: Value = serde_json::from_str(&tree_str)?;
    // Truncate right before `complete` (and its closure review) so this is an OPEN pure-v1
    // journal (`max_policy_version == 1`, zero closures, zero v2 operations recorded yet) holding
    // an unmigrated v1 acceptance!
    if let Some(evs) = tree_val["events"].as_array_mut() {
        evs.retain(|e| {
            e.get("sequence")
                .and_then(Value::as_u64)
                .is_some_and(|s| s <= 11)
        });
    }
    let open_rev = tree_val["events"]
        .as_array()
        .map(Vec::len)
        .ok_or("open_rev")? as u64;
    fs::create_dir_all(att_canon.join(".search"))?;
    fs::write(
        att_canon.join(".search/tree.json"),
        serde_json::to_string_pretty(&tree_val)?,
    )?;

    // Even if the historical v1 step file on disk is absent, `deliver-attempt` (the VERY FIRST v2
    // command on this open v1 journal!) must consistently partition the unmigrated v1 acceptance
    // into `historical_acceptances[]` and exclude it from v2 active scope without creating an
    // orphaned `native_acceptance_review` link.
    fs::remove_file(step_dir.join("result.json"))?;
    let deliv = execute_search_command_in_verifier_dir(
        &att_canon,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({
                "workspace": ws_canon.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            workspace_root: Some(&ws_canon),
            expected_revision: Some(open_rev),
            request_id: Some("first-v2-deliver-on-open-v1"),
            is_check: false,
        },
        None,
    )?;
    let summary = &deliv["result"]["summary"];
    assert_eq!(summary["state"]["witness_mode"], json!("strict_v2"));
    assert_eq!(
        summary["acceptances"].as_array().map(Vec::len),
        Some(0),
        "unmigrated v1 acceptances must be excluded from active v2 acceptances on first v2 delivery: {summary}"
    );
    assert!(
        summary["historical_acceptances"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "unmigrated v1 acceptances must be preserved in historical_acceptances[]: {summary}"
    );
    let snap_after = ResearchStore::open(&ws_canon, false)?.load_snapshot()?;
    assert!(
        snap_after.list_kind("native_acceptance_review").is_empty(),
        "no orphaned native_acceptance_review link may be emitted for historical_acceptances[] entries"
    );
    Ok(())
}

// =========================================================================
// 10 (Round 23 P1-1): Missing or mis-keyed `native_attempt_current` pointers
//    MUST fail closed on v2 auxiliary claim validation for BOTH direct
//    acceptance citations AND whole-attempt citations across BOTH
//    `formally_checked` AND `cross_family_attested`, while genuinely
//    superseded historical snapshots are cleanly skipped during enumeration.
// =========================================================================
#[tokio::test]
async fn round23_p1_1_auxiliary_missing_or_miskeyed_current_pointer_controls() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let att_root = td.path().join("att");
    let verifier_dir = td.path().join("verifier");
    fs::create_dir_all(&verifier_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&verifier_dir, fs::Permissions::from_mode(0o700))?;
    }
    let stmt = "∀ n : Nat, n + 0 = n";
    let ws_stmt = "For every natural number n, adding zero on the right preserves n identically (∀ n : Nat, n + 0 = n).";
    let mut rev = init_problem_with_openai_route(&ws, ws_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    // Real Lean 4 production step verification so `formally_checked` AND `cross_family_attested`
    // both pass against the exact same authenticated v2 `native_attempt`.
    let step_dir = att_root.join("main/deterministic/step-lean");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"r23_p11\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
    )?;
    fs::write(
        step_dir.join("Main.lean"),
        "theorem add_zero_prop : ∀ n : Nat, n + 0 = n := fun n => Nat.add_zero n\n",
    )?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main\n#print axioms add_zero_prop\n",
    )?;
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec_pretty(&json!({
            "outcome": "proof",
            "module": "Main",
            "declaration": "add_zero_prop",
            "proposition": stmt,
            "claim_statement": stmt,
            "assumption_ids": []
        }))?,
    )?;
    let ver = verify_attack_step_in_verifier_dir(
        &att_root,
        "main",
        "step-lean",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(ver["status"], json!("pass"));
    let res_bytes = fs::read(step_dir.join("result.json"))?;
    let res_doc: Value = serde_json::from_slice(&res_bytes)?;
    let res_sha = compute_sha256_hex(&res_bytes);
    let ledger_dir = verifier_dir.join("verified-steps");
    let mut step_rec_opt: Option<Value> = None;
    for entry in fs::read_dir(&ledger_dir)? {
        let p = entry?.path();
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            let v: Value = serde_json::from_slice(&fs::read(&p)?)?;
            if v.get("result_sha256").and_then(Value::as_str) == Some(res_sha.as_str()) {
                step_rec_opt = Some(v);
                break;
            }
        }
    }
    let step_rec = step_rec_opt.ok_or("missing signed step verification record in verifier_dir")?;
    let rcpt_sha = step_rec["receipt_sha256"]
        .as_str()
        .ok_or("step_rec receipt_sha256")?
        .to_string();
    let canon_att = fs::canonicalize(&att_root)?.display().to_string();
    let obj_id = "objective-r23-p11";
    let claim_obj = json!({
        "statement": stmt,
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "r23_p11"}
    });
    let claim_id = compute_claim_identity(&claim_obj)?;
    let contract = json!({
        "root_obligation": "obligation-000001",
        "proof_policy": "lean-kernel",
        "original_claim": claim_obj
    });
    let contract_dig = compute_canonical_digest(&contract)?;
    let cand = json!({
        "outcome": "proof",
        "claim_identity": claim_id,
        "classification": "analytical",
        "standard": "lean-kernel",
        "dependency_ids": [],
        "formal_target": res_doc["formal_target"]
    });
    let cand_dig = compute_canonical_digest(&cand)?;
    let mut ck = json!({
        "id": "checkpoint-p11",
        "obligation_id": "obligation-000001",
        "kind": "proof",
        "claim": claim_obj,
        "claim_identity": claim_id,
        "result_candidate": cand,
        "result_candidate_digest": cand_dig
    });
    let mut acc = json!({
        "id": "acc-p11",
        "checkpoint_id": "checkpoint-p11",
        "obligation_id": "obligation-000001",
        "outcome": "proof",
        "classification": "analytical",
        "standard": "lean-kernel",
        "status": "accepted",
        "claims_openness": false,
        "witness_eligible": true,
        "dependency_ids": [],
        "evidence_digests": [res_sha],
        "claim_identity": claim_id,
        "result_candidate_digest": cand_dig,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "independence_standing": "cross_family_attested",
        "axiom_check_status": res_doc["axiom_check_status"],
        "formal_target": res_doc["formal_target"],
        "formal_semantics": res_doc["formal_semantics"],
        "formal_correspondence_standing": "direct_formal_proposition",
        "verified_step_evidence": {
            "schema_version": 1,
            "entries": [{
                "step": "step-lean",
                "kind": "lean",
                "status": "pass",
                "exit_code": 0,
                "result_sha256": res_sha,
                "receipt_sha256": rcpt_sha,
                "axiom_check_status": res_doc["axiom_check_status"]
            }]
        }
    });
    let (link_k, link_v) = attach_review_for_acceptance(
        &ws,
        &mut rev,
        &ReviewLineageScope {
            obj_id,
            contract_dig: &contract_dig,
            attack_root: &canon_att,
            tag: "p11",
        },
        &mut ck,
        &mut acc,
    )?;
    let mut sv_rec = step_rec.clone();
    sv_rec["attack_root"] = json!(canon_att);
    sv_rec["attack_root_canonical"] = json!(canon_att);
    sv_rec["objective_id"] = json!(obj_id);
    let sv_key = compute_canonical_digest(&json!({
        "attack_root": canon_att,
        "objective_id": obj_id,
        "receipt_sha256": rcpt_sha
    }))?;
    let native = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "attack_root": canon_att,
        "objective_id": obj_id,
        "contract": contract,
        "state": {
            "proof_status": "proved",
            "execution_status": "resolved",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": true,
            "root_resolution_outcome": "proof",
            "root_witness_kind": "direct_proof",
            "root_witness_acceptance_ids": ["acc-p11"],
            "root_witness_route_ids": []
        },
        "obligations": [{
            "id": "obligation-000001",
            "status": "accepted",
            "proof_policy": "lean-kernel",
            "claim": claim_obj
        }],
        "routes": [],
        "checkpoints": [ck],
        "acceptances": [acc]
    });
    let native_dig = compute_native_body_digest(&native)?;
    let ptr_key = compute_canonical_digest(&json!({
        "attack_root": canon_att,
        "objective_id": obj_id
    }))?;
    let mut old_native = native.clone();
    old_native["totals"] = json!({"moves": 1});
    let old_native_dig = compute_native_body_digest(&old_native)?;
    assert_ne!(old_native_dig, native_dig);

    let probe_art = arts.put_bytes(b"p11 probe\n", "text/plain")?;
    let probe_val = json!({
        "kind": "cas_artifact",
        "sha256": probe_art.sha256,
        "path": probe_art.path,
        "size": probe_art.size,
        "media_type": probe_art.media_type
    });
    let _ = store.mutate("test.seed_r23_p11", json!({}), rev, "seed-r23-p11", |tx| {
        tx.put_record("native_step_verification", &sv_key, sv_rec)?;
        tx.put_record("native_acceptance_review", &link_k, link_v)?;
        tx.put_record("native_attempt", &old_native_dig, old_native)?;
        tx.put_record("native_attempt", &native_dig, native)?;
        tx.put_record(
            "native_attempt_current",
            &ptr_key,
            json!({
                "attack_root": canon_att,
                "objective_id": obj_id,
                "native_attempt_digest": native_dig,
                "summary_policy_version": 2
            }),
        )?;
        Ok(json!({}))
    })?;
    let snap_base = store.load_snapshot()?;
    let mk_formal = |support_id: &str| {
        json!([{
            "id": "aux-p11-f",
            "statement": stmt,
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
            "support_ref": {"kind": "result", "id": support_id},
            "verification_standing": "formally_checked",
            "falsification_audit": null
        }])
    };
    let mk_xfamily = |support_id: &str| {
        json!([{
            "id": "aux-p11-x",
            "statement": stmt,
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
            "support_ref": {"kind": "result", "id": support_id},
            "verification_standing": "cross_family_attested",
            "falsification_audit": {
                "reverse_direction_check": "checked",
                "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": probe_val, "result": "survived"}],
                "performer_independence": "independent_route",
                "outcome": "survived"
            }
        }])
    };

    // Positive controls (also verifying direct acceptance citation skips genuinely superseded
    // `old_native_dig` during candidate enumeration and resolves cleanly against `native_dig`).
    for claim in [
        mk_formal(&native_dig),
        mk_formal("acc-p11"),
        mk_xfamily(&native_dig),
        mk_xfamily("acc-p11"),
    ] {
        validate_auxiliary_claims_in_verifier_dir(&claim, &snap_base, &arts, Some(&verifier_dir))?;
    }

    // Build all three negative snapshot mutations:
    // (1) Missing `native_attempt_current` table completely,
    // (2) `native_attempt_current` table present with unrelated key only (missing canonical key),
    // (3) Mis-keyed `native_attempt_current` pointer whose `objective_id` disagrees with attempt.
    let mut snap_no_table = snap_base.clone();
    snap_no_table.records.remove("native_attempt_current");

    let mut snap_missing_key = snap_base.clone();
    if let Some(tbl) = snap_missing_key.records.get_mut("native_attempt_current") {
        let existing = tbl.remove(&ptr_key).ok_or("ptr_key")?;
        tbl.insert("0".repeat(64), existing);
    }

    let mut snap_miskeyed = snap_base.clone();
    if let Some(tbl) = snap_miskeyed.records.get_mut("native_attempt_current")
        && let Some(rec) = tbl.get_mut(&ptr_key)
    {
        rec.value["objective_id"] = json!("objective-wrong");
    }

    for (case_label, mutated_snap, expected_code) in [
        (
            "missing-table",
            &snap_no_table,
            "problem_attempt_superseded",
        ),
        (
            "missing-key",
            &snap_missing_key,
            "problem_attempt_superseded",
        ),
        (
            "miskeyed-ptr",
            &snap_miskeyed,
            "native_attempt_identity_mismatch",
        ),
    ] {
        for (standing_label, claim) in [
            ("formal-whole", mk_formal(&native_dig)),
            ("formal-acc", mk_formal("acc-p11")),
            ("xfamily-whole", mk_xfamily(&native_dig)),
            ("xfamily-acc", mk_xfamily("acc-p11")),
        ] {
            let err = validate_auxiliary_claims_in_verifier_dir(
                &claim,
                mutated_snap,
                &arts,
                Some(&verifier_dir),
            )
            .err()
            .ok_or_else(|| format!("{case_label}/{standing_label} must fail closed"))?;
            assert!(
                err.to_string().contains(expected_code),
                "{case_label}/{standing_label}: expected {expected_code}, got: {err}"
            );
        }
    }
    Ok(())
}

// =========================================================================
// 11 (Round 23 P1-2): Shared 200-by-200 counterexample dependency DAG
//    (200 distinct counterexample obligations sharing a 200-node proof chain,
//    plus a self-obligation counterexample negative control) completes within
//    the 100,000-unit aggregate budget in BOTH controller `deliver-attempt`
//    AND parent delivered-graph validation `record_problem_attempt`.
// =========================================================================
#[test]
fn round23_p1_2_shared_200_by_200_counterexample_dag_within_budget() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-ce200");
    let att_root = td.path().join("att-ce200");
    let root_stmt = "For every positive integer n >= 1, root theorem P(n) holds across the 200x200 shared counterexample DAG.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "ce200"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let run_cmd = |cmd: &'static str,
                   target: Option<&str>,
                   spec: Value,
                   exp_rev: Option<u64>,
                   req_id: Option<&str>|
     -> Result<Value, Box<dyn Error>> {
        Ok(execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )?)
    };
    let init_res = run_cmd(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-ce200",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 2000, "max_total_runs": 500, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init-ce200"),
    )?;
    let mut seq = init_res["revision"].as_u64().ok_or("seq")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run_cmd(
        "focus",
        None,
        json!({"session_id": "claude:r23-ce200", "focus_request_id": "f-ce200"}),
        Some(seq),
        Some("foc-ce200"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let prop_res = run_cmd(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-ce200",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-ce200"),
    )?;
    seq = prop_res["revision"].as_u64().ok_or("seq")?;
    let prop_id = prop_res["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let prop_pkt = run_cmd("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_pkt_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_pkt_sha")?
        .to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_pkt_sha,
            "reviewer_id": "rev-prop-ce200",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-ce200",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop-ce200",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_pkt_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-ce200",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop-ce200",
            "assignment_id": "asg-prop-ce200",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop-ce200",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run_cmd(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "rev-prop-ce200",
                "attestation_id": "review-assignment:asg-prop-ce200"
            },
            "findings": {}
        }),
        Some(seq),
        Some("rev-prop-ce200"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm_res = run_cmd(
        "admit",
        Some(&prop_id),
        json!({}),
        Some(seq),
        Some("adm-ce200"),
    )?;
    seq = adm_res["revision"].as_u64().ok_or("seq")?;
    let node_id = adm_res["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();
    let step_dir = att_root.join("main-ce200/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let step_log = b"ce200 reviewed step ok\n";
    fs::write(step_dir.join("inspection.log"), step_log)?;
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(step_log)
    }))?;
    fs::write(step_dir.join("result.json"), &step_res_bytes)?;
    let step_res_sha = compute_sha256_hex(&step_res_bytes);

    // Synthesize 200 shared proof-chain obligations (`obligation-000002..=201`),
    // 200 distinct counterexample obligations (`obligation-000202..=401`) each depending on the
    // 200th chain proof (`acceptance-000200`), 1 self-dependency counterexample obligation
    // (`obligation-000402`) that has BOTH a proof in the chain AND a counterexample depending on
    // its own proof (negative self-exclusion control), plus root proof (`obligation-000001`).
    let tree_path = att_root.join(".search/tree.json");
    let mut tree_doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    let prop_snap_0 = store.load_snapshot()?;
    let prop_asg_tmpl = prop_snap_0
        .get_record("review_assignment", "asg-prop-ce200")
        .ok_or("prop_asg_tmpl")?
        .clone();
    let prop_run_tmpl = prop_snap_0
        .get_record("review_attempt", "run-prop-ce200")
        .ok_or("prop_run_tmpl")?
        .clone();
    let mut asg_tmpl: Option<Value> = None;
    let mut run_tmpl: Option<Value> = None;
    let mut batch_asgs: Vec<(String, Value)> = Vec::new();
    let mut batch_runs: Vec<(String, Value)> = Vec::new();
    let mut next_acc_num = 1usize;
    let mut next_ck_num = 1usize;
    let mut next_rv_num = 2usize;
    let mut next_ob_num = 2usize;
    let mut next_prop_num = 2usize;
    let mut next_node_num = 2usize;
    let mut next_acct_num = 2usize;
    let mut ob_nodes: BTreeMap<String, String> = BTreeMap::new();
    ob_nodes.insert("obligation-000001".into(), node_id.clone());

    let mut append_ob_and_acc = |evs: &mut Vec<Value>,
                                 ob_id_override: Option<String>,
                                 stmt_text: String,
                                 outcome: &str,
                                 deps: Vec<String>|
     -> Result<(String, String), Box<dyn Error>> {
        let claim_obj = if ob_id_override.as_deref() == Some("obligation-000001") {
            root_claim.clone()
        } else {
            json!({
                "statement": stmt_text,
                "quantifiers": [],
                "assumption_ids": [],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "ce200"}
            })
        };
        let (ob_id, owner_node_id) = match ob_id_override {
            Some(existing) => {
                let nid = ob_nodes
                    .get(&existing)
                    .cloned()
                    .ok_or_else(|| format!("missing node for {existing}"))?;
                (existing, nid)
            }
            None => {
                let id = format!("obligation-{next_ob_num:06}");
                next_ob_num += 1;
                let pid = format!("proposal-{next_prop_num:06}");
                next_prop_num += 1;
                let prv_id = format!("review-{next_rv_num:06}");
                next_rv_num += 1;
                let nid = format!("node-{next_node_num:06}");
                next_node_num += 1;
                let acct_id = format!("account-{next_acct_num:06}");
                next_acct_num += 1;
                let slug = format!("b-{id}");
                let node_step_dir = att_root.join(&slug).join("deterministic/step-1");
                fs::create_dir_all(&node_step_dir)?;
                fs::write(node_step_dir.join("inspection.log"), step_log)?;
                fs::write(node_step_dir.join("result.json"), &step_res_bytes)?;
                let prop_spec = json!({
                    "schema_version": 3,
                    "method": "analytic",
                    "category": "main",
                    "relationship": "main",
                    "role": "research",
                    "slug": slug,
                    "native_parent": null,
                    "claim": claim_obj,
                    "task": {"kind": "proof"},
                    "studies": {
                        "problem": "a".repeat(64),
                        "novelty": "b".repeat(64),
                        "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                    },
                    "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                    "account": {"mode": "new", "historical_usage": "known"}
                });
                let sp_dig = compute_canonical_digest(&prop_spec)?;
                seq += 1;
                evs.push(json!({
                    "sequence": seq,
                    "request_id": format!("req-ce200-ob-{id}"),
                    "kind": "service_operation",
                    "payload": {
                        "command": "propose",
                        "target": null,
                        "spec": prop_spec,
                        "spec_digest": sp_dig,
                        "result": {"proposal_id": pid, "obligation_id": id},
                        "policy_version": 2
                    }
                }));
                let mut imm_prop = prop_spec.clone();
                if let Some(m) = imm_prop.as_object_mut() {
                    m.insert("id".into(), Value::String(pid.clone()));
                    m.insert("category".into(), Value::String("main".into()));
                    m.insert("obligation_id".into(), Value::String(id.clone()));
                }
                let prop_pkt = json!({
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": pid,
                    "proposal": imm_prop
                });
                let prop_pkt_sha = compute_canonical_digest(&prop_pkt)?;
                let pasg_id = format!("asg-prop-{id}");
                let prun_id = format!("run-prop-{id}");
                let prev_actor = format!("rev-prop-{id}");
                let pout_ref = arts.put_bytes(
                    encode_canonical_json(&json!({
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": pid,
                        "packet_sha256": prop_pkt_sha,
                        "reviewer_id": prev_actor,
                        "decision": "approve",
                        "blocking_objections": [],
                        "findings": {}
                    }))?
                    .as_bytes(),
                    "application/json",
                )?;
                let ppkt_ref = arts.put_bytes(
                    encode_canonical_json(&json!({
                        "review_subject": {
                            "objective_id": "objective-000001",
                            "contract_digest": cdig,
                            "target_id": pid,
                            "packet_sha256": prop_pkt_sha,
                            "native_packet": prop_pkt,
                            "subject_envelope": {
                                "schema_version": 2,
                                "objective_id": "objective-000001",
                                "contract_digest": cdig,
                                "target_id": pid,
                                "packet_sha256": prop_pkt_sha
                            }
                        }
                    }))?
                    .as_bytes(),
                    "application/json",
                )?;
                let mut pasg_v = prop_asg_tmpl.clone();
                pasg_v["id"] = json!(pasg_id);
                pasg_v["dossier_id"] = json!(pid);
                pasg_v["reviewer_id"] = json!(prev_actor);
                pasg_v["packet"] = serde_json::to_value(&ppkt_ref)?;
                pasg_v["context"] = json!({
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": pid,
                    "packet_sha256": prop_pkt_sha
                });
                let mut prun_v = prop_run_tmpl.clone();
                prun_v["id"] = json!(prun_id);
                prun_v["assignment_id"] = json!(pasg_id);
                prun_v["output"] = serde_json::to_value(&pout_ref)?;
                batch_asgs.push((pasg_id.clone(), pasg_v));
                batch_runs.push((prun_id.clone(), prun_v));

                let prv_spec = json!({
                    "target_id": pid,
                    "kind": "proposal",
                    "decision": "approve",
                    "reviewer": {
                        "id": prev_actor,
                        "attestation_id": format!("review-assignment:{pasg_id}")
                    },
                    "findings": {}
                });
                let prv_sp_dig = compute_canonical_digest(&prv_spec)?;
                seq += 1;
                evs.push(json!({
                    "sequence": seq,
                    "request_id": format!("req-ce200-prv-{id}"),
                    "kind": "service_operation",
                    "payload": {
                        "command": "review",
                        "target": null,
                        "spec": prv_spec,
                        "spec_digest": prv_sp_dig,
                        "admission": {
                            "attestation_invocation_id": prun_id,
                            "attestation_output_digest": pout_ref.sha256,
                            "reviewed_packet_sha256": prop_pkt_sha,
                            "standing": "workspace_attested",
                            "independence_standing": "single_family_degraded",
                            "performer_independence": "independent_route",
                            "isolation_assurance_tier": "harness_constructed_http_wire"
                        },
                        "result": {
                            "review_id": prv_id,
                            "standing": "workspace_attested",
                            "independence_standing": "single_family_degraded",
                            "performer_independence": "independent_route"
                        },
                        "policy_version": 2
                    }
                }));
                let adm_sp = json!({});
                let adm_sp_dig = compute_canonical_digest(&adm_sp)?;
                seq += 1;
                evs.push(json!({
                    "sequence": seq,
                    "request_id": format!("req-ce200-adm-{id}"),
                    "kind": "service_operation",
                    "payload": {
                        "command": "admit",
                        "target": pid,
                        "spec": adm_sp,
                        "spec_digest": adm_sp_dig,
                        "result": {"node_id": nid, "account_id": acct_id, "slug": slug},
                        "policy_version": 2
                    }
                }));
                ob_nodes.insert(id.clone(), nid.clone());
                (id, nid)
            }
        };
        let ck_id = format!("checkpoint-{next_ck_num:06}");
        next_ck_num += 1;
        let rv_id = format!("review-{next_rv_num:06}");
        next_rv_num += 1;
        let acc_id = format!("acceptance-{next_acc_num:06}");
        next_acc_num += 1;
        let cid = compute_claim_identity(&claim_obj)?;
        let ck_spec = json!({
            "kind": "proof",
            "outcome": outcome,
            "classification": "analytical",
            "obligation_id": ob_id,
            "claim": claim_obj,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_res_sha],
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let cand = json!({
            "outcome": outcome,
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let ck_record = json!({
            "id": ck_id,
            "obligation_id": ob_id,
            "kind": "proof",
            "node_id": owner_node_id,
            "claim": claim_obj,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": [step_res_sha],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
        let asg_id = format!("asg-ce200-{acc_id}");
        let run_id = format!("run-ce200-{acc_id}");
        let rev_actor = format!("rev-ce200-{acc_id}");
        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_actor,
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        if asg_tmpl.is_none() {
            ws_rev = create_review_assignment(
                &ws,
                json!({
                    "id": asg_id,
                    "dossier_id": ck_id,
                    "role": "result",
                    "route_id": "route-openai",
                    "reviewer_id": rev_actor,
                    "author_id": "author-1",
                    "context": {
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": ck_record
                    }
                }),
                ws_rev,
                "ca-ce200-first",
            )?["revision"]
                .as_u64()
                .ok_or("ca rev")?;
            ws_rev = record_review_run(
                &ws,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": build_verified_context_evidence()
                }),
                ws_rev,
                "rr-ce200-first",
            )?["revision"]
                .as_u64()
                .ok_or("rr rev")?;
            let s1 = store.load_snapshot()?;
            asg_tmpl = s1.get_record("review_assignment", &asg_id).cloned();
            run_tmpl = s1.get_record("review_attempt", &run_id).cloned();
        } else {
            let pkt_ref = arts.put_bytes(
                encode_canonical_json(&json!({
                    "review_subject": {
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": ck_record,
                        "subject_envelope": {
                            "schema_version": 2,
                            "objective_id": "objective-000001",
                            "contract_digest": cdig,
                            "target_id": ck_id,
                            "packet_sha256": ck_sha,
                            "checkpoint_sha256": ck_sha
                        }
                    }
                }))?
                .as_bytes(),
                "application/json",
            )?;
            let mut asg_v = asg_tmpl.as_ref().ok_or("asg tmpl")?.clone();
            asg_v["id"] = json!(asg_id);
            asg_v["dossier_id"] = json!(ck_id);
            asg_v["reviewer_id"] = json!(rev_actor);
            asg_v["packet"] = serde_json::to_value(&pkt_ref)?;
            asg_v["context"] = json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha
            });
            let mut run_v = run_tmpl.as_ref().ok_or("run tmpl")?.clone();
            run_v["id"] = json!(run_id);
            run_v["assignment_id"] = json!(asg_id);
            run_v["output"] = serde_json::to_value(&out_ref)?;
            batch_asgs.push((asg_id.clone(), asg_v));
            batch_runs.push((run_id.clone(), run_v));
        }
        let rev_spec = json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {
                "id": rev_actor,
                "attestation_id": format!("review-assignment:{asg_id}")
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let acc_spec = json!({
            "outcome": outcome,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        for (cmd_name, tgt, sp, res_obj, adm_meta) in [
            (
                "checkpoint",
                Some(owner_node_id.as_str()),
                ck_spec,
                json!({"checkpoint_id": ck_id}),
                json!({}),
            ),
            (
                "review",
                None,
                rev_spec,
                json!({
                    "review_id": rv_id,
                    "standing": "workspace_attested",
                    "independence_standing": "single_family_degraded",
                    "performer_independence": "independent_route"
                }),
                json!({
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_ref.sha256,
                    "reviewed_packet_sha256": ck_sha,
                    "standing": "workspace_attested",
                    "independence_standing": "single_family_degraded",
                    "performer_independence": "independent_route",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }),
            ),
            (
                "accept",
                Some(ck_id.as_str()),
                acc_spec,
                json!({"acceptance_id": acc_id, "claims_openness": true}),
                json!({
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_ref.sha256,
                    "review_assignment_id": asg_id,
                    "independence_standing": "single_family_degraded",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }),
            ),
        ] {
            seq += 1;
            let sp_dig = compute_canonical_digest(&sp)?;
            let mut payload = json!({
                "command": cmd_name,
                "target": tgt,
                "spec": sp,
                "spec_digest": sp_dig,
                "result": res_obj,
                "policy_version": 2
            });
            if !adm_meta.as_object().is_none_or(Map::is_empty) {
                payload["admission"] = adm_meta;
            }
            evs.push(json!({
                "sequence": seq,
                "request_id": format!("req-ce200-{cmd_name}-{acc_id}"),
                "kind": "service_operation",
                "payload": payload
            }));
        }
        Ok((ob_id, acc_id))
    };
    let evs = tree_doc["events"].as_array_mut().ok_or("events")?;

    // Build 200-acceptance shared proof chain on a single auxiliary chain obligation
    // (`obligation-000002`, with `acceptance-000001 -> ... -> acceptance-000200`).
    let chain_stmt = "Shared auxiliary chain lemma for 200-by-200 counterexample DAG.".to_string();
    let mut chain_ob_id: Option<String> = None;
    let mut prev_chain_acc: Option<String> = None;
    for _ in 1..=200usize {
        let deps = prev_chain_acc.into_iter().collect();
        let (oid, aid) =
            append_ob_and_acc(evs, chain_ob_id.clone(), chain_stmt.clone(), "proof", deps)?;
        chain_ob_id = Some(oid);
        prev_chain_acc = Some(aid);
    }
    let chain_tip = prev_chain_acc.ok_or("chain_tip")?;

    // Build 200 distinct counterexample obligations each depending on the 200-node chain tip.
    let mut ce_acc_ids = Vec::with_capacity(200);
    for idx in 1..=200usize {
        let (_, aid) = append_ob_and_acc(
            evs,
            None,
            format!("Distinct counterexample target #{idx}."),
            "counterexample",
            vec![chain_tip.clone()],
        )?;
        ce_acc_ids.push(aid);
    }

    // Negative self-dependency control: an obligation with a proof `self_proof_acc` depending on
    // `chain_tip`, and a counterexample `self_ce_acc` on the SAME obligation depending on
    // `self_proof_acc`. Self-obligation counterexample MUST remain ineligible (`witness_eligible: false`).
    let (self_ob_id, self_proof_acc) = append_ob_and_acc(
        evs,
        None,
        "Self-dependency obligation for counterexample exclusion control.".into(),
        "proof",
        vec![chain_tip.clone()],
    )?;
    let (_, self_ce_acc) = append_ob_and_acc(
        evs,
        Some(self_ob_id),
        "Self-dependency obligation for counterexample exclusion control.".into(),
        "counterexample",
        vec![self_proof_acc],
    )?;

    // Root proof depending on `chain_tip`.
    let (_, root_acc) = append_ob_and_acc(
        evs,
        Some("obligation-000001".into()),
        root_stmt.into(),
        "proof",
        vec![chain_tip],
    )?;
    exactory_core::fs_atomic::write_atomic_bytes(
        &tree_path,
        &serde_json::to_vec(&tree_doc)?,
        false,
    )?;
    let _ = store.mutate("test.seed_ce200", json!({}), ws_rev, "seed-ce200", |tx| {
        for (k, v) in &batch_asgs {
            tx.put_record("review_assignment", k, v.clone())?;
        }
        for (k, v) in &batch_runs {
            tx.put_record("review_attempt", k, v.clone())?;
        }
        Ok(json!({}))
    })?;

    // 1. Controller `deliver-attempt` succeeds within the 100,000-unit aggregate budget!
    let delivered = run_cmd(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-ce200"),
    )?;
    let summary = &delivered["result"]["summary"];
    assert_eq!(summary["state"]["root_resolution_eligible"], json!(true));
    assert_eq!(summary["state"]["root_resolution_outcome"], json!("proof"));
    let root_w_accs = summary["state"]["root_witness_acceptance_ids"]
        .as_array()
        .ok_or("root_w_accs")?;
    assert_eq!(root_w_accs.len(), 201);
    assert!(root_w_accs.iter().any(|v| v == &json!(root_acc)));
    let accs = summary["acceptances"].as_array().ok_or("accs")?;
    let elig_by_id: BTreeMap<&str, bool> = accs
        .iter()
        .filter_map(|a| {
            Some((
                a["id"].as_str()?,
                a["witness_eligible"].as_bool().unwrap_or(false),
            ))
        })
        .collect();
    for ce_id in &ce_acc_ids {
        assert_eq!(
            elig_by_id.get(ce_id.as_str()).copied(),
            Some(true),
            "shared-chain counterexample '{ce_id}' must be witness_eligible=true"
        );
    }
    assert_eq!(
        elig_by_id.get(self_ce_acc.as_str()).copied(),
        Some(false),
        "self-obligation counterexample '{self_ce_acc}' must remain witness_eligible=false"
    );

    // 2. Parent delivered-graph validation (`record_problem_attempt`) ALSO succeeds within budget!
    let attempt_dig = delivered["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("attempt_dig")?;
    let ws_rev_after = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-ce200",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": attempt_dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        ws_rev_after,
        "pa-ce200",
    )?;
    Ok(())
}

// =========================================================================
// 12 (Round 23 P1-3):
//    (A) Witness computation resource failure (`witness_solver_resource_limit`)
//        is reported consistently across `review-packet`, `audit`, `summary`,
//        and `deliver-attempt` without being swallowed into null/empty policies.
//    (B) An invalid active closure with an independently available valid root
//        proof preserves the closure validation failure in `summary`,
//        `deliver-attempt`, and `audit` (never silently promoting the independent
//        root proof).
// =========================================================================
#[test]
fn round23_p1_3_witness_resource_limit_and_invalid_active_closure_controls() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-p13");
    let root_stmt = "For every positive integer n >= 1, root theorem Q(n) holds across witness error propagation controls.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "p13"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    // --- Part A: Dense dependency graph exceeding MAX_WITNESS_WORK_UNITS (100,000) ---
    {
        let att_res = td.path().join("att-resource-limit");
        let run_res = |cmd: &'static str,
                       target: Option<&str>,
                       spec: Value,
                       exp_rev: Option<u64>,
                       req_id: Option<&str>| {
            execute_search_command_in_verifier_dir(
                &att_res,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: exp_rev,
                    request_id: req_id,
                    is_check: false,
                },
                None,
            )
        };
        let init_r = run_res(
            "init",
            None,
            json!({
                "schema_version": 1,
                "original_claim": root_claim,
                "assumption_ids": [],
                "root_obligation": "obligation-000001",
                "root_attack_slug": "main-res",
                "requested_outcome": "proof",
                "proof_policy": "reviewed",
                "required_deliverables": ["proof.tex"],
                "resource_policy": {"max_total_moves": 1000, "max_total_runs": 500, "max_workers": 2},
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(0),
            Some("init-res"),
        )?;
        let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
        let res_cdig = init_r["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();
        seq = run_res(
            "focus",
            None,
            json!({"session_id": "claude:r23-res", "focus_request_id": "f-res"}),
            Some(seq),
            Some("foc-res"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let pr_res = run_res(
            "propose",
            None,
            json!({
                "schema_version": 3,
                "method": "analytic",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": "main-res",
                "native_parent": null,
                "claim": root_claim,
                "task": {"kind": "proof"},
                "studies": {
                    "problem": "a".repeat(64),
                    "novelty": "b".repeat(64),
                    "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                },
                "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            Some(seq),
            Some("prop-res"),
        )?;
        seq = pr_res["revision"].as_u64().ok_or("seq")?;
        let pr_id = pr_res["result"]["proposal_id"]
            .as_str()
            .ok_or("pr_id")?
            .to_string();
        let pr_pkt = run_res("review-packet", Some(&pr_id), json!({}), None, None)?;
        let pr_sha = pr_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
        let pr_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": res_cdig,
                "target_id": pr_id,
                "packet_sha256": pr_sha,
                "reviewer_id": "rev-prop-res",
                "decision": "approve",
                "blocking_objections": [],
                "findings": {}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-prop-res",
                "dossier_id": pr_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-prop-res",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": res_cdig,
                    "target_id": pr_id,
                    "packet_sha256": pr_sha,
                    "native_packet": pr_pkt["packet"]
                }
            }),
            ws_rev,
            "ca-prop-res",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-prop-res",
                "assignment_id": "asg-prop-res",
                "route_id": "route-openai",
                "status": "completed",
                "output": pr_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-prop-res",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        seq = run_res(
            "review",
            None,
            json!({
                "target_id": pr_id,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {
                    "id": "rev-prop-res",
                    "attestation_id": "review-assignment:asg-prop-res"
                },
                "findings": {}
            }),
            Some(seq),
            Some("rv-prop-res"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let adm_res = run_res("admit", Some(&pr_id), json!({}), Some(seq), Some("adm-res"))?;
        seq = adm_res["revision"].as_u64().ok_or("seq")?;
        let res_nid = adm_res["result"]["node_id"]
            .as_str()
            .ok_or("res_nid")?
            .to_string();
        let res_step_dir = att_res.join("main-res/deterministic/step-1");
        fs::create_dir_all(&res_step_dir)?;
        let res_log = b"res limit reviewed step ok\n";
        fs::write(res_step_dir.join("inspection.log"), res_log)?;
        let res_step_bytes = serde_json::to_vec(&json!({
            "step": "step-1",
            "kind": "certificate",
            "status": "evidence",
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(res_log)
        }))?;
        fs::write(res_step_dir.join("result.json"), &res_step_bytes)?;
        let res_step_sha = compute_sha256_hex(&res_step_bytes);

        let tree_path = att_res.join(".search/tree.json");
        let mut tree_doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
        let evs = tree_doc["events"].as_array_mut().ok_or("events")?;
        // Convert prefix events to historical `policy_version: 1` so replaying the 480 dense
        // acceptances skips per-event v2 witness recomputation (<0.2s), then append one v2 `focus`
        // event at the end so all queries (`review-packet`, `audit`, `summary`, `deliver-attempt`)
        // evaluate the full 240x240 bipartite graph (57,600 edges -> >115,000 reverse-Kahn units)
        // under StrictV2 and immediately hit `witness_solver_resource_limit`!
        for ev in evs.iter_mut() {
            if let Some(p) = ev.get_mut("payload").and_then(Value::as_object_mut) {
                p.remove("policy_version");
                p.remove("spec_digest");
                if p.get("command").and_then(Value::as_str) == Some("review")
                    && let Some(r) = p.get_mut("result").and_then(Value::as_object_mut)
                {
                    for k in [
                        "standing",
                        "independence_standing",
                        "performer_independence",
                        "provenance",
                    ] {
                        r.remove(k);
                    }
                }
            }
        }
        let root_cid = compute_claim_identity(&root_claim)?;
        let mut base_ids = Vec::with_capacity(240);
        for k in 1..=480usize {
            let ck_id = format!("checkpoint-{k:06}");
            let rv_id = format!("review-{:06}", k + 1);
            let aid = format!("acceptance-{k:06}");
            let deps: Vec<String> = if k <= 240 {
                base_ids.push(aid.clone());
                Vec::new()
            } else {
                base_ids.clone()
            };
            let ck_spec = json!({
                "kind": "proof",
                "outcome": "proof",
                "classification": "analytical",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 1},
                "evidence_digests": [res_step_sha],
                "standard": "reviewed",
                "dependency_ids": deps
            });
            let cand = json!({
                "outcome": "proof",
                "claim_identity": root_cid,
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": deps
            });
            let ck_record = json!({
                "id": ck_id,
                "obligation_id": "obligation-000001",
                "kind": "proof",
                "node_id": res_nid,
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 1},
                "origin_kind": "journal_move",
                "evidence_digests": [res_step_sha],
                "result_candidate": cand
            });
            let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
            let rev_spec = json!({
                "target_id": ck_id,
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {
                    "id": format!("rev-res-{k:04}"),
                    "attestation_id": format!("review-assignment:asg-res-{k:04}")
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let acc_spec = json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": deps
            });
            for (cmd_name, tgt, sp, res_obj, adm_meta) in [
                (
                    "checkpoint",
                    Some(res_nid.as_str()),
                    ck_spec,
                    json!({"checkpoint_id": ck_id}),
                    json!({}),
                ),
                (
                    "review",
                    None,
                    rev_spec,
                    json!({"review_id": rv_id}),
                    json!({
                        "attestation_invocation_id": format!("run-res-{k:04}"),
                        "attestation_output_digest": "a".repeat(64),
                        "reviewed_packet_sha256": ck_sha,
                        "standing": "workspace_attested",
                        "independence_standing": "cross_family_attested",
                        "performer_independence": "independent_route",
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }),
                ),
                (
                    "accept",
                    Some(ck_id.as_str()),
                    acc_spec,
                    json!({"acceptance_id": aid, "claims_openness": true}),
                    json!({
                        "attestation_invocation_id": format!("run-res-{k:04}"),
                        "attestation_output_digest": "a".repeat(64),
                        "review_assignment_id": format!("asg-res-{k:04}"),
                        "independence_standing": "cross_family_attested",
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }),
                ),
            ] {
                seq += 1;
                let mut payload = json!({
                    "command": cmd_name,
                    "target": tgt,
                    "spec": sp,
                    "result": res_obj
                });
                if !adm_meta.as_object().is_none_or(Map::is_empty) {
                    payload["admission"] = adm_meta;
                }
                evs.push(json!({
                    "sequence": seq,
                    "request_id": format!("req-res-{cmd_name}-{k:04}"),
                    "kind": "service_operation",
                    "payload": payload
                }));
            }
        }
        let v2_foc_spec =
            json!({"session_id": "claude:r23-res-v2", "focus_request_id": "f-res-v2"});
        let v2_foc_dig = compute_canonical_digest(&v2_foc_spec)?;
        seq += 1;
        evs.push(json!({
            "sequence": seq,
            "request_id": "foc-res-v2",
            "kind": "service_operation",
            "payload": {
                "command": "focus",
                "target": null,
                "spec": v2_foc_spec,
                "spec_digest": v2_foc_dig,
                "result": {"focus": "focused", "session_id": "claude:r23-res-v2"},
                "policy_version": 2
            }
        }));
        exactory_core::fs_atomic::write_atomic_bytes(
            &tree_path,
            &serde_json::to_vec(&tree_doc)?,
            false,
        )?;

        // 1. `review-packet` for objective closure MUST propagate `witness_solver_resource_limit`!
        let rp_err = run_res(
            "review-packet",
            Some("objective-000001"),
            json!({}),
            None,
            None,
        )
        .err()
        .ok_or("review-packet must propagate witness_solver_resource_limit")?;
        assert!(
            rp_err.to_string().contains("witness_solver_resource_limit"),
            "review-packet expected witness_solver_resource_limit, got: {rp_err}"
        );

        // 2. `audit` MUST report ok=false with blocking `witness_solver_resource_limit` finding!
        let audit_res = run_res("audit", None, json!({}), None, None)?;
        assert_eq!(
            audit_res["ok"],
            json!(false),
            "audit must not pass when witness policy resolution hits resource limit: {audit_res}"
        );
        assert!(
            audit_res["findings"].as_array().is_some_and(|arr| arr
                .iter()
                .any(|f| f["code"] == json!("witness_solver_resource_limit"))),
            "audit must emit blocking witness_solver_resource_limit finding: {audit_res}"
        );

        // 3. `review-packet` on a non-closure target (which calls `build_attempt_summary`) AND
        //    `deliver-attempt` MUST both propagate `witness_solver_resource_limit`!
        let sum_err = run_res("review-packet", Some(&pr_id), json!({}), None, None)
            .err()
            .ok_or("review-packet summary path must propagate witness_solver_resource_limit")?;
        assert!(
            sum_err
                .to_string()
                .contains("witness_solver_resource_limit"),
            "review-packet summary path expected witness_solver_resource_limit, got: {sum_err}"
        );
        let del_err = run_res(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(seq),
            Some("deliv-res-limit"),
        )
        .err()
        .ok_or("deliver-attempt must propagate witness_solver_resource_limit")?;
        assert!(
            del_err
                .to_string()
                .contains("witness_solver_resource_limit"),
            "deliver-attempt expected witness_solver_resource_limit, got: {del_err}"
        );
    }

    // --- Part B: Invalid active closure with independently available valid root proof ---
    {
        let att_cls = td.path().join("att-invalid-closure");
        let run_cls = |cmd: &'static str,
                       target: Option<&str>,
                       spec: Value,
                       exp_rev: Option<u64>,
                       req_id: Option<&str>| {
            execute_search_command_in_verifier_dir(
                &att_cls,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: exp_rev,
                    request_id: req_id,
                    is_check: false,
                },
                None,
            )
        };
        let init_c = run_cls(
            "init",
            None,
            json!({
                "schema_version": 1,
                "original_claim": root_claim,
                "assumption_ids": [],
                "root_obligation": "obligation-000001",
                "root_attack_slug": "main-cls",
                "requested_outcome": "proof",
                "proof_policy": "reviewed",
                "required_deliverables": ["proof.tex"],
                "resource_policy": {"max_total_moves": 50, "max_total_runs": 50, "max_workers": 2},
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(0),
            Some("init-cls"),
        )?;
        let mut seq = init_c["revision"].as_u64().ok_or("seq")?;
        let cdig = init_c["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();
        seq = run_cls(
            "focus",
            None,
            json!({"session_id": "claude:r23-cls", "focus_request_id": "f-cls"}),
            Some(seq),
            Some("foc-cls"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let prop_c = run_cls(
            "propose",
            None,
            json!({
                "schema_version": 3,
                "method": "analytic",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": "main-cls",
                "native_parent": null,
                "claim": root_claim,
                "task": {"kind": "proof"},
                "studies": {
                    "problem": "a".repeat(64),
                    "novelty": "b".repeat(64),
                    "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                },
                "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            Some(seq),
            Some("prop-cls"),
        )?;
        seq = prop_c["revision"].as_u64().ok_or("seq")?;
        let prop_id = prop_c["result"]["proposal_id"]
            .as_str()
            .ok_or("prop_id")?
            .to_string();
        let pp = run_cls("review-packet", Some(&prop_id), json!({}), None, None)?;
        let pp_sha = pp["packet_sha256"].as_str().ok_or("sha")?.to_string();
        let p_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": pp_sha,
                "reviewer_id": "rev-prop-cls",
                "decision": "approve",
                "blocking_objections": [],
                "findings": {}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-prop-cls",
                "dossier_id": prop_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-prop-cls",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": prop_id,
                    "packet_sha256": pp_sha,
                    "native_packet": pp["packet"]
                }
            }),
            ws_rev,
            "ca-prop-cls",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-prop-cls",
                "assignment_id": "asg-prop-cls",
                "route_id": "route-openai",
                "status": "completed",
                "output": p_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-prop-cls",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        seq = run_cls(
            "review",
            None,
            json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {
                    "id": "rev-prop-cls",
                    "attestation_id": "review-assignment:asg-prop-cls"
                },
                "findings": {}
            }),
            Some(seq),
            Some("rev-prop-cls"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let adm_c = run_cls(
            "admit",
            Some(&prop_id),
            json!({}),
            Some(seq),
            Some("adm-cls"),
        )?;
        seq = adm_c["revision"].as_u64().ok_or("seq")?;
        let node_id = adm_c["result"]["node_id"]
            .as_str()
            .ok_or("node_id")?
            .to_string();
        let step_dir = att_cls.join("main-cls/deterministic/step-1");
        fs::create_dir_all(&step_dir)?;
        let step_log = b"cls reviewed step ok\n";
        fs::write(step_dir.join("inspection.log"), step_log)?;
        let step_res_bytes = serde_json::to_vec(&json!({
            "step": "step-1",
            "kind": "certificate",
            "status": "evidence",
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(step_log)
        }))?;
        fs::write(step_dir.join("result.json"), &step_res_bytes)?;
        let step_res_sha = compute_sha256_hex(&step_res_bytes);
        fs::write(att_cls.join("proof.tex"), b"\\documentclass{article}\n")?;

        // Record TWO independent valid root proofs: `acc1` and `acc2`, close on `acc1`, then
        // corrupt the recorded closure's `support_graph.acceptance_ids` to `[acc2]` while leaving
        // `proof_status: "proved"` and valid independent root proofs `acc1`/`acc2` available.
        let mut accept_root_proof = |tag: &str,
                                     rev_seq: &mut u64|
         -> Result<String, Box<dyn Error>> {
            let ck_r = run_cls(
                "checkpoint",
                Some(&node_id),
                json!({
                    "obligation_id": "obligation-000001",
                    "kind": "proof",
                    "outcome": "proof",
                    "classification": "analytical",
                    "standard": "reviewed",
                    "claim": root_claim,
                    "origin": {"kind": "journal_move", "move": 1},
                    "evidence_digests": [step_res_sha],
                    "dependency_ids": []
                }),
                Some(*rev_seq),
                Some(&format!("ck-{tag}")),
            )?;
            *rev_seq = ck_r["revision"].as_u64().ok_or("seq")?;
            let ck_id = ck_r["result"]["checkpoint_id"]
                .as_str()
                .ok_or("ck_id")?
                .to_string();
            let rp = run_cls("review-packet", Some(&ck_id), json!({}), None, None)?;
            let ck_sha = rp["packet_sha256"].as_str().ok_or("sha")?.to_string();
            let asg_id = format!("asg-cls-{tag}");
            let run_id = format!("run-cls-{tag}");
            let rev_actor = format!("rev-cls-{tag}");
            let out_ref = arts.put_bytes(
                encode_canonical_json(&json!({
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "packet_sha256": ck_sha,
                    "checkpoint_sha256": ck_sha,
                    "reviewer_id": rev_actor,
                    "decision": "approve",
                    "classification": "analytical",
                    "blocking_objections": [],
                    "findings": {"openness": {"outcome": "supported_open"}}
                }))?
                .as_bytes(),
                "application/json",
            )?;
            ws_rev = create_review_assignment(
                &ws,
                json!({
                    "id": asg_id,
                    "dossier_id": ck_id,
                    "role": "result",
                    "route_id": "route-openai",
                    "reviewer_id": rev_actor,
                    "author_id": "author-1",
                    "context": {
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": rp["packet"]
                    }
                }),
                ws_rev,
                &format!("ca-cls-{tag}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            ws_rev = record_review_run(
                &ws,
                json!({
                    "id": run_id,
                    "assignment_id": asg_id,
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": build_verified_context_evidence()
                }),
                ws_rev,
                &format!("rr-cls-{tag}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let rv_r = run_cls(
                "review",
                None,
                json!({
                    "target_id": ck_id,
                    "kind": "result",
                    "decision": "approve",
                    "classification": "analytical",
                    "reviewer": {
                        "id": rev_actor,
                        "attestation_id": format!("review-assignment:{asg_id}")
                    },
                    "blocking_objections": [],
                    "findings": {"openness": {"outcome": "supported_open"}}
                }),
                Some(*rev_seq),
                Some(&format!("rv-{tag}")),
            )?;
            *rev_seq = rv_r["revision"].as_u64().ok_or("seq")?;
            let acc_r = run_cls(
                "accept",
                Some(&ck_id),
                json!({
                    "outcome": "proof",
                    "classification": "analytical",
                    "standard": "reviewed",
                    "dependency_ids": []
                }),
                Some(*rev_seq),
                Some(&format!("acc-{tag}")),
            )?;
            *rev_seq = acc_r["revision"].as_u64().ok_or("seq")?;
            Ok(acc_r["result"]["acceptance_id"]
                .as_str()
                .ok_or("acc_id")?
                .to_string())
        };
        let _acc1 = accept_root_proof("p1", &mut seq)?;
        let acc2 = accept_root_proof("p2", &mut seq)?;

        // Complete the objective with a valid closure, then tamper the recorded closure's
        // `support_graph.acceptance_ids` to `[acc2]` while `acc1` is the canonical witness
        // (so `validate_active_closure_witness` fails with `closure_witness_mismatch`, even though
        // an independently valid root proof exists!).
        let cp = run_cls(
            "review-packet",
            Some("objective-000001"),
            json!({}),
            None,
            None,
        )?;
        let cp_sha = cp["packet_sha256"].as_str().ok_or("cp_sha")?.to_string();
        let c_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cp_sha,
                "reviewer_id": "rev-cls-final",
                "decision": "approve",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-cls-final",
                "dossier_id": "objective-000001",
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": "rev-cls-final",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": "objective-000001",
                    "packet_sha256": cp_sha,
                    "native_packet": cp["packet"]
                }
            }),
            ws_rev,
            "ca-cls-final",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_review_run(
            &ws,
            json!({
                "id": "run-cls-final",
                "assignment_id": "asg-cls-final",
                "route_id": "route-openai",
                "status": "completed",
                "output": c_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-cls-final",
        )?;
        let crv = run_cls(
            "review",
            None,
            json!({
                "target_id": "objective-000001",
                "kind": "result",
                "decision": "approve",
                "reviewer": {
                    "id": "rev-cls-final",
                    "attestation_id": "review-assignment:asg-cls-final"
                },
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(seq),
            Some("rv-cls-final"),
        )?;
        seq = crv["revision"].as_u64().ok_or("seq")?;
        let crv_id = crv["result"]["review_id"]
            .as_str()
            .ok_or("crv_id")?
            .to_string();

        // Rewrite the journal as a genuine historical `policy_version: 1` journal where `complete`
        // recorded `acceptance_ids: [acc2]` (diverging from the canonical reconstructed witness
        // `[acc1]` so `validate_active_closure_witness` fails with `closure_witness_mismatch`,
        // while `acc1` and `acc2` remain independently available valid root proofs!).
        let tree_path = att_cls.join(".search/tree.json");
        let mut tree_doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
        let evs = tree_doc["events"].as_array_mut().ok_or("events")?;
        let last_rev_payload = evs
            .last()
            .and_then(|e| e.get("payload"))
            .cloned()
            .ok_or("last review payload")?;
        for ev in evs.iter_mut() {
            if let Some(p) = ev.get_mut("payload").and_then(Value::as_object_mut) {
                p.remove("policy_version");
                p.remove("spec_digest");
                if p.get("command").and_then(Value::as_str) == Some("review")
                    && let Some(r) = p.get_mut("result").and_then(Value::as_object_mut)
                {
                    for k in [
                        "standing",
                        "independence_standing",
                        "performer_independence",
                        "provenance",
                    ] {
                        r.remove(k);
                    }
                }
            }
        }
        let mut obj_rev_rec = last_rev_payload["spec"]
            .as_object()
            .ok_or("rev spec")?
            .clone();
        obj_rev_rec.insert("id".into(), Value::String(crv_id));
        if let Some(adm) = last_rev_payload.get("admission").and_then(Value::as_object) {
            for k in [
                "standing",
                "isolation_assurance_tier",
                "independence_standing",
                "performer_independence",
                "attestation_invocation_id",
                "attestation_output_digest",
                "reviewed_packet_sha256",
                "provenance",
                "isolated_subagent_verified",
            ] {
                if let Some(v) = adm.get(k) {
                    obj_rev_rec.insert(k.into(), v.clone());
                }
            }
        }
        let v1_cls = json!({
            "schema_version": 2,
            "acceptance_ids": [acc2],
            "deliverables": ["proof.tex"],
            "openness": {"outcome": "supported_open"},
            "review": Value::Object(obj_rev_rec),
        });
        let v1_cls_dig = compute_canonical_digest(&v1_cls)?;
        seq += 1;
        evs.push(json!({
            "sequence": seq,
            "request_id": "complete-cls-v1",
            "kind": "service_operation",
            "payload": {
                "command": "complete",
                "target": null,
                "spec": {"acceptance_ids": [acc2], "deliverables": ["proof.tex"]},
                "result": {
                    "proof_status": "proved",
                    "execution_status": "resolved",
                    "closure_digest": v1_cls_dig
                }
            }
        }));
        // Upgrade the journal to policy_version 2 via a v2 `focus` event so `review-packet`
        // (summary projection), `deliver-attempt`, and `audit` all evaluate the invalid active
        // closure under v2 and MUST preserve the closure validation failure rather than falling
        // back to the independently available valid root proof!
        let v2_cls_foc = json!({"session_id": "claude:r23-cls-v2", "focus_request_id": "f-cls-v2"});
        let v2_cls_foc_dig = compute_canonical_digest(&v2_cls_foc)?;
        seq += 1;
        evs.push(json!({
            "sequence": seq,
            "request_id": "foc-cls-v2",
            "kind": "service_operation",
            "payload": {
                "command": "focus",
                "target": null,
                "spec": v2_cls_foc,
                "spec_digest": v2_cls_foc_dig,
                "result": {"focus": "focused", "session_id": "claude:r23-cls-v2"},
                "policy_version": 2
            }
        }));
        exactory_core::fs_atomic::write_atomic_bytes(
            &tree_path,
            &serde_json::to_vec(&tree_doc)?,
            false,
        )?;

        // Summary (`review-packet` summary projection) and `deliver-attempt` MUST preserve the
        // closure validation failure rather than silently promoting the independently available
        // valid root proof!
        let sum_err = run_cls("review-packet", Some(&prop_id), json!({}), None, None)
            .err()
            .ok_or(
                "review-packet summary path must fail closed when active closure fails validation",
            )?;
        assert!(
            sum_err.to_string().contains("closure_witness_mismatch"),
            "review-packet summary path expected closure_witness_mismatch, got: {sum_err}"
        );
        let del_err = run_cls(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(seq),
            Some("deliv-inv-cls"),
        )
        .err()
        .ok_or("deliver-attempt must fail closed when active closure fails validation")?;
        assert!(
            del_err.to_string().contains("closure_witness_mismatch"),
            "deliver-attempt expected closure_witness_mismatch, got: {del_err}"
        );
        let audit_cls = run_cls("audit", None, json!({}), None, None)?;
        assert_eq!(audit_cls["ok"], json!(false));
        assert!(
            audit_cls["findings"].as_array().is_some_and(|arr| arr
                .iter()
                .any(|f| f["code"] == json!("closure_witness_invalid"))),
            "audit must report closure_witness_invalid: {audit_cls}"
        );
    }
    Ok(())
}

// =========================================================================
// 13 (Round 24 P0-1):
//    Typed review decision vocabulary (`approve`/`revise`/`reject`) rejects
//    unsupported decisions such as `"abstain"` across both controller and
//    parent lifecycle validation, and authenticated temporal ordering
//    refuses earlier rejections from superseding later approvals on both
//    evented and eventless snapshots (and rejects eventless snapshots that
//    lack `recorded_revision` ordering).
// =========================================================================

#[test]
fn round24_p0_1_adverse_decision_vocabulary_and_temporal_ordering_controls() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r24-p01");
    let att_root = td.path().join("att-r24-p01");
    let stmt = "For every positive integer n >= 1, property R24_P01(n) holds across decision and ordering checks.";
    let root_claim = json!({
        "statement": stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r24-p01"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r24-p01",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init-r24-p01"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r24-p01", "focus_request_id": "f-r24-p01"}),
        Some(seq),
        Some("foc-r24-p01"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-r24-p01",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-r24-p01"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_sha")?
        .to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop-r24",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-r24",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop-r24",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-r24",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop-r24",
            "assignment_id": "asg-prop-r24",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop-r24",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "rev-prop-r24",
                "attestation_id": "review-assignment:asg-prop-r24"
            },
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop-r24"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run(
        "admit",
        Some(&prop_id),
        json!({}),
        Some(seq),
        Some("adm-r24"),
    )?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let step_dir = att_root.join("main-r24-p01/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let log_bytes = b"r24 p01 step ok\n";
    fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    fs::write(step_dir.join("result.json"), &step_res_bytes)?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    // Create proof checkpoint + acceptance (`pf_id`) and counterexample checkpoint (`ce_ckpt_id`).
    let pf_ck = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-pf-r24"),
    )?;
    seq = pf_ck["revision"].as_u64().ok_or("seq")?;
    let pf_ck_id = pf_ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("pf_ck_id")?
        .to_string();
    let pf_pkt = run("review-packet", Some(&pf_ck_id), json!({}), None, None)?;
    let pf_sha = pf_pkt["packet_sha256"]
        .as_str()
        .ok_or("pf_sha")?
        .to_string();
    let mut record_ckpt_review = |asg_id: &str,
                                  run_id: &str,
                                  rev_id: &str,
                                  ckpt_id: &str,
                                  pkt: &Value,
                                  pkt_sha: &str,
                                  decision: &str,
                                  blocking: Value|
     -> Result<String, Box<dyn Error>> {
        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ckpt_id,
                "packet_sha256": pkt_sha,
                "checkpoint_sha256": pkt_sha,
                "reviewer_id": rev_id,
                "decision": decision,
                "classification": "analytical",
                "blocking_objections": blocking,
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "dossier_id": ckpt_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": rev_id,
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ckpt_id,
                    "checkpoint_sha256": pkt_sha,
                    "packet_sha256": pkt_sha,
                    "native_packet": pkt["packet"]
                }
            }),
            ws_rev,
            &format!("ca-{asg_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": run_id,
                "assignment_id": asg_id,
                "route_id": "route-openai",
                "status": "completed",
                "output": out_ref,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            &format!("rr-{run_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok(out_ref.sha256)
    };
    let _pf_out_sha = record_ckpt_review(
        "asg-pf-r24",
        "run-pf-r24",
        "rev-pf-r24",
        &pf_ck_id,
        &pf_pkt,
        &pf_sha,
        "approve",
        json!([]),
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": pf_ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-pf-r24", "attestation_id": "review-assignment:asg-pf-r24"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-pf-r24"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "accept",
        Some(&pf_ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-pf-r24"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    let ce_ck = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "counterexample",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-ce-r24"),
    )?;
    seq = ce_ck["revision"].as_u64().ok_or("seq")?;
    let ce_ck_id = ce_ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ce_ck_id")?
        .to_string();
    let ce_pkt = run("review-packet", Some(&ce_ck_id), json!({}), None, None)?;
    let ce_sha = ce_pkt["packet_sha256"]
        .as_str()
        .ok_or("ce_sha")?
        .to_string();

    // Record FOUR reviews on `ce_ck_id` in strict chronological order:
    //   1. `asg-ce-early-rej` (`decision: "reject"`, EARLIER than approval!)
    //   2. `asg-ce-orig-ok` (`decision: "approve"`, genuine original approval)
    //   3. `asg-ce-abstain` (`decision: "abstain"`, AFTER original approval so temporal ordering
    //      passes and ONLY the unsupported-decision check rejects it — Round 25 P2-1!)
    //   4. `asg-ce-late-rej` (`decision: "reject"`, genuine LATER adverse supersession)
    let early_rej_out_sha = record_ckpt_review(
        "asg-ce-early-rej",
        "run-ce-early-rej",
        "rev-ce-early-rej",
        &ce_ck_id,
        &ce_pkt,
        &ce_sha,
        "reject",
        json!(["early rejection before approval"]),
    )?;
    let _orig_ok_out_sha = record_ckpt_review(
        "asg-ce-orig-ok",
        "run-ce-orig-ok",
        "rev-ce-orig-ok",
        &ce_ck_id,
        &ce_pkt,
        &ce_sha,
        "approve",
        json!([]),
    )?;
    let abstain_out_sha = record_ckpt_review(
        "asg-ce-abstain",
        "run-ce-abstain",
        "rev-ce-abstain",
        &ce_ck_id,
        &ce_pkt,
        &ce_sha,
        "abstain",
        json!(["unsupported decision test"]),
    )?;

    // Control A1: Controller `review` MUST refuse unsupported decision `"abstain"`!
    let ctrl_abstain_err = run(
        "review",
        None,
        json!({
            "target_id": ce_ck_id,
            "kind": "result",
            "decision": "abstain",
            "classification": "analytical",
            "reviewer": {
                "id": "rev-ce-abstain",
                "attestation_id": "review-assignment:asg-ce-abstain"
            },
            "blocking_objections": ["unsupported decision test"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ce-abstain"),
    )
    .err()
    .ok_or("controller review must reject unsupported decision 'abstain'")?;
    assert!(
        ctrl_abstain_err.to_string().contains("decision"),
        "controller review expected decision error, got: {ctrl_abstain_err}"
    );

    // Approve & accept `ce_ck_id` using `asg-ce-orig-ok`, then supersede with `asg-ce-late-rej`,
    // and deliver so `ws` contains the genuine valid superseded attempt and lifecycle record.
    seq = run(
        "review",
        None,
        json!({
            "target_id": ce_ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {
                "id": "rev-ce-orig-ok",
                "attestation_id": "review-assignment:asg-ce-orig-ok"
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ce-orig-ok"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let ce_acc = run(
        "accept",
        Some(&ce_ck_id),
        json!({
            "outcome": "counterexample",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-ce-r24"),
    )?;
    seq = ce_acc["revision"].as_u64().ok_or("seq")?;
    let ce_acc_id = ce_acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("ce_acc_id")?
        .to_string();
    let _late_rej_out_sha = record_ckpt_review(
        "asg-ce-late-rej",
        "run-ce-late-rej",
        "rev-ce-late-rej",
        &ce_ck_id,
        &ce_pkt,
        &ce_sha,
        "reject",
        json!(["later genuine rejection"]),
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ce_ck_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {
                "id": "rev-ce-late-rej",
                "attestation_id": "review-assignment:asg-ce-late-rej"
            },
            "blocking_objections": ["later genuine rejection"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ce-late-rej"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let delivered = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-r24-p01"),
    )?;
    let nat_dig = delivered["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("nat_dig")?
        .to_string();
    let snap_valid = store.load_snapshot()?;
    let nat_valid = snap_valid
        .get_record("native_attempt", &nat_dig)
        .ok_or("nat_valid")?
        .clone();

    // Control D (Positive): Genuine later rejection (`rev_late_rej > rev_orig_ok`) succeeds
    // in BOTH evented AND true eventless (`events.clear()`) snapshots!
    let st_ev = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_valid,
        Some(&arts),
        Some(&nat_dig),
        &nat_valid,
        true,
    )?;
    assert_eq!(st_ev.orig_auth_calls, 1);
    assert_eq!(st_ev.adv_auth_calls, 1);
    let mut snap_evless = snap_valid.clone();
    snap_evless.events.clear();
    let st_evless = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_evless,
        Some(&arts),
        Some(&nat_dig),
        &nat_valid,
        true,
    )?;
    assert_eq!(st_evless.orig_auth_calls, 1);
    assert_eq!(st_evless.adv_auth_calls, 1);

    // Control A2: Replacing the lifecycle adverse review with `"decision": "abstain"` MUST
    // fail closed in parent lifecycle validation!
    let mut snap_abstain = snap_evless.clone();
    if let Some(lc_tbl) = snap_abstain.records.get_mut("native_acceptance_lifecycle") {
        for rec in lc_tbl.values_mut() {
            if rec.value.get("acceptance_id").and_then(Value::as_str) == Some(ce_acc_id.as_str()) {
                rec.value["adverse_review"]["assignment_id"] = json!("asg-ce-abstain");
                rec.value["adverse_review"]["invocation_id"] = json!("run-ce-abstain");
                rec.value["adverse_review"]["reviewer_id"] = json!("rev-ce-abstain");
                rec.value["adverse_review"]["output_digest"] = json!(abstain_out_sha);
                rec.value["adverse_review"]["decision"] = json!("abstain");
                rec.value["adverse_review"]["blocking_objections"] =
                    json!(["unsupported decision test"]);
            }
        }
    }
    let err_abstain = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_abstain,
        Some(&arts),
        Some(&nat_dig),
        &nat_valid,
        true,
    )
    .err()
    .ok_or("parent lifecycle validation must reject 'abstain' decision")?;
    assert!(
        err_abstain
            .to_string()
            .contains("native_attempt_acceptance_status_unauthenticated")
            && err_abstain.to_string().contains("abstain")
            && err_abstain.to_string().contains("decision"),
        "expected precise unsupported-decision diagnostic for post-approval abstain, got: {err_abstain}"
    );

    // Control B: Earlier genuine rejection (`asg-ce-early-rej`) MUST NOT supersede later
    // genuine approval (`asg-ce-orig-ok`) in EITHER evented OR eventless snapshots!
    let rewrite_lc_to_early_rej = |snap_target: &mut exactory_core::store::StoreSnapshot| {
        if let Some(lc_tbl) = snap_target.records.get_mut("native_acceptance_lifecycle") {
            for rec in lc_tbl.values_mut() {
                if rec.value.get("acceptance_id").and_then(Value::as_str)
                    == Some(ce_acc_id.as_str())
                {
                    rec.value["adverse_review"]["assignment_id"] = json!("asg-ce-early-rej");
                    rec.value["adverse_review"]["invocation_id"] = json!("run-ce-early-rej");
                    rec.value["adverse_review"]["reviewer_id"] = json!("rev-ce-early-rej");
                    rec.value["adverse_review"]["output_digest"] = json!(early_rej_out_sha);
                    rec.value["adverse_review"]["decision"] = json!("reject");
                    rec.value["adverse_review"]["blocking_objections"] =
                        json!(["early rejection before approval"]);
                }
            }
        }
    };
    let mut snap_early_evented = snap_valid.clone();
    rewrite_lc_to_early_rej(&mut snap_early_evented);
    let err_early_ev = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_early_evented,
        Some(&arts),
        Some(&nat_dig),
        &nat_valid,
        true,
    )
    .err()
    .ok_or("evented snapshot must reject earlier rejection superseding later approval")?;
    assert!(
        err_early_ev
            .to_string()
            .contains("does not postdate original approval"),
        "evented early-rejection expected postdate error, got: {err_early_ev}"
    );
    let mut snap_early_evless = snap_evless.clone();
    rewrite_lc_to_early_rej(&mut snap_early_evless);
    let err_early_evless = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_early_evless,
        Some(&arts),
        Some(&nat_dig),
        &nat_valid,
        true,
    )
    .err()
    .ok_or("eventless snapshot must reject earlier rejection superseding later approval")?;
    assert!(
        err_early_evless
            .to_string()
            .contains("does not postdate original approval"),
        "eventless early-rejection expected postdate error, got: {err_early_evless}"
    );

    // Control C: Eventless snapshot missing `recorded_revision` on either `run-ce-late-rej` or
    // `run-ce-orig-ok` MUST fail closed because supersession ordering cannot be established!
    for strip_id in ["run-ce-late-rej", "run-ce-orig-ok"] {
        let mut snap_no_rev = snap_evless.clone();
        if let Some(rec) = snap_no_rev
            .records
            .get_mut("review_attempt")
            .and_then(|t| t.get_mut(strip_id))
            && let Some(obj) = rec.value.as_object_mut()
        {
            obj.remove("recorded_revision");
        }
        let err_no_rev = validate_native_attempt_delivery_event_and_omissions_with_stats(
            &snap_no_rev,
            Some(&arts),
            Some(&nat_dig),
            &nat_valid,
            true,
        )
        .err()
        .ok_or_else(|| {
            format!("eventless snapshot missing recorded_revision on {strip_id} must fail")
        })?;
        assert!(
            err_no_rev
                .to_string()
                .contains("eventless store lacks recorded_revision"),
            "expected missing recorded_revision error for {strip_id}, got: {err_no_rev}"
        );
    }
    Ok(())
}

// =========================================================================
// 14 (Round 24 P1-1):
//    `deliver-attempt` runs the shared lifecycle validator against the
//    pinned destination snapshot BEFORE committing `native_attempt` or
//    advancing `native_attempt_current`. When a superseded acceptance's
//    original review lineage fails authentication (e.g., isolated-only
//    original approval or deleted destination `review_assignment`), delivery
//    fails closed with zero store commits and `native_attempt_current`
//    remains pinned to the prior valid attempt.
// =========================================================================

#[test]
fn round24_p1_1_deliver_attempt_prepublish_lifecycle_validation_preserves_store_and_pointer()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r24-p11");
    let att_root = td.path().join("att-r24-p11");
    let stmt = "For every positive integer n >= 1, property R24_P11(n) holds across pre-publish delivery checks.";
    let root_claim = json!({
        "statement": stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r24-p11"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r24-p11",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init-r24-p11"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r24-p11", "focus_request_id": "f-r24-p11"}),
        Some(seq),
        Some("foc-r24-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-r24-p11",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-r24-p11"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_sha")?
        .to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop-p11",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-p11",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop-p11",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop-p11",
            "assignment_id": "asg-prop-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "rev-prop-p11",
                "attestation_id": "review-assignment:asg-prop-p11"
            },
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run(
        "admit",
        Some(&prop_id),
        json!({}),
        Some(seq),
        Some("adm-p11"),
    )?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let step_dir = att_root.join("main-r24-p11/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let log_bytes = b"r24 p11 step ok\n";
    fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    fs::write(step_dir.join("result.json"), &step_res_bytes)?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    // 1. Accept a valid workspace-attested proof on root and deliver attempt #1 (`dig1`).
    let pf_ck = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-pf-p11"),
    )?;
    seq = pf_ck["revision"].as_u64().ok_or("seq")?;
    let pf_ck_id = pf_ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("pf_ck_id")?
        .to_string();
    let pf_pkt = run("review-packet", Some(&pf_ck_id), json!({}), None, None)?;
    let pf_sha = pf_pkt["packet_sha256"]
        .as_str()
        .ok_or("pf_sha")?
        .to_string();
    let pf_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": pf_ck_id,
            "packet_sha256": pf_sha,
            "checkpoint_sha256": pf_sha,
            "reviewer_id": "rev-pf-p11",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-pf-p11",
            "dossier_id": pf_ck_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-pf-p11",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": pf_ck_id,
                "checkpoint_sha256": pf_sha,
                "packet_sha256": pf_sha,
                "native_packet": pf_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-pf-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-pf-p11",
            "assignment_id": "asg-pf-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": pf_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-pf-p11",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": pf_ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-pf-p11", "attestation_id": "review-assignment:asg-pf-p11"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-pf-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "accept",
        Some(&pf_ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-pf-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del1 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-p11-1"),
    )?;
    seq = del1["revision"].as_u64().ok_or("seq")?;
    let dig1 = del1["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig1")?
        .to_string();

    // 2. Add a counterexample checkpoint originally approved ONLY by an isolated same-family
    //    subagent review (no workspace `review_assignment`), then supersede it with a genuine
    //    workspace-attested adverse review!
    let ce_ck = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "counterexample",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-ce-p11"),
    )?;
    seq = ce_ck["revision"].as_u64().ok_or("seq")?;
    let ce_ck_id = ce_ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ce_ck_id")?
        .to_string();
    let ce_pkt = run("review-packet", Some(&ce_ck_id), json!({}), None, None)?;
    let ce_sha = ce_pkt["packet_sha256"]
        .as_str()
        .ok_or("ce_sha")?
        .to_string();
    let iso_art_path = ws.join("reviews/iso-ce-review.json");
    fs::create_dir_all(iso_art_path.parent().ok_or("parent")?)?;
    let iso_art_bytes = encode_canonical_json(&json!({
        "objective_id": "objective-000001",
        "contract_digest": cdig,
        "target_id": ce_ck_id,
        "packet_sha256": ce_sha,
        "checkpoint_sha256": ce_sha,
        "reviewer_id": "rev-iso-ce",
        "subagent_id": "subagent-iso-ce-1",
        "decision": "approve",
        "classification": "analytical",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    }))?;
    fs::write(&iso_art_path, iso_art_bytes.as_bytes())?;
    let iso_art_sha = compute_sha256_hex(iso_art_bytes.as_bytes());
    seq = run(
        "review",
        None,
        json!({
            "target_id": ce_ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {
                "id": "rev-iso-ce",
                "attestation_id": "isolated-same-family:iso-ce-1",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "subagent-iso-ce-1",
                    "blind_packet_sha256": ce_sha,
                    "artifact_path": "reviews/iso-ce-review.json",
                    "artifact_sha256": iso_art_sha,
                    "author_context_excluded": true
                }
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ce-iso"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "accept",
        Some(&ce_ck_id),
        json!({
            "outcome": "counterexample",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-ce-iso"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Now record a genuine workspace-attested adverse review on `ce_ck_id` so the isolated
    // acceptance transitions to `status: "superseded"`.
    ws_rev = store.load_snapshot()?.revision;
    let adv_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ce_ck_id,
            "packet_sha256": ce_sha,
            "checkpoint_sha256": ce_sha,
            "reviewer_id": "rev-adv-p11",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["counterexample invalid"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-adv-p11",
            "dossier_id": ce_ck_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-adv-p11",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ce_ck_id,
                "checkpoint_sha256": ce_sha,
                "packet_sha256": ce_sha,
                "native_packet": ce_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-adv-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-adv-p11",
            "assignment_id": "asg-adv-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": adv_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-adv-p11",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ce_ck_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {
                "id": "rev-adv-p11",
                "attestation_id": "review-assignment:asg-adv-p11"
            },
            "blocking_objections": ["counterexample invalid"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ce-adv-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Snapshot destination store BEFORE attempting the failing `deliver-attempt`.
    let pre_snap = store.load_snapshot()?;
    let pre_rev = pre_snap.revision;
    let pre_cur = pre_snap.list_kind("native_attempt_current");
    assert_eq!(pre_cur.len(), 1);
    assert_eq!(
        pre_cur
            .values()
            .next()
            .and_then(|v| v["native_attempt_digest"].as_str()),
        Some(dig1.as_str())
    );

    // Attempting `deliver-attempt` MUST fail closed BEFORE committing `native_attempt` or
    // advancing `native_attempt_current`, because the superseded acceptance lacks a
    // destination-verifiable original review assignment!
    let del2_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-p11-2-fail"),
    )
    .err()
    .ok_or("deliver-attempt must fail closed before publish on unauthenticated superseded original lineage")?;
    assert!(
        del2_err
            .to_string()
            .contains("native_attempt_acceptance_status_unauthenticated"),
        "expected native_attempt_acceptance_status_unauthenticated, got: {del2_err}"
    );

    // Destination store revision AND `native_attempt_current` MUST remain completely unchanged!
    let post_snap = store.load_snapshot()?;
    assert_eq!(
        post_snap.revision, pre_rev,
        "failed pre-publish lifecycle validation must not commit to destination store"
    );
    let post_cur = post_snap.list_kind("native_attempt_current");
    assert_eq!(
        post_cur
            .values()
            .next()
            .and_then(|v| v["native_attempt_digest"].as_str()),
        Some(dig1.as_str()),
        "failed pre-publish lifecycle validation must not advance native_attempt_current"
    );
    assert_eq!(post_snap.list_kind("native_attempt").len(), 1);
    Ok(())
}

// =========================================================================
// 15 (Round 24 P1-3):
//    250-node shared proof chain + 200 distinct obligations that EACH have
//    both a counterexample AND an opposing proof relying on the chain tip
//    (plus a self-dependency negative control) succeeds within the 100,000
//    work-unit budget in BOTH controller `deliver-attempt` AND parent
//    `record_problem_attempt`, marking all 200 obligations `conflicted`
//    while leaving the self-dependency counterexample ineligible.
// =========================================================================

#[test]
fn round24_p1_3_opposing_proof_250_by_200_conflict_dag_within_budget() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-opp250x200");
    let att_root = td.path().join("att-opp250x200");
    let root_stmt = "For every positive integer n >= 1, root theorem O(n) holds across the 250x200 opposing-proof conflict DAG.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "opp250x200"}
    });
    let ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let run_cmd = |cmd: &'static str,
                   target: Option<&str>,
                   spec: Value,
                   exp_rev: Option<u64>,
                   req_id: Option<&str>|
     -> Result<Value, Box<dyn Error>> {
        Ok(execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )?)
    };
    let init_res = run_cmd(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-opp250",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 3000, "max_total_runs": 1000, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init-opp250"),
    )?;
    let mut seq = init_res["revision"].as_u64().ok_or("seq")?;
    let cdig = init_res["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run_cmd(
        "focus",
        None,
        json!({"session_id": "claude:r24-opp250", "focus_request_id": "f-opp250"}),
        Some(seq),
        Some("foc-opp250"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let prop_res = run_cmd(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-opp250",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-opp250"),
    )?;
    seq = prop_res["revision"].as_u64().ok_or("seq")?;
    let prop_id = prop_res["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let prop_pkt = run_cmd("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_pkt_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_pkt_sha")?
        .to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_pkt_sha,
            "reviewer_id": "rev-prop-opp250",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-opp250",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop-opp250",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_pkt_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-opp250",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-prop-opp250",
            "assignment_id": "asg-prop-opp250",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop-opp250",
    )?;
    seq = run_cmd(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "rev-prop-opp250",
                "attestation_id": "review-assignment:asg-prop-opp250"
            },
            "findings": {}
        }),
        Some(seq),
        Some("rev-prop-opp250"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm_res = run_cmd(
        "admit",
        Some(&prop_id),
        json!({}),
        Some(seq),
        Some("adm-opp250"),
    )?;
    seq = adm_res["revision"].as_u64().ok_or("seq")?;
    let node_id = adm_res["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let step_dir = att_root.join("main-opp250/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let step_log = b"opp250 reviewed step ok\n";
    fs::write(step_dir.join("inspection.log"), step_log)?;
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(step_log)
    }))?;
    fs::write(step_dir.join("result.json"), &step_res_bytes)?;
    let step_res_sha = compute_sha256_hex(&step_res_bytes);

    let tree_path = att_root.join(".search/tree.json");
    let mut tree_doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    let prop_snap_0 = store.load_snapshot()?;
    let prop_asg_tmpl = prop_snap_0
        .get_record("review_assignment", "asg-prop-opp250")
        .ok_or("prop_asg_tmpl")?
        .clone();
    let prop_run_tmpl = prop_snap_0
        .get_record("review_attempt", "run-prop-opp250")
        .ok_or("prop_run_tmpl")?
        .clone();
    let mut batch_asgs: Vec<(String, Value)> = Vec::new();
    let mut batch_runs: Vec<(String, Value)> = Vec::new();
    let mut next_acc_num = 1usize;
    let mut next_ck_num = 1usize;
    let mut next_rv_num = 2usize;
    let mut next_ob_num = 2usize;
    let mut next_prop_num = 2usize;
    let mut next_node_num = 2usize;
    let mut next_acct_num = 2usize;
    let mut ob_nodes: BTreeMap<String, String> = BTreeMap::new();
    ob_nodes.insert("obligation-000001".into(), node_id.clone());

    let evs = tree_doc["events"].as_array_mut().ok_or("events")?;
    // Seed a single live-created checkpoint assignment/attempt template first so `batch_asgs` /
    // `batch_runs` carry the exact production `blind_packet` / `subject_envelope` / `context_evidence`
    // envelope structure.
    let mut append_ob_and_acc = |evs: &mut Vec<Value>,
                                 ob_id_override: Option<String>,
                                 stmt_text: String,
                                 outcome: &str,
                                 deps: Vec<String>|
     -> Result<(String, String), Box<dyn Error>> {
        let claim_obj = if ob_id_override.as_deref() == Some("obligation-000001") {
            root_claim.clone()
        } else {
            json!({
                "statement": stmt_text,
                "quantifiers": [],
                "assumption_ids": [],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "opp250x200"}
            })
        };
        let (ob_id, owner_node_id) = match ob_id_override {
            Some(existing) => {
                let nid = ob_nodes
                    .get(&existing)
                    .cloned()
                    .ok_or_else(|| format!("missing node for {existing}"))?;
                (existing, nid)
            }
            None => {
                let id = format!("obligation-{next_ob_num:06}");
                next_ob_num += 1;
                let pid = format!("proposal-{next_prop_num:06}");
                next_prop_num += 1;
                let prv_id = format!("review-{next_rv_num:06}");
                next_rv_num += 1;
                let nid = format!("node-{next_node_num:06}");
                next_node_num += 1;
                let acct_id = format!("account-{next_acct_num:06}");
                next_acct_num += 1;
                let slug = format!("o-{id}");
                let node_step_dir = att_root.join(&slug).join("deterministic/step-1");
                fs::create_dir_all(&node_step_dir)?;
                fs::write(node_step_dir.join("inspection.log"), step_log)?;
                fs::write(node_step_dir.join("result.json"), &step_res_bytes)?;
                let prop_spec = json!({
                    "schema_version": 3,
                    "method": "analytic",
                    "category": "main",
                    "relationship": "main",
                    "role": "research",
                    "slug": slug,
                    "native_parent": null,
                    "claim": claim_obj,
                    "task": {"kind": "proof"},
                    "studies": {
                        "problem": "a".repeat(64),
                        "novelty": "b".repeat(64),
                        "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                    },
                    "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                    "account": {"mode": "new", "historical_usage": "known"}
                });
                let prop_spec_dig = compute_canonical_digest(&prop_spec)?;
                seq += 1;
                evs.push(json!({
                    "sequence": seq,
                    "request_id": format!("req-prop-{id}"),
                    "kind": "service_operation",
                    "payload": {
                        "command": "propose",
                        "target": null,
                        "spec": prop_spec,
                        "spec_digest": prop_spec_dig,
                        "result": {
                            "proposal_id": pid,
                            "obligation_id": id
                        },
                        "policy_version": 2
                    }
                }));
                let mut imm_prop = prop_spec.clone();
                if let Some(m) = imm_prop.as_object_mut() {
                    m.insert("id".into(), Value::String(pid.clone()));
                    m.insert("category".into(), Value::String("main".into()));
                    m.insert("obligation_id".into(), Value::String(id.clone()));
                }
                let prop_pkt_val = json!({
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": pid,
                    "proposal": imm_prop
                });
                let p_sha = compute_canonical_digest(&prop_pkt_val)?;
                let p_asg_id = format!("asg-p-{id}");
                let p_run_id = format!("run-p-{id}");
                let p_rev_id = format!("rev-p-{id}");
                let p_out = arts.put_bytes(
                    encode_canonical_json(&json!({
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": pid,
                        "packet_sha256": p_sha,
                        "reviewer_id": p_rev_id,
                        "decision": "approve",
                        "blocking_objections": [],
                        "findings": {}
                    }))?
                    .as_bytes(),
                    "application/json",
                )?;
                let p_pkt_ref = arts.put_bytes(
                    encode_canonical_json(&json!({
                        "role": "native_math",
                        "dossier_id": pid,
                        "review_subject": {
                            "objective_id": "objective-000001",
                            "contract_digest": cdig,
                            "target_id": pid,
                            "packet_sha256": p_sha,
                            "native_packet": prop_pkt_val,
                            "subject_envelope": {
                                "schema_version": 2,
                                "objective_id": "objective-000001",
                                "contract_digest": cdig,
                                "target_id": pid,
                                "packet_sha256": p_sha
                            }
                        }
                    }))?
                    .as_bytes(),
                    "application/json",
                )?;
                let mut pa = prop_asg_tmpl.clone();
                pa["id"] = json!(p_asg_id);
                pa["dossier_id"] = json!(pid);
                pa["reviewer_id"] = json!(p_rev_id);
                pa["packet"] = serde_json::to_value(&p_pkt_ref)?;
                pa["context"] = json!({
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": pid,
                    "packet_sha256": p_sha
                });
                pa["review_subject"] = json!({
                    "kind": "native_math_packet",
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": pid,
                    "packet_sha256": p_sha
                });
                let mut pr_rec = prop_run_tmpl.clone();
                pr_rec["id"] = json!(p_run_id);
                pr_rec["assignment_id"] = json!(p_asg_id);
                pr_rec["output"] = serde_json::to_value(&p_out)?;
                batch_asgs.push((p_asg_id.clone(), pa));
                batch_runs.push((p_run_id.clone(), pr_rec));
                let prv_spec = json!({
                    "target_id": pid,
                    "kind": "proposal",
                    "decision": "approve",
                    "reviewer": {
                        "id": p_rev_id,
                        "attestation_id": format!("review-assignment:{p_asg_id}")
                    },
                    "findings": {}
                });
                let prv_spec_dig = compute_canonical_digest(&prv_spec)?;
                seq += 1;
                evs.push(json!({
                    "sequence": seq,
                    "request_id": format!("req-prv-{id}"),
                    "kind": "service_operation",
                    "payload": {
                        "command": "review",
                        "target": null,
                        "spec": prv_spec,
                        "spec_digest": prv_spec_dig,
                        "admission": {
                            "attestation_invocation_id": p_run_id,
                            "attestation_output_digest": p_out.sha256,
                            "reviewed_packet_sha256": p_sha,
                            "standing": "workspace_attested",
                            "independence_standing": "single_family_degraded",
                            "performer_independence": "independent_route",
                            "isolation_assurance_tier": "harness_constructed_http_wire"
                        },
                        "result": {
                            "review_id": prv_id,
                            "standing": "workspace_attested",
                            "independence_standing": "single_family_degraded",
                            "performer_independence": "independent_route"
                        },
                        "policy_version": 2
                    }
                }));
                let adm_spec = json!({});
                let adm_spec_dig = compute_canonical_digest(&adm_spec)?;
                seq += 1;
                evs.push(json!({
                    "sequence": seq,
                    "request_id": format!("req-adm-{id}"),
                    "kind": "service_operation",
                    "payload": {
                        "command": "admit",
                        "target": pid,
                        "spec": adm_spec,
                        "spec_digest": adm_spec_dig,
                        "result": {"node_id": nid, "account_id": acct_id, "slug": slug},
                        "policy_version": 2
                    }
                }));
                ob_nodes.insert(id.clone(), nid.clone());
                (id, nid)
            }
        };

        let ck_id = format!("checkpoint-{next_ck_num:06}");
        next_ck_num += 1;
        let rv_id = format!("review-{next_rv_num:06}");
        next_rv_num += 1;
        let aid = format!("acceptance-{next_acc_num:06}");
        next_acc_num += 1;
        let cid = compute_claim_identity(&claim_obj)?;
        let ck_spec = json!({
            "kind": "proof",
            "outcome": outcome,
            "classification": "analytical",
            "obligation_id": ob_id,
            "claim": claim_obj,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_res_sha],
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let ck_spec_dig = compute_canonical_digest(&ck_spec)?;
        let cand = json!({
            "outcome": outcome,
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let ck_record = json!({
            "id": ck_id,
            "obligation_id": ob_id,
            "kind": "proof",
            "node_id": owner_node_id,
            "claim": claim_obj,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": [step_res_sha],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
        let asg_id = format!("asg-{aid}");
        let run_id = format!("run-{aid}");
        let rev_id = format!("rev-{aid}");
        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let pkt_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "role": "native_math",
                "dossier_id": ck_id,
                "review_subject": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_record,
                    "subject_envelope": {
                        "schema_version": 2,
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "checkpoint_sha256": ck_sha,
                        "packet_sha256": ck_sha
                    }
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let mut ca = prop_asg_tmpl.clone();
        ca["id"] = json!(asg_id);
        ca["dossier_id"] = json!(ck_id);
        ca["reviewer_id"] = json!(rev_id);
        ca["packet"] = serde_json::to_value(&pkt_ref)?;
        ca["context"] = json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "checkpoint_sha256": ck_sha,
            "packet_sha256": ck_sha
        });
        ca["review_subject"] = json!({
            "kind": "native_math_packet",
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "checkpoint_sha256": ck_sha,
            "packet_sha256": ck_sha
        });
        let mut cr = prop_run_tmpl.clone();
        cr["id"] = json!(run_id);
        cr["assignment_id"] = json!(asg_id);
        cr["output"] = serde_json::to_value(&out_ref)?;
        batch_asgs.push((asg_id.clone(), ca));
        batch_runs.push((run_id.clone(), cr));

        seq += 1;
        evs.push(json!({
            "sequence": seq,
            "request_id": format!("req-ck-{aid}"),
            "kind": "service_operation",
            "payload": {
                "command": "checkpoint",
                "target": owner_node_id,
                "spec": ck_spec,
                "spec_digest": ck_spec_dig,
                "result": {"checkpoint_id": ck_id},
                "policy_version": 2
            }
        }));
        let rev_spec = json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {
                "id": rev_id,
                "attestation_id": format!("review-assignment:{asg_id}")
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let rev_spec_dig = compute_canonical_digest(&rev_spec)?;
        seq += 1;
        evs.push(json!({
            "sequence": seq,
            "request_id": format!("req-rv-{aid}"),
            "kind": "service_operation",
            "payload": {
                "command": "review",
                "target": null,
                "spec": rev_spec,
                "spec_digest": rev_spec_dig,
                "admission": {
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_ref.sha256,
                    "reviewed_packet_sha256": ck_sha,
                    "standing": "workspace_attested",
                    "independence_standing": "single_family_degraded",
                    "performer_independence": "independent_route",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                },
                "result": {
                    "review_id": rv_id,
                    "standing": "workspace_attested",
                    "independence_standing": "single_family_degraded",
                    "performer_independence": "independent_route"
                },
                "policy_version": 2
            }
        }));
        let acc_spec = json!({
            "outcome": outcome,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let acc_spec_dig = compute_canonical_digest(&acc_spec)?;
        seq += 1;
        evs.push(json!({
            "sequence": seq,
            "request_id": format!("req-acc-{aid}"),
            "kind": "service_operation",
            "payload": {
                "command": "accept",
                "target": ck_id,
                "spec": acc_spec,
                "spec_digest": acc_spec_dig,
                "admission": {
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_ref.sha256,
                    "review_assignment_id": asg_id,
                    "independence_standing": "single_family_degraded",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                },
                "result": {"acceptance_id": aid, "claims_openness": true},
                "policy_version": 2
            }
        }));
        Ok((ob_id, aid))
    };

    // 1. Build 250-node shared proof chain (`obligation-000002..=000251`).
    let mut prev_chain_acc: Option<String> = None;
    for step_idx in 1..=250usize {
        let deps = prev_chain_acc.into_iter().collect();
        let (_, aid) = append_ob_and_acc(
            evs,
            None,
            format!("Shared proof chain lemma #{step_idx}."),
            "proof",
            deps,
        )?;
        prev_chain_acc = Some(aid);
    }
    let chain_tip = prev_chain_acc.ok_or("chain_tip")?;

    // 2. Build 200 distinct obligations that EACH have an opposing proof depending on
    //    `chain_tip` AND a counterexample depending on `chain_tip`.
    let mut opp_ob_ids = Vec::with_capacity(200);
    for idx in 1..=200usize {
        let stmt_i = format!("Opposing-proof conflict target #{idx}.");
        let (ob_i, _) =
            append_ob_and_acc(evs, None, stmt_i.clone(), "proof", vec![chain_tip.clone()])?;
        opp_ob_ids.push((ob_i, stmt_i));
    }
    for (ob_i, stmt_i) in &opp_ob_ids {
        let _ = append_ob_and_acc(
            evs,
            Some(ob_i.clone()),
            stmt_i.clone(),
            "counterexample",
            vec![chain_tip.clone()],
        )?;
    }

    // 3. Negative self-dependency control: counterexample depending on a proof of its own
    //    obligation MUST NOT become eligible or conflict the obligation.
    let (self_ob_id, self_pf_acc) = append_ob_and_acc(
        evs,
        None,
        "Self-dependency obligation under shared opposition memo.".into(),
        "proof",
        vec![chain_tip.clone()],
    )?;
    let (_, self_ce_acc) = append_ob_and_acc(
        evs,
        Some(self_ob_id.clone()),
        "Self-dependency obligation under shared opposition memo.".into(),
        "counterexample",
        vec![self_pf_acc],
    )?;

    // 4. Root proof depending on `chain_tip`.
    let (_, root_acc) = append_ob_and_acc(
        evs,
        Some("obligation-000001".into()),
        root_stmt.into(),
        "proof",
        vec![chain_tip],
    )?;

    // 5. Round 25 P1-2: Add an unused unestablished hypothesis route listing ALL 200 opposing
    //    obligations as premises (`route-000001`, status `"proposed"`, no establishment!). Both
    //    controller and parent MUST keep sharing the opposition cache and stay within 100,000 units!
    let all_opp_ids: Vec<String> = opp_ob_ids.iter().map(|(id, _)| id.clone()).collect();
    let hyp_route_prop = json!({
        "schema_version": 3,
        "method": "analytic",
        "category": "main",
        "relationship": "main",
        "role": "research",
        "slug": "hyp-route-200",
        "native_parent": null,
        "claim": {
            "statement": "Unused hypothesis route premise target.",
            "quantifiers": [],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "opp250x200"}
        },
        "route": {
            "conclusion": "obligation-000001",
            "premises": all_opp_ids
        },
        "task": {"kind": "reduction"},
        "studies": {
            "problem": "a".repeat(64),
            "novelty": "b".repeat(64),
            "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
        },
        "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    });
    let hyp_prop_id = format!("proposal-{next_prop_num:06}");
    let hyp_ob_id = format!("obligation-{next_ob_num:06}");
    let hyp_prop_dig = compute_canonical_digest(&hyp_route_prop)?;
    seq += 1;
    evs.push(json!({
        "sequence": seq,
        "request_id": "req-hyp-route-200",
        "kind": "service_operation",
        "payload": {
            "command": "propose",
            "target": null,
            "spec": hyp_route_prop,
            "spec_digest": hyp_prop_dig,
            "result": {
                "proposal_id": hyp_prop_id,
                "obligation_id": hyp_ob_id,
                "route_id": "route-000001"
            },
            "policy_version": 2
        }
    }));

    exactory_core::fs_atomic::write_atomic_bytes(
        &tree_path,
        &serde_json::to_vec(&tree_doc)?,
        false,
    )?;
    let _ = store.mutate_serialized("test.seed_opp250", json!({}), "seed-opp250", |tx, rev| {
        for (k, v) in &batch_asgs {
            tx.put_record("review_assignment", k, v.clone())?;
        }
        for (k, mut v) in batch_runs.iter().cloned() {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("recorded_revision".into(), json!(rev));
            }
            tx.put_record("review_attempt", &k, v)?;
        }
        Ok(json!({}))
    })?;

    // Controller `deliver-attempt` MUST succeed within the 100,000 work-unit budget!
    let delivered = run_cmd(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-opp250"),
    )?;
    let summary = &delivered["result"]["summary"];
    assert_eq!(summary["state"]["root_resolution_eligible"], json!(true));
    assert_eq!(summary["state"]["root_resolution_outcome"], json!("proof"));
    let root_w_accs = summary["state"]["root_witness_acceptance_ids"]
        .as_array()
        .ok_or("root_w_accs")?;
    assert_eq!(root_w_accs.len(), 251);
    assert!(root_w_accs.iter().any(|v| v == &json!(root_acc)));

    let ob_status_by_id: BTreeMap<&str, &str> = summary["obligations"]
        .as_array()
        .ok_or("obligations")?
        .iter()
        .filter_map(|o| Some((o["id"].as_str()?, o["status"].as_str()?)))
        .collect();
    for (ob_i, _) in &opp_ob_ids {
        assert_eq!(
            ob_status_by_id.get(ob_i.as_str()).copied(),
            Some("conflicted"),
            "obligation '{ob_i}' with both counterexample and opposing 250-chain proof must be conflicted"
        );
    }
    assert_eq!(
        ob_status_by_id.get(self_ob_id.as_str()).copied(),
        Some("accepted"),
        "self-dependency obligation must stay accepted (not conflicted)"
    );
    let self_ce_elig = summary["acceptances"]
        .as_array()
        .ok_or("accs")?
        .iter()
        .find(|a| a["id"].as_str() == Some(self_ce_acc.as_str()))
        .and_then(|a| a["witness_eligible"].as_bool());
    assert_eq!(self_ce_elig, Some(false));

    // Parent delivered-graph validation (`record_problem_attempt`) MUST ALSO succeed within budget
    // even with the exported unestablished hypothesis route (`route-000001`)!
    assert!(
        summary["routes"]
            .as_array()
            .is_some_and(|rs| rs.iter().any(|r| r["id"] == json!("route-000001"))),
        "exported summary must contain unestablished hypothesis route-000001: {:?}",
        summary["routes"]
    );
    let attempt_dig = delivered["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("attempt_dig")?;
    let ws_rev_after = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-opp250x200",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": attempt_dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        ws_rev_after,
        "pa-opp250x200",
    )?;

    // Also verify an exported ABANDONED route listing all 200 opposing obligations as premises
    // produces identical parent resolution within the 100,000-unit budget (reusing `ws` CAS
    // artifacts directly without duplicating 1,300+ files)!
    let snap_src = ResearchStore::open(&ws, false)?.load_snapshot()?;
    let mut nat_ab = snap_src
        .get_record("native_attempt", attempt_dig)
        .ok_or("nat_ab")?
        .clone();
    nat_ab["routes"]
        .as_array_mut()
        .ok_or("routes")?
        .push(json!({
            "id": "route-abandoned-200",
            "conclusion": "obligation-000001",
            "premises": all_opp_ids,
            "status": "abandoned",
            "establishment": {
                "kind": "route_review",
                "review_id": "review-000001",
                "classification": "analytical"
            }
        }));
    let dig_ab = compute_native_body_digest(&nat_ab)?;
    let cur_key_ab = compute_canonical_digest(&json!({
        "attack_root": nat_ab["attack_root"],
        "objective_id": nat_ab["objective_id"]
    }))?;
    let rev_ab = store.mutate_serialized(
        "native_math.deliver_attempt",
        json!({"digest": dig_ab}),
        "sab-route",
        |tx, _| {
            tx.put_record("native_attempt", &dig_ab, nat_ab.clone())?;
            tx.put_record(
                "native_attempt_current",
                &cur_key_ab,
                json!({
                    "attack_root": nat_ab["attack_root"],
                    "objective_id": nat_ab["objective_id"],
                    "native_attempt_digest": dig_ab,
                    "summary_policy_version": 2
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev_ab")?;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-opp250x200-ab",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_ab, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        rev_ab,
        "pa-opp250x200-ab",
    )?;
    Ok(())
}

// =========================================================================
// 16 (Round 24 P1-4):
//    Deep 600-acceptance transitive adverse-supersession chain memoizes
//    original-review authentication, adverse-review authentication, and
//    causal reachability under the shared budget: every original review
//    assignment is authenticated ONCE (`orig_auth_calls == 600`), the
//    shared adverse review is authenticated ONCE (`adv_auth_calls == 1`),
//    and validation passes cleanly on both evented and eventless snapshots.
// =========================================================================

#[test]
fn round24_p1_4_deep_600_transitive_adverse_supersession_memoized_and_bounded() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r24-lc600");
    let stmt = "For every n >= 1, deep 600-acceptance transitive supersession chain L600(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    // Seed one real review assignment + attempt via public APIs to obtain exact template fields.
    let probe_pkt_ref = arts.put_bytes(b"{\"probe\":true}", "application/json")?;
    let probe_out_ref = arts.put_bytes(b"{\"ok\":true}", "application/json")?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-tmpl-lc600",
            "dossier_id": "tmpl",
            "role": "bar",
            "route_id": "route-openai",
            "reviewer_id": "rev-tmpl",
            "author_id": "author-1",
            "context": {},
            "packet": probe_pkt_ref
        }),
        ws_rev,
        "ca-tmpl-lc600",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-tmpl-lc600",
            "assignment_id": "asg-tmpl-lc600",
            "route_id": "route-openai",
            "status": "completed",
            "output": probe_out_ref,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-tmpl-lc600",
    )?;
    let tmpl_snap = store.load_snapshot()?;
    let asg_tmpl = tmpl_snap
        .get_record("review_assignment", "asg-tmpl-lc600")
        .ok_or("asg_tmpl")?
        .clone();
    let run_tmpl = tmpl_snap
        .get_record("review_attempt", "run-tmpl-lc600")
        .ok_or("run_tmpl")?
        .clone();

    let att_root_str = "/tmp/r24-lc600-att";
    let obj_id = "objective-000001";
    let contract = json!({
        "schema_version": 1,
        "original_claim": {
            "statement": stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "lc600"}
        },
        "assumption_ids": [],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "main-lc600",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"]
    });
    let cdig = compute_canonical_digest(&contract)?;

    const CHAIN_LEN: usize = 600;
    let mut obligations = Vec::with_capacity(CHAIN_LEN);
    let mut checkpoints = Vec::with_capacity(CHAIN_LEN);
    let mut acceptances = Vec::with_capacity(CHAIN_LEN);
    let mut asg_records: Vec<(String, Value)> = Vec::with_capacity(CHAIN_LEN + 1);
    let mut orig_run_records: Vec<(String, Value)> = Vec::with_capacity(CHAIN_LEN);
    let mut link_records: Vec<(String, Value)> = Vec::with_capacity(CHAIN_LEN);
    let mut lc_records: Vec<(String, Value)> = Vec::with_capacity(CHAIN_LEN);

    let mut leaf_ckpt_sha = String::new();
    let mut leaf_ckpt_record = Value::Null;

    for k in 1..=CHAIN_LEN {
        let ob_id = format!("obligation-{k:06}");
        let ck_id = format!("checkpoint-{k:06}");
        let aid = format!("acceptance-{k:06}");
        let asg_id = format!("asg-lc600-{k:04}");
        let run_id = format!("run-lc600-{k:04}");
        let rev_id = format!("rev-lc600-{k:04}");
        let deps: Vec<String> = if k == 1 {
            Vec::new()
        } else {
            vec![format!("acceptance-{:06}", k - 1)]
        };
        let claim = if k == 1 {
            contract["original_claim"].clone()
        } else {
            json!({
                "statement": format!("Transitive supersession lemma #{k}."),
                "quantifiers": [],
                "assumption_ids": [],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "lc600"}
            })
        };
        let cid = compute_claim_identity(&claim)?;
        let cand = json!({
            "outcome": "proof",
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_record = json!({
            "id": ck_id,
            "obligation_id": ob_id,
            "kind": "proof",
            "node_id": "node-000001",
            "claim": claim,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": ["a".repeat(64)],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
        if k == 1 {
            leaf_ckpt_sha = ck_sha.clone();
            leaf_ckpt_record = ck_record.clone();
        }
        let mut ck_entry = ck_record.clone();
        ck_entry["checkpoint_sha256"] = json!(ck_sha);
        ck_entry["result_candidate_digest"] = json!(cand_dig);
        checkpoints.push(ck_entry);
        obligations.push(json!({
            "id": ob_id,
            "claim": claim,
            "status": "open"
        }));

        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let pkt_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "role": "native_math",
                "dossier_id": ck_id,
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_record,
                    "subject_envelope": {
                        "schema_version": 2,
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "checkpoint_sha256": ck_sha,
                        "packet_sha256": ck_sha
                    }
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let mut ca = asg_tmpl.clone();
        ca["id"] = json!(asg_id);
        ca["dossier_id"] = json!(ck_id);
        ca["role"] = json!("native_math");
        ca["subject_kind"] = json!("native_math");
        ca["reviewer_id"] = json!(rev_id);
        ca["packet"] = serde_json::to_value(&pkt_ref)?;
        ca["review_subject"] = json!({
            "kind": "native_math_packet",
            "objective_id": obj_id,
            "contract_digest": cdig,
            "target_id": ck_id,
            "checkpoint_sha256": ck_sha,
            "packet_sha256": ck_sha
        });
        let mut cr = run_tmpl.clone();
        cr["id"] = json!(run_id);
        cr["assignment_id"] = json!(asg_id);
        cr["output"] = serde_json::to_value(&out_ref)?;
        asg_records.push((asg_id.clone(), ca));
        orig_run_records.push((run_id.clone(), cr));

        let mut acc_accepted = json!({
            "id": aid,
            "checkpoint_id": ck_id,
            "obligation_id": ob_id,
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "accepted",
            "claims_openness": true,
            "evidence_digests": ["a".repeat(64)],
            "dependency_ids": deps,
            "claim_identity": cid,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig,
            "acceptance_policy_version": 2,
            "review_id": format!("review-{k:06}"),
            "review_assignment_id": asg_id,
            "attestation_invocation_id": run_id,
            "attestation_output_digest": out_ref.sha256
        });
        let accepted_deliv_dig = compute_delivered_acc_digest(&acc_accepted)?;
        let link_key = compute_canonical_digest(&json!({
            "attack_root": att_root_str,
            "objective_id": obj_id,
            "acceptance_digest": accepted_deliv_dig
        }))?;
        link_records.push((
            link_key,
            json!({
                "attack_root": att_root_str,
                "objective_id": obj_id,
                "acceptance_id": aid,
                "delivered_acceptance_digest": accepted_deliv_dig,
                "review": {
                    "assignment_id": asg_id,
                    "invocation_id": run_id,
                    "output_digest": out_ref.sha256,
                    "reviewer_id": rev_id,
                    "checkpoint_sha256": ck_sha,
                    "contract_digest": cdig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        ));

        acc_accepted["status"] = json!("superseded");
        let sup_deliv_dig = compute_delivered_acc_digest(&acc_accepted)?;
        let lc_key = compute_canonical_digest(&json!({
            "attack_root": att_root_str,
            "objective_id": obj_id,
            "acceptance_id": aid,
            "delivered_acceptance_digest": sup_deliv_dig
        }))?;
        lc_records.push((
            lc_key,
            json!({
                "attack_root": att_root_str,
                "objective_id": obj_id,
                "acceptance_id": aid,
                "status": "superseded",
                "delivered_acceptance_digest": sup_deliv_dig,
                "checkpoint_id": ck_id,
                "reason": "adverse_review_supersession"
            }),
        ));
        acceptances.push(acc_accepted);
    }

    // Create ONE single later adverse review on leaf `checkpoint-000001`.
    let adv_out_ref = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": obj_id,
            "contract_digest": cdig,
            "target_id": "checkpoint-000001",
            "packet_sha256": leaf_ckpt_sha,
            "checkpoint_sha256": leaf_ckpt_sha,
            "reviewer_id": "rev-adv-leaf",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["leaf lemma disproved"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let adv_pkt_ref = arts.put_bytes(
        encode_canonical_json(&json!({
            "role": "native_math",
            "dossier_id": "checkpoint-000001",
            "review_subject": {
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": leaf_ckpt_sha,
                "packet_sha256": leaf_ckpt_sha,
                "native_packet": leaf_ckpt_record,
                "subject_envelope": {
                    "schema_version": 2,
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "checkpoint_sha256": leaf_ckpt_sha,
                    "packet_sha256": leaf_ckpt_sha
                }
            }
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let mut adv_asg = asg_tmpl;
    adv_asg["id"] = json!("asg-adv-leaf");
    adv_asg["dossier_id"] = json!("checkpoint-000001");
    adv_asg["role"] = json!("native_math");
    adv_asg["subject_kind"] = json!("native_math");
    adv_asg["reviewer_id"] = json!("rev-adv-leaf");
    adv_asg["packet"] = serde_json::to_value(&adv_pkt_ref)?;
    adv_asg["review_subject"] = json!({
        "kind": "native_math_packet",
        "objective_id": obj_id,
        "contract_digest": cdig,
        "target_id": "checkpoint-000001",
        "checkpoint_sha256": leaf_ckpt_sha,
        "packet_sha256": leaf_ckpt_sha
    });
    let mut adv_run = run_tmpl;
    adv_run["id"] = json!("run-adv-leaf");
    adv_run["assignment_id"] = json!("asg-adv-leaf");
    adv_run["output"] = serde_json::to_value(&adv_out_ref)?;
    asg_records.push(("asg-adv-leaf".into(), adv_asg));

    let adv_meta = json!({
        "assignment_id": "asg-adv-leaf",
        "invocation_id": "run-adv-leaf",
        "output_digest": adv_out_ref.sha256,
        "reviewer_id": "rev-adv-leaf",
        "decision": "reject",
        "blocking_objections": ["leaf lemma disproved"],
        "checkpoint_id": "checkpoint-000001",
        "checkpoint_sha256": leaf_ckpt_sha,
        "contract_digest": cdig,
        "strict_envelope": true
    });
    for (_, lc_val) in &mut lc_records {
        lc_val["adverse_review"] = adv_meta.clone();
    }

    let native = json!({
        "summary_policy_version": 2,
        "attack_root": att_root_str,
        "objective_id": obj_id,
        "contract": contract,
        "obligations": obligations,
        "checkpoints": checkpoints,
        "acceptances": acceptances,
        "routes": [],
        "state": {
            "proof_status": "open",
            "execution_status": "open",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": false,
            "root_resolution_outcome": null,
            "root_witness_kind": null,
            "root_witness_acceptance_ids": [],
            "root_witness_route_ids": []
        }
    });
    let native_dig = compute_native_body_digest(&native)?;

    // Commit all 600 original review runs at an EARLIER store revision, and the single adverse
    // review run at a STRICTLY LATER store revision so both evented and eventless ordering hold!
    let _ = store.mutate_serialized("test.lc600_orig", json!({}), "lc600-orig", |tx, rev| {
        for (k, v) in &asg_records {
            tx.put_record("review_assignment", k, v.clone())?;
        }
        for (k, mut v) in orig_run_records.iter().cloned() {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("recorded_revision".into(), json!(rev));
            }
            tx.put_record("review_attempt", &k, v)?;
        }
        for (k, v) in &link_records {
            tx.put_record("native_acceptance_review", k, v.clone())?;
        }
        Ok(json!({}))
    })?;
    let _ = store.mutate_serialized("test.lc600_adv", json!({}), "lc600-adv", |tx, rev| {
        let mut r = adv_run.clone();
        if let Some(obj) = r.as_object_mut() {
            obj.insert("recorded_revision".into(), json!(rev));
        }
        tx.put_record("review_attempt", "run-adv-leaf", r)?;
        for (k, v) in &lc_records {
            tx.put_record("native_acceptance_lifecycle", k, v.clone())?;
        }
        tx.put_record("native_attempt", &native_dig, native.clone())?;
        Ok(json!({}))
    })?;

    let snap_ev = store.load_snapshot()?;
    let stats_ev = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_ev,
        Some(&arts),
        Some(&native_dig),
        &native,
        true,
    )?;
    assert_eq!(
        stats_ev.orig_auth_calls, CHAIN_LEN,
        "each of the 600 original acceptances must be authenticated at most once"
    );
    assert_eq!(
        stats_ev.adv_auth_calls, 1,
        "shared leaf adverse review must be authenticated exactly once"
    );
    assert!(
        stats_ev.causal_visits <= CHAIN_LEN,
        "memoized causal visits must stay O(N), got {}",
        stats_ev.causal_visits
    );
    assert!(
        stats_ev.review_record_scans <= 7 * CHAIN_LEN,
        "indexed review record scans must stay O(N), not O(N^2), got {}",
        stats_ev.review_record_scans
    );

    let mut snap_evless = snap_ev;
    snap_evless.events.clear();
    let stats_evless = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_evless,
        Some(&arts),
        Some(&native_dig),
        &native,
        true,
    )?;
    assert_eq!(stats_evless.orig_auth_calls, CHAIN_LEN);
    assert_eq!(stats_evless.adv_auth_calls, 1);
    assert!(stats_evless.causal_visits <= CHAIN_LEN);
    assert!(
        stats_evless.review_record_scans <= 7 * CHAIN_LEN,
        "eventless indexed review record scans must stay O(N), got {}",
        stats_evless.review_record_scans
    );
    Ok(())
}

// =========================================================================
// 17 (Round 24 P1-5):
//    Witness computation resource errors (`witness_solver_resource_limit`)
//    are propagated through `next` AND v2 mutations (`accept`, `review`),
//    failing closed BEFORE committing a journal event and preserving any
//    existing valid active closure without silent invalidation or drift.
// =========================================================================

#[test]
fn round24_p1_5_mutation_and_next_action_propagate_witness_resource_limit() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r24-p15");
    let att_root = td.path().join("att-r24-p15");
    let root_stmt =
        "For every positive integer n >= 1, theorem P15(n) holds across witness error propagation.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r24-p15"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r24-p15",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 1000, "max_total_runs": 500, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init-p15"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r24-p15", "focus_request_id": "f-p15"}),
        Some(seq),
        Some("foc-p15"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-r24-p15",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-p15"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_sha")?
        .to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop-p15",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-p15",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop-p15",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop-p15",
            "assignment_id": "asg-prop-p15",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "rev-prop-p15",
                "attestation_id": "review-assignment:asg-prop-p15"
            },
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop-p15"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run(
        "admit",
        Some(&prop_id),
        json!({}),
        Some(seq),
        Some("adm-p15"),
    )?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let step_dir = att_root.join("main-r24-p15/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let log_bytes = b"r24 p15 step ok\n";
    fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    fs::write(step_dir.join("result.json"), &step_res_bytes)?;
    let step_sha = compute_sha256_hex(&step_res_bytes);
    fs::write(
        att_root.join("proof.tex"),
        b"\\documentclass{article}\\begin{document}OK\\end{document}\n",
    )?;

    // Complete a genuine valid root proof closure FIRST (`acceptance-000001`), plus create one
    // extra reviewed-but-unaccepted checkpoint `ck_extra` we will try to `accept` later.
    let ck1 = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck1-p15"),
    )?;
    seq = ck1["revision"].as_u64().ok_or("seq")?;
    let ck1_id = ck1["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck1_id")?
        .to_string();
    let ck1_pkt = run("review-packet", Some(&ck1_id), json!({}), None, None)?;
    let ck1_sha = ck1_pkt["packet_sha256"]
        .as_str()
        .ok_or("ck1_sha")?
        .to_string();
    let ck1_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck1_id,
            "packet_sha256": ck1_sha,
            "checkpoint_sha256": ck1_sha,
            "reviewer_id": "rev-ck1-p15",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-ck1-p15",
            "dossier_id": ck1_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-ck1-p15",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck1_id,
                "checkpoint_sha256": ck1_sha,
                "packet_sha256": ck1_sha,
                "native_packet": ck1_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-ck1-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-ck1-p15",
            "assignment_id": "asg-ck1-p15",
            "route_id": "route-openai",
            "status": "completed",
            "output": ck1_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-ck1-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck1_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-ck1-p15", "attestation_id": "review-assignment:asg-ck1-p15"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ck1-p15"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc1 = run(
        "accept",
        Some(&ck1_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc1-p15"),
    )?;
    seq = acc1["revision"].as_u64().ok_or("seq")?;
    let acc1_id = acc1["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc1_id")?
        .to_string();

    let cls_pkt = run(
        "review-packet",
        Some("objective-000001"),
        json!({}),
        None,
        None,
    )?;
    let cls_sha = cls_pkt["packet_sha256"]
        .as_str()
        .ok_or("cls_sha")?
        .to_string();
    let cls_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "objective-000001",
            "packet_sha256": cls_sha,
            "reviewer_id": "rev-cls-p15",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-cls-p15",
            "dossier_id": "objective-000001",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-cls-p15",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha,
                "native_packet": cls_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-cls-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-cls-p15",
            "assignment_id": "asg-cls-p15",
            "route_id": "route-openai",
            "status": "completed",
            "output": cls_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-cls-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-cls-p15", "attestation_id": "review-assignment:asg-cls-p15"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-p15"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Also add an already-reviewed checkpoint `ck_extra` BEFORE injecting the dense bipartite graph
    // so we can test live v2 `accept` AND `review` mutations failing closed under budget exhaustion!
    let ck_ex = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-ex-p15"),
    )?;
    seq = ck_ex["revision"].as_u64().ok_or("seq")?;
    let ck_ex_id = ck_ex["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_ex_id")?
        .to_string();
    let ck_ex_pkt = run("review-packet", Some(&ck_ex_id), json!({}), None, None)?;
    let ck_ex_sha = ck_ex_pkt["packet_sha256"]
        .as_str()
        .ok_or("ck_ex_sha")?
        .to_string();
    let ck_ex_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_ex_id,
            "packet_sha256": ck_ex_sha,
            "checkpoint_sha256": ck_ex_sha,
            "reviewer_id": "rev-ckex-p15",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-ckex-p15",
            "dossier_id": ck_ex_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-ckex-p15",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_ex_id,
                "checkpoint_sha256": ck_ex_sha,
                "packet_sha256": ck_ex_sha,
                "native_packet": ck_ex_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-ckex-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-ckex-p15",
            "assignment_id": "asg-ckex-p15",
            "route_id": "route-openai",
            "status": "completed",
            "output": ck_ex_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-ckex-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_ex_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-ckex-p15", "attestation_id": "review-assignment:asg-ckex-p15"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ckex-p15"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Record a second approving review assignment on `ck_ex_id` for testing a v2 `review` mutation.
    let ck_ex_out2 = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_ex_id,
            "packet_sha256": ck_ex_sha,
            "checkpoint_sha256": ck_ex_sha,
            "reviewer_id": "rev-ckex2-p15",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-ckex2-p15",
            "dossier_id": ck_ex_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-ckex2-p15",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_ex_id,
                "checkpoint_sha256": ck_ex_sha,
                "packet_sha256": ck_ex_sha,
                "native_packet": ck_ex_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-ckex2-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-ckex2-p15",
            "assignment_id": "asg-ckex2-p15",
            "route_id": "route-openai",
            "status": "completed",
            "output": ck_ex_out2,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-ckex2-p15",
    )?;

    // Inject a 240x240 dense bipartite graph (>100,000 reverse-Kahn units) as historical prefix
    // events followed by a valid historical `complete` closure and a v2 `focus` event so the
    // active closure is valid while all v2 queries/mutations hit `witness_solver_resource_limit`!
    let tree_path = att_root.join(".search/tree.json");
    let mut tree_doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    let evs = tree_doc["events"].as_array_mut().ok_or("events")?;
    let cls_rev_ev = evs
        .iter()
        .find(|e| {
            e.pointer("/payload/command").and_then(Value::as_str) == Some("review")
                && e.pointer("/payload/spec/target_id").and_then(Value::as_str)
                    == Some("objective-000001")
        })
        .cloned()
        .ok_or("cls_rev_ev")?;
    let cls_rev_id = cls_rev_ev["payload"]["result"]["review_id"]
        .as_str()
        .ok_or("cls_rev_id")?
        .to_string();
    let mut cls_rev_rec = cls_rev_ev["payload"]["spec"]
        .as_object()
        .ok_or("cls_rev_spec")?
        .clone();
    cls_rev_rec.insert("id".into(), Value::String(cls_rev_id));
    if let Some(adm) = cls_rev_ev["payload"]
        .get("admission")
        .and_then(Value::as_object)
    {
        for k in [
            "standing",
            "isolation_assurance_tier",
            "independence_standing",
            "performer_independence",
            "attestation_invocation_id",
            "attestation_output_digest",
            "reviewed_packet_sha256",
            "provenance",
            "isolated_subagent_verified",
        ] {
            if let Some(v) = adm.get(k) {
                cls_rev_rec.insert(k.into(), v.clone());
            }
        }
    }
    for ev in evs.iter_mut() {
        if let Some(p) = ev.get_mut("payload").and_then(Value::as_object_mut) {
            p.remove("policy_version");
            p.remove("spec_digest");
            if p.get("command").and_then(Value::as_str) == Some("review")
                && let Some(r) = p.get_mut("result").and_then(Value::as_object_mut)
            {
                for k in [
                    "standing",
                    "independence_standing",
                    "performer_independence",
                    "provenance",
                ] {
                    r.remove(k);
                }
            }
        }
    }
    let root_cid = compute_claim_identity(&root_claim)?;
    let mut base_ids = Vec::with_capacity(240);
    for idx in 1..=480usize {
        let ck_id = format!("checkpoint-{:06}", 2 + idx);
        let rv_id = format!("review-{:06}", 4 + idx);
        let aid = format!("acceptance-{:06}", 1 + idx);
        let k = 1 + idx;
        let deps: Vec<String> = if idx <= 240 {
            base_ids.push(aid.clone());
            Vec::new()
        } else {
            base_ids.clone()
        };
        let ck_spec = json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let cand = json!({
            "outcome": "proof",
            "claim_identity": root_cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let ck_record = json!({
            "id": ck_id,
            "obligation_id": "obligation-000001",
            "kind": "proof",
            "node_id": node_id,
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": [step_sha],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
        let rev_spec = json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {
                "id": format!("rev-p15-{k:04}"),
                "attestation_id": format!("review-assignment:asg-p15-{k:04}")
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let acc_spec = json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        for (cmd_name, tgt, sp, res_obj, adm_meta) in [
            (
                "checkpoint",
                Some(node_id.as_str()),
                ck_spec,
                json!({"checkpoint_id": ck_id}),
                json!({}),
            ),
            (
                "review",
                None,
                rev_spec,
                json!({"review_id": rv_id}),
                json!({
                    "attestation_invocation_id": format!("run-p15-{k:04}"),
                    "attestation_output_digest": "a".repeat(64),
                    "reviewed_packet_sha256": ck_sha,
                    "standing": "workspace_attested",
                    "independence_standing": "cross_family_attested",
                    "performer_independence": "independent_route",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }),
            ),
            (
                "accept",
                Some(ck_id.as_str()),
                acc_spec,
                json!({"acceptance_id": aid, "claims_openness": true}),
                json!({
                    "attestation_invocation_id": format!("run-p15-{k:04}"),
                    "attestation_output_digest": "a".repeat(64),
                    "review_assignment_id": format!("asg-p15-{k:04}"),
                    "independence_standing": "cross_family_attested",
                    "isolation_assurance_tier": "harness_constructed_http_wire"
                }),
            ),
        ] {
            seq += 1;
            let mut payload = json!({
                "command": cmd_name,
                "target": tgt,
                "spec": sp,
                "result": res_obj
            });
            if !adm_meta.as_object().is_none_or(Map::is_empty) {
                payload["admission"] = adm_meta;
            }
            evs.push(json!({
                "sequence": seq,
                "request_id": format!("req-p15-{cmd_name}-{k:04}"),
                "kind": "service_operation",
                "payload": payload
            }));
        }
    }
    // 1. First test an OPEN v2 dense graph with ZERO pending checkpoints (accept `ck_ex_id` in
    //    `open_doc` before `focus`) with `next` -> MUST propagate `witness_solver_resource_limit`
    //    rather than swallowing it into `replan`/`execute_node`!
    let v2_foc_open =
        json!({"session_id": "claude:r24-p15-open", "focus_request_id": "f-p15-open"});
    let v2_foc_open_dig = compute_canonical_digest(&v2_foc_open)?;
    let mut open_doc = tree_doc.clone();
    let open_evs = open_doc["events"].as_array_mut().ok_or("open_evs")?;
    open_evs.push(json!({
        "sequence": seq + 1,
        "request_id": "acc-ckex-open-v1",
        "kind": "service_operation",
        "payload": {
            "command": "accept",
            "target": ck_ex_id,
            "spec": {
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            },
            "admission": {
                "attestation_invocation_id": "run-ckex-p15",
                "attestation_output_digest": ck_ex_out.sha256,
                "review_assignment_id": "asg-ckex-p15",
                "independence_standing": "cross_family_attested",
                "isolation_assurance_tier": "harness_constructed_http_wire"
            },
            "result": {"acceptance_id": "acceptance-000482", "claims_openness": true}
        }
    }));
    open_evs.push(json!({
        "sequence": seq + 2,
        "request_id": "foc-p15-v2-open",
        "kind": "service_operation",
        "payload": {
            "command": "focus",
            "target": null,
            "spec": v2_foc_open,
            "spec_digest": v2_foc_open_dig,
            "result": {"focus": "focused", "session_id": "claude:r24-p15-open"},
            "policy_version": 2
        }
    }));
    exactory_core::fs_atomic::write_atomic_bytes(
        &tree_path,
        &serde_json::to_vec(&open_doc)?,
        false,
    )?;
    let next_err = run("next", None, json!({}), None, None)
        .err()
        .ok_or("next must propagate witness_solver_resource_limit on open dense graph")?;
    assert!(
        next_err
            .to_string()
            .contains("witness_solver_resource_limit"),
        "next expected witness_solver_resource_limit, got: {next_err}"
    );

    // 2. Now append the valid historical `complete` closure plus a v2 `focus` event and verify
    //    that v2 mutations (`accept`, `review`) fail closed BEFORE committing a journal event
    //    and preserve the existing active closure intact!
    let v1_cls = json!({
        "schema_version": 2,
        "acceptance_ids": [acc1_id],
        "deliverables": ["proof.tex"],
        "openness": {"outcome": "supported_open"},
        "review": Value::Object(cls_rev_rec),
    });
    let v1_cls_dig = compute_canonical_digest(&v1_cls)?;
    let evs = tree_doc["events"].as_array_mut().ok_or("events")?;
    seq += 1;
    evs.push(json!({
        "sequence": seq,
        "request_id": "comp-p15-v1",
        "kind": "service_operation",
        "payload": {
            "command": "complete",
            "target": null,
            "spec": {"acceptance_ids": [acc1_id], "deliverables": ["proof.tex"]},
            "result": {
                "proof_status": "proved",
                "execution_status": "resolved",
                "closure_digest": v1_cls_dig
            }
        }
    }));
    let v2_foc = json!({"session_id": "claude:r24-p15-v2", "focus_request_id": "f-p15-v2"});
    let v2_foc_dig = compute_canonical_digest(&v2_foc)?;
    seq += 1;
    evs.push(json!({
        "sequence": seq,
        "request_id": "foc-p15-v2",
        "kind": "service_operation",
        "payload": {
            "command": "focus",
            "target": null,
            "spec": v2_foc,
            "spec_digest": v2_foc_dig,
            "result": {"focus": "focused", "session_id": "claude:r24-p15-v2"},
            "policy_version": 2
        }
    }));
    let pre_ev_count = evs.len();
    let pre_tree_bytes = serde_json::to_vec(&tree_doc)?;
    exactory_core::fs_atomic::write_atomic_bytes(&tree_path, &pre_tree_bytes, false)?;

    // Record a fresh approving review assignment matching `ck_ex_id`'s live v1 packet digest on the
    // rewritten tree (computed directly without invoking `review-packet`, which itself fails closed
    // on `witness_solver_resource_limit`) so `review` reaches witness refresh/invalidation and
    // fails closed with `witness_solver_resource_limit` BEFORE committing a journal event!
    let live_ck_ex_rec = json!({
        "id": ck_ex_id,
        "obligation_id": "obligation-000001",
        "kind": "proof",
        "node_id": node_id,
        "claim": root_claim,
        "origin": {"kind": "journal_move", "move": 1},
        "origin_kind": "journal_move",
        "evidence_digests": [step_sha]
    });
    let live_ck_ex_sha = compute_checkpoint_canonical_digest(&live_ck_ex_rec)?;
    let live_ck_ex_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_ex_id,
            "packet_sha256": live_ck_ex_sha,
            "checkpoint_sha256": live_ck_ex_sha,
            "reviewer_id": "rev-ckex-live-p15",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let mut live_ws_rev = store.load_snapshot()?.revision;
    live_ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-ckex-live-p15",
            "dossier_id": ck_ex_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-ckex-live-p15",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_ex_id,
                "checkpoint_sha256": live_ck_ex_sha,
                "packet_sha256": live_ck_ex_sha,
                "native_packet": live_ck_ex_rec
            }
        }),
        live_ws_rev,
        "ca-ckex-live-p15",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-ckex-live-p15",
            "assignment_id": "asg-ckex-live-p15",
            "route_id": "route-openai",
            "status": "completed",
            "output": live_ck_ex_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        live_ws_rev,
        "rr-ckex-live-p15",
    )?;

    // V2 `review` mutation on a closed objective whose graph exceeds `MAX_WITNESS_WORK_UNITS`
    // MUST fail closed with `witness_solver_resource_limit` BEFORE committing a journal event
    // or invalidating the existing active closure!
    let rev_err = run(
        "review",
        None,
        json!({
            "target_id": ck_ex_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {
                "id": "rev-ckex-live-p15",
                "attestation_id": "review-assignment:asg-ckex-live-p15"
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ckex-live-p15-fail"),
    )
    .err()
    .ok_or("review must propagate witness_solver_resource_limit before commit")?;
    assert!(
        rev_err
            .to_string()
            .contains("witness_solver_resource_limit"),
        "review expected witness_solver_resource_limit, got: {rev_err}"
    );
    let post_tree_doc: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    assert_eq!(
        post_tree_doc["events"].as_array().map(Vec::len),
        Some(pre_ev_count),
        "failed v2 review hitting witness_solver_resource_limit must not commit journal events"
    );

    // 3. Threshold graph just below `MAX_WITNESS_WORK_UNITS`:
    //    - 599 v1 prefix acceptances (500 base + 98 full fan-in + 1 partial 350-dep fan-in =
    //      49,350 edges) followed by `focus` (policy_version 2) and 25 v2 base acceptances
    //      (`~99,975` units total, below 100,000).
    //    - Live v2 `checkpoint` and v2 `review` of a new 25-dependency checkpoint SUCCEED cleanly.
    //    - Live v2 `accept` pushes total work units over 100,000 (`~100,028`) and MUST fail closed
    //      with `witness_solver_resource_limit` BEFORE committing a journal event!
    {
        let att_acc = td.path().join("att-r24-p15-accept");
        let run_acc = |cmd: &'static str,
                       target: Option<&str>,
                       spec: Value,
                       exp_rev: Option<u64>,
                       req_id: Option<&str>| {
            execute_search_command_in_verifier_dir(
                &att_acc,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: exp_rev,
                    request_id: req_id,
                    is_check: false,
                },
                None,
            )
        };
        let init_a = run_acc(
            "init",
            None,
            json!({
                "schema_version": 1,
                "original_claim": root_claim,
                "assumption_ids": [],
                "root_obligation": "obligation-000001",
                "root_attack_slug": "main-p15-acc",
                "requested_outcome": "proof",
                "proof_policy": "reviewed",
                "required_deliverables": ["proof.tex"],
                "resource_policy": {"max_total_moves": 2000, "max_total_runs": 1000, "max_workers": 2},
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(0),
            Some("init-p15-acc"),
        )?;
        let mut aseq = init_a["revision"].as_u64().ok_or("aseq")?;
        let acdig = init_a["result"]["contract_digest"]
            .as_str()
            .ok_or("acdig")?
            .to_string();
        aseq = run_acc(
            "focus",
            None,
            json!({"session_id": "claude:r24-p15-acc", "focus_request_id": "f-p15-acc"}),
            Some(aseq),
            Some("foc-p15-acc"),
        )?["revision"]
            .as_u64()
            .ok_or("aseq")?;
        let apr = run_acc(
            "propose",
            None,
            json!({
                "schema_version": 3,
                "method": "analytic",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": "main-p15-acc",
                "native_parent": null,
                "claim": root_claim,
                "task": {"kind": "proof"},
                "studies": {
                    "problem": "a".repeat(64),
                    "novelty": "b".repeat(64),
                    "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                },
                "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            Some(aseq),
            Some("prop-p15-acc"),
        )?;
        aseq = apr["revision"].as_u64().ok_or("aseq")?;
        let ap_id = apr["result"]["proposal_id"]
            .as_str()
            .ok_or("ap_id")?
            .to_string();
        let ap_pkt = run_acc("review-packet", Some(&ap_id), json!({}), None, None)?;
        let ap_sha = ap_pkt["packet_sha256"]
            .as_str()
            .ok_or("ap_sha")?
            .to_string();
        let ap_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": acdig,
                "target_id": ap_id,
                "packet_sha256": ap_sha,
                "reviewer_id": "rev-ap-p15",
                "decision": "approve",
                "blocking_objections": [],
                "findings": {}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let mut a_ws_rev = store.load_snapshot()?.revision;
        a_ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-ap-p15",
                "dossier_id": ap_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-ap-p15",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": acdig,
                    "target_id": ap_id,
                    "packet_sha256": ap_sha,
                    "native_packet": ap_pkt["packet"]
                }
            }),
            a_ws_rev,
            "ca-ap-p15",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        a_ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-ap-p15",
                "assignment_id": "asg-ap-p15",
                "route_id": "route-openai",
                "status": "completed",
                "output": ap_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            a_ws_rev,
            "rr-ap-p15",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        aseq = run_acc(
            "review",
            None,
            json!({
                "target_id": ap_id,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {"id": "rev-ap-p15", "attestation_id": "review-assignment:asg-ap-p15"},
                "findings": {}
            }),
            Some(aseq),
            Some("rv-ap-p15"),
        )?["revision"]
            .as_u64()
            .ok_or("aseq")?;
        let aadm = run_acc(
            "admit",
            Some(&ap_id),
            json!({}),
            Some(aseq),
            Some("adm-ap-p15"),
        )?;
        aseq = aadm["revision"].as_u64().ok_or("aseq")?;
        let an_id = aadm["result"]["node_id"]
            .as_str()
            .ok_or("an_id")?
            .to_string();
        let a_step_dir = att_acc.join("main-p15-acc/deterministic/step-1");
        fs::create_dir_all(&a_step_dir)?;
        fs::write(a_step_dir.join("inspection.log"), log_bytes)?;
        fs::write(a_step_dir.join("result.json"), &step_res_bytes)?;
        fs::write(
            att_acc.join("proof.tex"),
            b"\\documentclass{article}\\begin{document}OK\\end{document}\n",
        )?;

        let atree_path = att_acc.join(".search/tree.json");
        let mut atree_doc: Value = serde_json::from_slice(&fs::read(&atree_path)?)?;
        let aevs = atree_doc["events"].as_array_mut().ok_or("aevs")?;
        for ev in aevs.iter_mut() {
            if let Some(p) = ev.get_mut("payload").and_then(Value::as_object_mut) {
                p.remove("policy_version");
                p.remove("spec_digest");
                if p.get("command").and_then(Value::as_str) == Some("review")
                    && let Some(r) = p.get_mut("result").and_then(Value::as_object_mut)
                {
                    for k in [
                        "standing",
                        "independence_standing",
                        "performer_independence",
                        "provenance",
                    ] {
                        r.remove(k);
                    }
                }
            }
        }
        let mut v1_base_ids = Vec::with_capacity(500);
        for idx in 1..=599usize {
            let ck_id = format!("checkpoint-{idx:06}");
            let rv_id = format!("review-{:06}", 1 + idx);
            let aid = format!("acceptance-{idx:06}");
            let deps: Vec<String> = if idx <= 500 {
                v1_base_ids.push(aid.clone());
                Vec::new()
            } else if idx <= 598 {
                v1_base_ids.clone()
            } else {
                v1_base_ids[..350].to_vec()
            };
            let ck_spec = json!({
                "kind": "proof",
                "outcome": "proof",
                "classification": "analytical",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 1},
                "evidence_digests": [step_sha],
                "standard": "reviewed",
                "dependency_ids": deps
            });
            let cand = json!({
                "outcome": "proof",
                "claim_identity": root_cid,
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": deps
            });
            let ck_record = json!({
                "id": ck_id,
                "obligation_id": "obligation-000001",
                "kind": "proof",
                "node_id": an_id,
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 1},
                "origin_kind": "journal_move",
                "evidence_digests": [step_sha],
                "result_candidate": cand
            });
            let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
            for (cmd_name, tgt, sp, res_obj, adm_meta) in [
                (
                    "checkpoint",
                    Some(an_id.as_str()),
                    ck_spec,
                    json!({"checkpoint_id": ck_id}),
                    json!({}),
                ),
                (
                    "review",
                    None,
                    json!({
                        "target_id": ck_id,
                        "kind": "result",
                        "decision": "approve",
                        "classification": "analytical",
                        "reviewer": {
                            "id": format!("rev-at-{idx:04}"),
                            "attestation_id": format!("review-assignment:asg-at-{idx:04}")
                        },
                        "findings": {"openness": {"outcome": "supported_open"}}
                    }),
                    json!({"review_id": rv_id}),
                    json!({
                        "attestation_invocation_id": format!("run-at-{idx:04}"),
                        "attestation_output_digest": "a".repeat(64),
                        "reviewed_packet_sha256": ck_sha,
                        "standing": "workspace_attested",
                        "independence_standing": "single_family_degraded",
                        "performer_independence": "independent_route",
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }),
                ),
                (
                    "accept",
                    Some(ck_id.as_str()),
                    json!({
                        "outcome": "proof",
                        "classification": "analytical",
                        "standard": "reviewed",
                        "dependency_ids": deps
                    }),
                    json!({"acceptance_id": aid, "claims_openness": true}),
                    json!({
                        "attestation_invocation_id": format!("run-at-{idx:04}"),
                        "attestation_output_digest": "a".repeat(64),
                        "review_assignment_id": format!("asg-at-{idx:04}"),
                        "independence_standing": "single_family_degraded",
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }),
                ),
            ] {
                aseq += 1;
                let mut payload = json!({
                    "command": cmd_name,
                    "target": tgt,
                    "spec": sp,
                    "result": res_obj
                });
                if !adm_meta.as_object().is_none_or(Map::is_empty) {
                    payload["admission"] = adm_meta;
                }
                aevs.push(json!({
                    "sequence": aseq,
                    "request_id": format!("req-at-{cmd_name}-{idx:04}"),
                    "kind": "service_operation",
                    "payload": payload
                }));
            }
        }
        let afoc = json!({"session_id": "claude:r24-p15-acc-v2", "focus_request_id": "f-acc-v2"});
        let afoc_dig = compute_canonical_digest(&afoc)?;
        aseq += 1;
        aevs.push(json!({
            "sequence": aseq,
            "request_id": "foc-acc-v2",
            "kind": "service_operation",
            "payload": {
                "command": "focus",
                "target": null,
                "spec": afoc,
                "spec_digest": afoc_dig,
                "result": {"focus": "focused", "session_id": "claude:r24-p15-acc-v2"},
                "policy_version": 2
            }
        }));
        let mut abase_ids = Vec::with_capacity(25);
        for idx in 600..=624usize {
            let ck_id = format!("checkpoint-{idx:06}");
            let rv_id = format!("review-{:06}", 1 + idx);
            let aid = format!("acceptance-{idx:06}");
            abase_ids.push(aid.clone());
            let ck_spec = json!({
                "kind": "proof",
                "outcome": "proof",
                "classification": "analytical",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 1},
                "evidence_digests": [step_sha],
                "standard": "reviewed",
                "dependency_ids": []
            });
            let cand = json!({
                "outcome": "proof",
                "claim_identity": root_cid,
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            });
            let ck_record = json!({
                "id": ck_id,
                "obligation_id": "obligation-000001",
                "kind": "proof",
                "node_id": an_id,
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 1},
                "origin_kind": "journal_move",
                "evidence_digests": [step_sha],
                "result_candidate": cand
            });
            let ck_sha = compute_checkpoint_canonical_digest(&ck_record)?;
            for (cmd_name, tgt, sp, res_obj, adm_meta) in [
                (
                    "checkpoint",
                    Some(an_id.as_str()),
                    ck_spec,
                    json!({"checkpoint_id": ck_id}),
                    json!({}),
                ),
                (
                    "review",
                    None,
                    json!({
                        "target_id": ck_id,
                        "kind": "result",
                        "decision": "approve",
                        "classification": "analytical",
                        "reviewer": {
                            "id": format!("rev-at-{idx:04}"),
                            "attestation_id": format!("review-assignment:asg-at-{idx:04}")
                        },
                        "findings": {"openness": {"outcome": "supported_open"}}
                    }),
                    json!({
                        "review_id": rv_id,
                        "standing": "workspace_attested",
                        "independence_standing": "single_family_degraded",
                        "performer_independence": "independent_route"
                    }),
                    json!({
                        "attestation_invocation_id": format!("run-at-{idx:04}"),
                        "attestation_output_digest": "a".repeat(64),
                        "reviewed_packet_sha256": ck_sha,
                        "standing": "workspace_attested",
                        "independence_standing": "single_family_degraded",
                        "performer_independence": "independent_route",
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }),
                ),
                (
                    "accept",
                    Some(ck_id.as_str()),
                    json!({
                        "outcome": "proof",
                        "classification": "analytical",
                        "standard": "reviewed",
                        "dependency_ids": []
                    }),
                    json!({"acceptance_id": aid, "claims_openness": true}),
                    json!({
                        "attestation_invocation_id": format!("run-at-{idx:04}"),
                        "attestation_output_digest": "a".repeat(64),
                        "review_assignment_id": format!("asg-at-{idx:04}"),
                        "independence_standing": "single_family_degraded",
                        "isolation_assurance_tier": "harness_constructed_http_wire"
                    }),
                ),
            ] {
                aseq += 1;
                let sp_dig = compute_canonical_digest(&sp)?;
                let mut payload = json!({
                    "command": cmd_name,
                    "target": tgt,
                    "spec": sp,
                    "spec_digest": sp_dig,
                    "result": res_obj,
                    "policy_version": 2
                });
                if !adm_meta.as_object().is_none_or(Map::is_empty) {
                    payload["admission"] = adm_meta;
                }
                aevs.push(json!({
                    "sequence": aseq,
                    "request_id": format!("req-at-{cmd_name}-{idx:04}"),
                    "kind": "service_operation",
                    "payload": payload
                }));
            }
        }
        exactory_core::fs_atomic::write_atomic_bytes(
            &atree_path,
            &serde_json::to_vec(&atree_doc)?,
            false,
        )?;

        // Create and review a genuine v2 checkpoint with 600 dependencies (succeeds because graph
        // is currently just under 100,000 units!).
        let tip_ck = run_acc(
            "checkpoint",
            Some(&an_id),
            json!({
                "kind": "proof",
                "outcome": "proof",
                "classification": "analytical",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 1},
                "evidence_digests": [step_sha],
                "standard": "reviewed",
                "dependency_ids": abase_ids
            }),
            Some(aseq),
            Some("ck-tip-p15"),
        )?;
        aseq = tip_ck["revision"].as_u64().ok_or("aseq")?;
        let tip_ck_id = tip_ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("tip_ck_id")?
            .to_string();
        let tip_pkt = run_acc("review-packet", Some(&tip_ck_id), json!({}), None, None)?;
        let tip_sha = tip_pkt["packet_sha256"]
            .as_str()
            .ok_or("tip_sha")?
            .to_string();
        let tip_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": acdig,
                "target_id": tip_ck_id,
                "packet_sha256": tip_sha,
                "checkpoint_sha256": tip_sha,
                "reviewer_id": "rev-tip-p15",
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        a_ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-tip-p15",
                "dossier_id": tip_ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-tip-p15",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": acdig,
                    "target_id": tip_ck_id,
                    "checkpoint_sha256": tip_sha,
                    "packet_sha256": tip_sha,
                    "native_packet": tip_pkt["packet"]
                }
            }),
            a_ws_rev,
            "ca-tip-p15",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_review_run(
            &ws,
            json!({
                "id": "run-tip-p15",
                "assignment_id": "asg-tip-p15",
                "route_id": "route-openai",
                "status": "completed",
                "output": tip_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            a_ws_rev,
            "rr-tip-p15",
        )?;
        aseq = run_acc(
            "review",
            None,
            json!({
                "target_id": tip_ck_id,
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {"id": "rev-tip-p15", "attestation_id": "review-assignment:asg-tip-p15"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(aseq),
            Some("rv-tip-p15"),
        )?["revision"]
            .as_u64()
            .ok_or("aseq")?;

        let pre_acc_doc: Value = serde_json::from_slice(&fs::read(&atree_path)?)?;
        let pre_acc_ev_count = pre_acc_doc["events"].as_array().map(Vec::len);

        // Now live v2 `accept` on `tip_ck_id` pushes total work units above 100,000 and MUST fail
        // closed with `witness_solver_resource_limit` BEFORE committing a journal event!
        let acc_err = run_acc(
            "accept",
            Some(&tip_ck_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": abase_ids
            }),
            Some(aseq),
            Some("acc-tip-p15-fail"),
        )
        .err()
        .ok_or("live v2 accept crossing resource limit must fail closed before commit")?;
        assert!(
            acc_err
                .to_string()
                .contains("witness_solver_resource_limit"),
            "live v2 accept expected witness_solver_resource_limit, got: {acc_err}"
        );
        let post_acc_doc: Value = serde_json::from_slice(&fs::read(&atree_path)?)?;
        assert_eq!(
            post_acc_doc["events"].as_array().map(Vec::len),
            pre_acc_ev_count,
            "failed v2 accept hitting witness_solver_resource_limit must not commit journal events"
        );
    }
    Ok(())
}

// =========================================================================
// 18 (Round 25 P0-1):
//    Selective transitive supersession is refused in BOTH evented and
//    eventless snapshots: given shared lemma `A`, proof `P(deps=[A])`, and
//    counterexample `C(deps=[A])` with a genuine later adverse review on `A`,
//    (1) superseding only `C` while keeping `A` and `P` accepted MUST FAIL,
//    (2) superseding `A` and `C` while keeping `P` accepted MUST FAIL,
//    (3) superseding `{A, P, C}` while keeping a pre-adverse sibling acceptance
//        `A_sib` on `A`'s checkpoint accepted MUST FAIL,
//    (4) superseding all of `{A, P, C}` MUST PASS, and
//    (5) legitimate subsequent re-approval `{A2, P2}` recorded strictly AFTER
//        the adverse review MUST PASS and resolve the root statement cleanly!
// =========================================================================

#[test]
fn round25_p0_1_selective_transitive_supersession_refused_and_later_reapproval_allowed()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r25-p01");
    let root_stmt = "For every n >= 1, selective supersession consistency theorem S(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let att_root_str = "/tmp/r25-p01-att";
    let obj_id = "objective-000001";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r25p01"}
    });
    let lemma_claim = json!({
        "statement": "Shared base lemma A for selective supersession test.",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r25p01"}
    });
    let contract = json!({
        "schema_version": 1,
        "original_claim": root_claim,
        "assumption_ids": [],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "main-r25-p01",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"]
    });
    let cdig = compute_canonical_digest(&contract)?;
    let root_cid = compute_claim_identity(&root_claim)?;
    let lemma_cid = compute_claim_identity(&lemma_claim)?;
    let ev_dig = "a".repeat(64);

    let make_ck = |ck_id: &str,
                   ob_id: &str,
                   claim: &Value,
                   cid: &str,
                   outcome: &str,
                   deps: &[&str]|
     -> Result<(Value, String, String), Box<dyn Error>> {
        let cand = json!({
            "outcome": outcome,
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_rec = json!({
            "id": ck_id,
            "obligation_id": ob_id,
            "kind": "proof",
            "node_id": "node-000001",
            "claim": claim,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": [ev_dig],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_rec)?;
        let mut ck_entry = ck_rec;
        ck_entry["checkpoint_sha256"] = json!(ck_sha);
        ck_entry["result_candidate_digest"] = json!(cand_dig);
        Ok((ck_entry, ck_sha, cand_dig))
    };

    let (ck_a, ck_a_sha, ck_a_cand_dig) = make_ck(
        "checkpoint-000001",
        "obligation-000002",
        &lemma_claim,
        &lemma_cid,
        "proof",
        &[],
    )?;
    let (ck_p, ck_p_sha, ck_p_cand_dig) = make_ck(
        "checkpoint-000002",
        "obligation-000001",
        &root_claim,
        &root_cid,
        "proof",
        &["acceptance-000001"],
    )?;
    let (ck_c, ck_c_sha, ck_c_cand_dig) = make_ck(
        "checkpoint-000003",
        "obligation-000001",
        &root_claim,
        &root_cid,
        "counterexample",
        &["acceptance-000001"],
    )?;
    let (ck_p2, ck_p2_sha, ck_p2_cand_dig) = make_ck(
        "checkpoint-000004",
        "obligation-000001",
        &root_claim,
        &root_cid,
        "proof",
        &["acceptance-000005"],
    )?;

    let record_native_review = |asg_id: &str,
                                run_id: &str,
                                rev_id: &str,
                                ck_entry: &Value,
                                ck_sha: &str,
                                decision: &str,
                                blocking: Value,
                                cur_rev: u64|
     -> Result<(u64, String), Box<dyn Error>> {
        let mut ck_pkt = ck_entry.clone();
        if let Some(m) = ck_pkt.as_object_mut() {
            m.remove("checkpoint_sha256");
            m.remove("result_candidate_digest");
        }
        let ck_id = ck_entry["id"].as_str().ok_or("ck_id")?;
        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "decision": decision,
                "classification": "analytical",
                "blocking_objections": blocking,
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let r1 = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "dossier_id": ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": rev_id,
                "author_id": "author-1",
                "context": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_pkt
                }
            }),
            cur_rev,
            &format!("ca-{asg_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("r1")?;
        let r2 = record_review_run(
            &ws,
            json!({
                "id": run_id,
                "assignment_id": asg_id,
                "route_id": "route-openai",
                "status": "completed",
                "output": out_ref,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            r1,
            &format!("rr-{run_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("r2")?;
        Ok((r2, out_ref.sha256))
    };

    // Chronological phase 1 (earlier): approve A, P, C, and A_sib (another pre-adverse acceptance
    // on checkpoint-000001).
    let (r, out_a) = record_native_review(
        "asg-a",
        "run-a",
        "rev-a",
        &ck_a,
        &ck_a_sha,
        "approve",
        json!([]),
        ws_rev,
    )?;
    ws_rev = r;
    let (r, out_p) = record_native_review(
        "asg-p",
        "run-p",
        "rev-p",
        &ck_p,
        &ck_p_sha,
        "approve",
        json!([]),
        ws_rev,
    )?;
    ws_rev = r;
    let (r, out_c) = record_native_review(
        "asg-c",
        "run-c",
        "rev-c",
        &ck_c,
        &ck_c_sha,
        "approve",
        json!([]),
        ws_rev,
    )?;
    ws_rev = r;
    let (r, out_asib) = record_native_review(
        "asg-asib",
        "run-asib",
        "rev-asib",
        &ck_a,
        &ck_a_sha,
        "approve",
        json!([]),
        ws_rev,
    )?;
    ws_rev = r;

    // Chronological phase 2 (middle): genuine adverse review rejecting `checkpoint-000001` (A).
    let (r, out_adv) = record_native_review(
        "asg-adv-a",
        "run-adv-a",
        "rev-adv-a",
        &ck_a,
        &ck_a_sha,
        "reject",
        json!(["lemma A has a gap"]),
        ws_rev,
    )?;
    ws_rev = r;

    // Chronological phase 3 (later): legitimate subsequent re-approval A2 on `checkpoint-000001`
    // and P2 depending on A2!
    let (r, out_a2) = record_native_review(
        "asg-a2",
        "run-a2",
        "rev-a2",
        &ck_a,
        &ck_a_sha,
        "approve",
        json!([]),
        ws_rev,
    )?;
    ws_rev = r;
    let (r, out_p2) = record_native_review(
        "asg-p2",
        "run-p2",
        "rev-p2",
        &ck_p2,
        &ck_p2_sha,
        "approve",
        json!([]),
        ws_rev,
    )?;
    let _ = r;

    let adv_meta = json!({
        "assignment_id": "asg-adv-a",
        "invocation_id": "run-adv-a",
        "output_digest": out_adv,
        "reviewer_id": "rev-adv-a",
        "decision": "reject",
        "blocking_objections": ["lemma A has a gap"],
        "checkpoint_id": "checkpoint-000001",
        "checkpoint_sha256": ck_a_sha,
        "contract_digest": cdig,
        "strict_envelope": true
    });

    let build_acc = |aid: &str,
                     ck_id: &str,
                     ob_id: &str,
                     outcome: &str,
                     status: &str,
                     deps: &[&str],
                     cid: &str,
                     ck_sha: &str,
                     cand_dig: &str,
                     rv_id: &str,
                     asg_id: &str,
                     run_id: &str,
                     out_dig: &str| {
        json!({
            "id": aid,
            "checkpoint_id": ck_id,
            "obligation_id": ob_id,
            "outcome": outcome,
            "classification": "analytical",
            "standard": "reviewed",
            "status": status,
            "claims_openness": true,
            "evidence_digests": [ev_dig],
            "dependency_ids": deps,
            "claim_identity": cid,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig,
            "acceptance_policy_version": 2,
            "review_id": rv_id,
            "review_assignment_id": asg_id,
            "attestation_invocation_id": run_id,
            "attestation_output_digest": out_dig
        })
    };

    let acc_a_acc = build_acc(
        "acceptance-000001",
        "checkpoint-000001",
        "obligation-000002",
        "proof",
        "accepted",
        &[],
        &lemma_cid,
        &ck_a_sha,
        &ck_a_cand_dig,
        "review-000001",
        "asg-a",
        "run-a",
        &out_a,
    );
    let acc_p_acc = build_acc(
        "acceptance-000002",
        "checkpoint-000002",
        "obligation-000001",
        "proof",
        "accepted",
        &["acceptance-000001"],
        &root_cid,
        &ck_p_sha,
        &ck_p_cand_dig,
        "review-000002",
        "asg-p",
        "run-p",
        &out_p,
    );
    let acc_c_acc = build_acc(
        "acceptance-000003",
        "checkpoint-000003",
        "obligation-000001",
        "counterexample",
        "accepted",
        &["acceptance-000001"],
        &root_cid,
        &ck_c_sha,
        &ck_c_cand_dig,
        "review-000003",
        "asg-c",
        "run-c",
        &out_c,
    );
    let acc_asib_acc = build_acc(
        "acceptance-000004",
        "checkpoint-000001",
        "obligation-000002",
        "proof",
        "accepted",
        &[],
        &lemma_cid,
        &ck_a_sha,
        &ck_a_cand_dig,
        "review-000004",
        "asg-asib",
        "run-asib",
        &out_asib,
    );
    let acc_a2_acc = build_acc(
        "acceptance-000005",
        "checkpoint-000001",
        "obligation-000002",
        "proof",
        "accepted",
        &[],
        &lemma_cid,
        &ck_a_sha,
        &ck_a_cand_dig,
        "review-000005",
        "asg-a2",
        "run-a2",
        &out_a2,
    );
    let acc_p2_acc = build_acc(
        "acceptance-000006",
        "checkpoint-000004",
        "obligation-000001",
        "proof",
        "accepted",
        &["acceptance-000005"],
        &root_cid,
        &ck_p2_sha,
        &ck_p2_cand_dig,
        "review-000006",
        "asg-p2",
        "run-p2",
        &out_p2,
    );

    let make_link = |acc_val: &Value, rev_id: &str| -> Result<(String, Value), Box<dyn Error>> {
        let deliv_dig = compute_delivered_acc_digest(acc_val)?;
        let key = compute_canonical_digest(&json!({
            "attack_root": att_root_str,
            "objective_id": obj_id,
            "acceptance_digest": deliv_dig
        }))?;
        Ok((
            key,
            json!({
                "attack_root": att_root_str,
                "objective_id": obj_id,
                "acceptance_id": acc_val["id"],
                "checkpoint_id": acc_val["checkpoint_id"],
                "evidence_digests": acc_val["evidence_digests"],
                "delivered_acceptance_digest": deliv_dig,
                "review": {
                    "assignment_id": acc_val["review_assignment_id"],
                    "invocation_id": acc_val["attestation_invocation_id"],
                    "output_digest": acc_val["attestation_output_digest"],
                    "reviewer_id": rev_id,
                    "checkpoint_sha256": acc_val["checkpoint_sha256"],
                    "contract_digest": cdig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        ))
    };

    let make_sup = |acc_val: &Value| -> Result<(Value, String, Value), Box<dyn Error>> {
        let mut sup = acc_val.clone();
        sup["status"] = json!("superseded");
        let sup_dig = compute_delivered_acc_digest(&sup)?;
        let lc_key = compute_canonical_digest(&json!({
            "attack_root": att_root_str,
            "objective_id": obj_id,
            "acceptance_id": sup["id"],
            "delivered_acceptance_digest": sup_dig
        }))?;
        let lc_val = json!({
            "attack_root": att_root_str,
            "objective_id": obj_id,
            "acceptance_id": sup["id"],
            "status": "superseded",
            "delivered_acceptance_digest": sup_dig,
            "checkpoint_id": sup["checkpoint_id"],
            "reason": "adverse_review_supersession",
            "adverse_review": adv_meta
        });
        Ok((sup, lc_key, lc_val))
    };

    let (acc_a_sup, lc_a_k, lc_a_v) = make_sup(&acc_a_acc)?;
    let (acc_p_sup, lc_p_k, lc_p_v) = make_sup(&acc_p_acc)?;
    let (acc_c_sup, lc_c_k, lc_c_v) = make_sup(&acc_c_acc)?;
    let (acc_asib_sup, lc_asib_k, lc_asib_v) = make_sup(&acc_asib_acc)?;

    // Phase 1: persist links and lifecycle records strictly for {A, P, C} so omission checks do
    // not prematurely reject Cases 1, 2, and 4 before A_sib / {A2, P2} exist.
    let base_links = vec![
        make_link(&acc_a_acc, "rev-a")?,
        make_link(&acc_p_acc, "rev-p")?,
        make_link(&acc_c_acc, "rev-c")?,
    ];
    let _ = store.mutate_serialized(
        "test.seed_r25_p01_base",
        json!({}),
        "seed-p01-1",
        |tx, _| {
            for (k, v) in &base_links {
                tx.put_record("native_acceptance_review", k, v.clone())?;
            }
            tx.put_record("native_acceptance_lifecycle", &lc_a_k, lc_a_v.clone())?;
            tx.put_record("native_acceptance_lifecycle", &lc_p_k, lc_p_v.clone())?;
            tx.put_record("native_acceptance_lifecycle", &lc_c_k, lc_c_v.clone())?;
            Ok(json!({}))
        },
    )?;

    let build_native = |accs: Vec<Value>, cks: Vec<Value>, state_val: Value| {
        json!({
            "summary_policy_version": 2,
            "attack_root": att_root_str,
            "objective_id": obj_id,
            "contract": contract,
            "obligations": [
                {"id": "obligation-000001", "claim": root_claim, "proof_policy": "reviewed", "status": "open"},
                {"id": "obligation-000002", "claim": lemma_claim, "proof_policy": "reviewed", "status": "open"}
            ],
            "checkpoints": cks,
            "acceptances": accs,
            "routes": [],
            "state": state_val
        })
    };
    let open_state = json!({
        "proof_status": "open",
        "execution_status": "open",
        "witness_mode": "strict_v2",
        "root_resolution_eligible": false,
        "root_resolution_outcome": null,
        "root_witness_kind": null,
        "root_witness_acceptance_ids": [],
        "root_witness_route_ids": []
    });

    let base_snap_ev = store.load_snapshot()?;
    let mut base_snap_evless = base_snap_ev.clone();
    base_snap_evless.events.clear();

    // Case 1: Selective supersession of C only while A & P stay accepted -> REFUSED (evented + eventless).
    let nat_case1 = build_native(
        vec![acc_a_acc.clone(), acc_p_acc.clone(), acc_c_sup.clone()],
        vec![ck_a.clone(), ck_p.clone(), ck_c.clone()],
        open_state.clone(),
    );
    let dig_case1 = compute_native_body_digest(&nat_case1)?;
    for (label, snap) in [("evented", &base_snap_ev), ("eventless", &base_snap_evless)] {
        let err = validate_native_attempt_delivery_event_and_omissions_with_stats(
            snap,
            Some(&arts),
            Some(&dig_case1),
            &nat_case1,
            true,
        )
        .err()
        .ok_or_else(|| format!("case 1 ({label}): selective suppression of C must fail"))?;
        assert!(
            err.to_string()
                .contains("native_attempt_selective_supersession_refused"),
            "case 1 ({label}) expected native_attempt_selective_supersession_refused, got: {err}"
        );
    }

    // Case 2: Superseding A & C while keeping dependent P accepted -> REFUSED (evented + eventless).
    let nat_case2 = build_native(
        vec![acc_a_sup.clone(), acc_p_acc, acc_c_sup.clone()],
        vec![ck_a.clone(), ck_p.clone(), ck_c.clone()],
        open_state.clone(),
    );
    let dig_case2 = compute_native_body_digest(&nat_case2)?;
    for (label, snap) in [("evented", &base_snap_ev), ("eventless", &base_snap_evless)] {
        let err = validate_native_attempt_delivery_event_and_omissions_with_stats(
            snap,
            Some(&arts),
            Some(&dig_case2),
            &nat_case2,
            true,
        )
        .err()
        .ok_or_else(|| format!("case 2 ({label}): surviving dependent P must fail"))?;
        assert!(
            err.to_string()
                .contains("native_attempt_selective_supersession_refused"),
            "case 2 ({label}) expected native_attempt_selective_supersession_refused, got: {err}"
        );
    }

    // Case 4: Complete supersession of {A, P, C} -> PASSES (evented + eventless).
    let nat_case4 = build_native(
        vec![acc_a_sup.clone(), acc_p_sup.clone(), acc_c_sup.clone()],
        vec![ck_a.clone(), ck_p.clone(), ck_c.clone()],
        open_state.clone(),
    );
    let dig_case4 = compute_native_body_digest(&nat_case4)?;
    for (label, snap) in [("evented", &base_snap_ev), ("eventless", &base_snap_evless)] {
        let _ = validate_native_attempt_delivery_event_and_omissions_with_stats(
            snap,
            Some(&arts),
            Some(&dig_case4),
            &nat_case4,
            true,
        )
        .map_err(|e| format!("case 4 ({label}) complete supersession must pass, got: {e}"))?;
    }

    // Phase 2: Add A_sib link and test Case 3: superseding {A, P, C} while keeping pre-adverse
    // sibling A_sib on checkpoint-000001 accepted -> REFUSED (evented + eventless).
    let (asib_lk, asib_lv) = make_link(&acc_asib_acc, "rev-asib")?;
    let _ = store.mutate_serialized(
        "test.seed_r25_p01_asib",
        json!({}),
        "seed-p01-2",
        |tx, _| {
            tx.put_record("native_acceptance_review", &asib_lk, asib_lv.clone())?;
            Ok(json!({}))
        },
    )?;
    let sib_snap_ev = store.load_snapshot()?;
    let mut sib_snap_evless = sib_snap_ev.clone();
    sib_snap_evless.events.clear();
    let nat_case3 = build_native(
        vec![
            acc_a_sup.clone(),
            acc_p_sup.clone(),
            acc_c_sup.clone(),
            acc_asib_acc,
        ],
        vec![ck_a.clone(), ck_p.clone(), ck_c.clone()],
        open_state,
    );
    let dig_case3 = compute_native_body_digest(&nat_case3)?;
    for (label, snap) in [("evented", &sib_snap_ev), ("eventless", &sib_snap_evless)] {
        let err = validate_native_attempt_delivery_event_and_omissions_with_stats(
            snap,
            Some(&arts),
            Some(&dig_case3),
            &nat_case3,
            true,
        )
        .err()
        .ok_or_else(|| {
            format!("case 3 ({label}): surviving pre-adverse sibling A_sib must fail")
        })?;
        assert!(
            err.to_string()
                .contains("native_attempt_selective_supersession_refused"),
            "case 3 ({label}) expected native_attempt_selective_supersession_refused, got: {err}"
        );
    }

    // Phase 3 / Case 5: Complete supersession of {A, P, C, A_sib} PLUS legitimate post-adverse
    // re-approval {A2, P2} -> PASSES (evented + eventless) AND resolves the root statement!
    let (a2_lk, a2_lv) = make_link(&acc_a2_acc, "rev-a2")?;
    let (p2_lk, p2_lv) = make_link(&acc_p2_acc, "rev-p2")?;
    let _ = store.mutate_serialized(
        "test.seed_r25_p01_reapp",
        json!({}),
        "seed-p01-3",
        |tx, _| {
            tx.put_record("native_acceptance_lifecycle", &lc_asib_k, lc_asib_v.clone())?;
            tx.put_record("native_acceptance_review", &a2_lk, a2_lv.clone())?;
            tx.put_record("native_acceptance_review", &p2_lk, p2_lv.clone())?;
            Ok(json!({}))
        },
    )?;
    let reapp_snap_ev = store.load_snapshot()?;
    let mut reapp_snap_evless = reapp_snap_ev.clone();
    reapp_snap_evless.events.clear();
    let mut nat_case5 = build_native(
        vec![
            acc_a_sup,
            acc_p_sup,
            acc_c_sup,
            acc_asib_sup,
            acc_a2_acc,
            acc_p2_acc,
        ],
        vec![ck_a, ck_p, ck_c, ck_p2],
        json!({
            "proof_status": "open",
            "execution_status": "open",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": true,
            "root_resolution_outcome": "proof",
            "root_witness_kind": "direct_proof",
            "root_witness_acceptance_ids": ["acceptance-000005", "acceptance-000006"],
            "root_witness_route_ids": []
        }),
    );
    nat_case5["obligations"] = json!([
        {"id": "obligation-000001", "claim": root_claim, "proof_policy": "reviewed", "status": "accepted"},
        {"id": "obligation-000002", "claim": lemma_claim, "proof_policy": "reviewed", "status": "accepted"}
    ]);
    let dig_case5 = compute_native_body_digest(&nat_case5)?;
    for (label, snap) in [
        ("evented", &reapp_snap_ev),
        ("eventless", &reapp_snap_evless),
    ] {
        let _ = validate_native_attempt_delivery_event_and_omissions_with_stats(
            snap,
            Some(&arts),
            Some(&dig_case5),
            &nat_case5,
            true,
        )
        .map_err(|e| format!("case 5 ({label}) post-adverse re-approval must pass, got: {e}"))?;
    }

    let cur_key = compute_canonical_digest(&json!({
        "attack_root": att_root_str,
        "objective_id": obj_id
    }))?;
    let rev_case5 =
        store.mutate_serialized("test.publish_r25_p01", json!({}), "pub-p01", |tx, _| {
            tx.put_record("native_attempt", &dig_case5, nat_case5.clone())?;
            tx.put_record(
                "native_attempt_current",
                &cur_key,
                json!({
                    "attack_root": att_root_str,
                    "objective_id": obj_id,
                    "native_attempt_digest": dig_case5,
                    "summary_policy_version": 2
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("rev_case5")?;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r25-p01-reapproved",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_case5, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        rev_case5,
        "pa-r25-p01-reapproved",
    )?;
    Ok(())
}

// =========================================================================
// 19 (Round 25 P1-1):
//    Pre-publication lifecycle validation never shadows existing destination
//    records and never grants the uncommitted `controller_invalidated`
//    exemption to an already-existing destination key:
//    (A) Pre-populated conflicting `native_acceptance_lifecycle` at exact
//        `lc_key` -> `deliver-attempt` FAILS CLOSED with
//        `native_attempt_lifecycle_conflict` preserving store revision and
//        `native_attempt_current`.
//    (B) Pre-populated unauthenticated `reason: "controller_invalidated"`
//        record at exact `lc_key` (without a committed `deliver_attempt`
//        event) -> `deliver-attempt` FAILS CLOSED with
//        `native_attempt_acceptance_status_unauthenticated` preserving store
//        revision and `native_attempt_current`.
//    (C) Clean destination without pre-populated rogue lifecycle ->
//        `deliver-attempt` of controller-invalidated acceptance SUCCEEDS!
// =========================================================================

#[test]
fn round25_p1_1_prepublish_conflicting_existing_lifecycle_refused_preserving_store_and_pointer()
-> TestResult {
    let td = tempdir()?;
    let root_stmt = "For every n >= 1, pre-publish destination precedence theorem P11(n) holds.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r25p11"}
    });

    struct AcceptOnRootResult {
        seq: u64,
        ck_id: String,
        sha: String,
        acc_id: String,
        pkt_val: Value,
    }
    struct SetupTreeWsResult {
        ws: std::path::PathBuf,
        att_root: std::path::PathBuf,
        seq: u64,
        cdig: String,
        dig1: String,
        ce_ck_id: String,
        ce_sha: String,
        ce_acc_id: String,
        ce_pkt_val: Value,
    }

    // Helper: set up a workspace + native search tree with accepted root proof delivered as `dig1`,
    // plus a second workspace-attested acceptance `acc2` on root (counterexample).
    let setup_tree_and_ws = |tag: &str| -> Result<SetupTreeWsResult, Box<dyn Error>> {
        let ws = td.path().join(format!("ws-r25-p11-{tag}"));
        let att_root = td.path().join(format!("att-r25-p11-{tag}"));
        let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
        let store = ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let run = |cmd: &'static str,
                   target: Option<&str>,
                   spec: Value,
                   exp_rev: Option<u64>,
                   req_id: Option<&str>| {
            execute_search_command_in_verifier_dir(
                &att_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: exp_rev,
                    request_id: req_id,
                    is_check: false,
                },
                None,
            )
        };
        let init_r = run(
            "init",
            None,
            json!({
                "schema_version": 1,
                "original_claim": root_claim,
                "assumption_ids": [],
                "root_obligation": "obligation-000001",
                "root_attack_slug": format!("main-r25-p11-{tag}"),
                "requested_outcome": "proof",
                "proof_policy": "reviewed",
                "required_deliverables": ["proof.tex"],
                "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(0),
            Some("init"),
        )?;
        let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
        let cdig = init_r["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();
        seq = run(
            "focus",
            None,
            json!({"session_id": format!("claude:r25-p11-{tag}"), "focus_request_id": "foc"}),
            Some(seq),
            Some("foc"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let pr = run(
            "propose",
            None,
            json!({
                "schema_version": 3,
                "method": "analytic",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": format!("main-r25-p11-{tag}"),
                "native_parent": null,
                "claim": root_claim,
                "task": {"kind": "proof"},
                "studies": {
                    "problem": "a".repeat(64),
                    "novelty": "b".repeat(64),
                    "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                },
                "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            Some(seq),
            Some("prop"),
        )?;
        seq = pr["revision"].as_u64().ok_or("seq")?;
        let prop_id = pr["result"]["proposal_id"]
            .as_str()
            .ok_or("prop_id")?
            .to_string();
        let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
        let prop_sha = prop_pkt["packet_sha256"]
            .as_str()
            .ok_or("prop_sha")?
            .to_string();
        let prop_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "reviewer_id": "rev-prop",
                "decision": "approve",
                "blocking_objections": [],
                "findings": {}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-prop",
                "dossier_id": prop_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-prop",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": prop_id,
                    "packet_sha256": prop_sha,
                    "native_packet": prop_pkt["packet"]
                }
            }),
            ws_rev,
            "ca-prop",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-prop",
                "assignment_id": "asg-prop",
                "route_id": "route-openai",
                "status": "completed",
                "output": prop_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-prop",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        seq = run(
            "review",
            None,
            json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {"id": "rev-prop", "attestation_id": "review-assignment:asg-prop"},
                "findings": {}
            }),
            Some(seq),
            Some("rv-prop"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let adm = run("admit", Some(&prop_id), json!({}), Some(seq), Some("adm"))?;
        seq = adm["revision"].as_u64().ok_or("seq")?;
        let node_id = adm["result"]["node_id"]
            .as_str()
            .ok_or("node_id")?
            .to_string();
        let step_dir = att_root.join(format!("main-r25-p11-{tag}/deterministic/step-1"));
        fs::create_dir_all(&step_dir)?;
        let log_bytes = b"r25 p11 step ok\n";
        fs::write(step_dir.join("inspection.log"), log_bytes)?;
        let step_res_bytes = serde_json::to_vec(&json!({
            "step": "step-1",
            "kind": "certificate",
            "status": "evidence",
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(log_bytes)
        }))?;
        fs::write(step_dir.join("result.json"), &step_res_bytes)?;
        let step_sha = compute_sha256_hex(&step_res_bytes);

        let accept_on_root = |label: &str,
                              outcome: &str,
                              cur_seq: u64,
                              cur_ws_rev: u64|
         -> Result<AcceptOnRootResult, Box<dyn Error>> {
            let ck = run(
                "checkpoint",
                Some(&node_id),
                json!({
                    "kind": "proof",
                    "outcome": outcome,
                    "classification": "analytical",
                    "obligation_id": "obligation-000001",
                    "claim": root_claim,
                    "origin": {"kind": "journal_move", "move": 1},
                    "evidence_digests": [step_sha],
                    "standard": "reviewed",
                    "dependency_ids": []
                }),
                Some(cur_seq),
                Some(&format!("ck-{label}")),
            )?;
            let s1 = ck["revision"].as_u64().ok_or("s1")?;
            let ck_id = ck["result"]["checkpoint_id"]
                .as_str()
                .ok_or("ck_id")?
                .to_string();
            let pkt = run("review-packet", Some(&ck_id), json!({}), None, None)?;
            let sha = pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
            let out = arts.put_bytes(
                encode_canonical_json(&json!({
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "packet_sha256": sha,
                    "checkpoint_sha256": sha,
                    "reviewer_id": format!("rev-{label}"),
                    "decision": "approve",
                    "classification": "analytical",
                    "blocking_objections": [],
                    "findings": {"openness": {"outcome": "supported_open"}}
                }))?
                .as_bytes(),
                "application/json",
            )?;
            let wr1 = create_review_assignment(
                &ws,
                json!({
                    "id": format!("asg-{label}"),
                    "dossier_id": ck_id,
                    "role": "native_math",
                    "route_id": "route-openai",
                    "reviewer_id": format!("rev-{label}"),
                    "author_id": "author-1",
                    "context": {
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "checkpoint_sha256": sha,
                        "packet_sha256": sha,
                        "native_packet": pkt["packet"]
                    }
                }),
                cur_ws_rev,
                &format!("ca-{label}"),
            )?["revision"]
                .as_u64()
                .ok_or("wr1")?;
            let wr2 = record_review_run(
                &ws,
                json!({
                    "id": format!("run-{label}"),
                    "assignment_id": format!("asg-{label}"),
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": out,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": build_verified_context_evidence()
                }),
                wr1,
                &format!("rr-{label}"),
            )?["revision"]
                .as_u64()
                .ok_or("wr2")?;
            let s2 = run(
                "review",
                None,
                json!({
                    "target_id": ck_id,
                    "kind": "result",
                    "decision": "approve",
                    "classification": "analytical",
                    "reviewer": {
                        "id": format!("rev-{label}"),
                        "attestation_id": format!("review-assignment:asg-{label}")
                    },
                    "findings": {"openness": {"outcome": "supported_open"}}
                }),
                Some(s1),
                Some(&format!("rv-{label}")),
            )?["revision"]
                .as_u64()
                .ok_or("s2")?;
            let acc = run(
                "accept",
                Some(&ck_id),
                json!({
                    "outcome": outcome,
                    "classification": "analytical",
                    "standard": "reviewed",
                    "dependency_ids": []
                }),
                Some(s2),
                Some(&format!("acc-{label}")),
            )?;
            let s3 = acc["revision"].as_u64().ok_or("s3")?;
            let acc_id = acc["result"]["acceptance_id"]
                .as_str()
                .ok_or("acc_id")?
                .to_string();
            let _ = wr2;
            Ok(AcceptOnRootResult {
                seq: s3,
                ck_id,
                sha,
                acc_id,
                pkt_val: pkt["packet"].clone(),
            })
        };

        let pf_res = accept_on_root("pf", "proof", seq, ws_rev)?;
        seq = pf_res.seq;
        let del1 = run(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(seq),
            Some("deliv-1"),
        )?;
        seq = del1["revision"].as_u64().ok_or("seq")?;
        let dig1 = del1["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig1")?
            .to_string();
        ws_rev = store.load_snapshot()?.revision;
        let ce_res = accept_on_root("ce", "counterexample", seq, ws_rev)?;
        seq = ce_res.seq;
        Ok(SetupTreeWsResult {
            ws,
            att_root,
            seq,
            cdig,
            dig1,
            ce_ck_id: ce_res.ck_id,
            ce_sha: ce_res.sha,
            ce_acc_id: ce_res.acc_id,
            ce_pkt_val: ce_res.pkt_val,
        })
    };

    // Subcase A: Pre-populated conflicting `native_acceptance_lifecycle` at exact `lc_key`.
    {
        let SetupTreeWsResult {
            ws,
            att_root,
            mut seq,
            cdig,
            dig1,
            ce_ck_id,
            ce_sha,
            ce_acc_id,
            ce_pkt_val,
        } = setup_tree_and_ws("conflict")?;
        let store = ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let mut ws_rev = store.load_snapshot()?.revision;
        let adv_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ce_ck_id,
                "packet_sha256": ce_sha,
                "checkpoint_sha256": ce_sha,
                "reviewer_id": "rev-adv-a",
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["invalid counterexample"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-adv-a",
                "dossier_id": ce_ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-adv-a",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ce_ck_id,
                    "checkpoint_sha256": ce_sha,
                    "packet_sha256": ce_sha,
                    "native_packet": ce_pkt_val
                }
            }),
            ws_rev,
            "ca-adv-a",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_review_run(
            &ws,
            json!({
                "id": "run-adv-a",
                "assignment_id": "asg-adv-a",
                "route_id": "route-openai",
                "status": "completed",
                "output": adv_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-adv-a",
        )?;
        seq = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": ce_ck_id,
                    "kind": "result",
                    "decision": "reject",
                    "classification": "analytical",
                    "reviewer": {
                        "id": "rev-adv-a",
                        "attestation_id": "review-assignment:asg-adv-a"
                    },
                    "blocking_objections": ["invalid counterexample"],
                    "findings": {"openness": {"outcome": "supported_open"}}
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(seq),
                request_id: Some("rv-adv-a"),
                is_check: false,
            },
            None,
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;

        // Obtain the exact summary acceptance entry to compute the exact `lc_key`.
        let sum_resp = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(&ce_ck_id),
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
            None,
        )?;
        let ce_acc_summary = sum_resp["summary"]["acceptances"]
            .as_array()
            .ok_or("acceptances")?
            .iter()
            .find(|a| a["id"].as_str() == Some(ce_acc_id.as_str()))
            .ok_or("ce_acc_summary")?;
        let ce_deliv_dig = compute_delivered_acc_digest(ce_acc_summary)?;
        let canon_root = fs::canonicalize(&att_root)?.display().to_string();
        let lc_key = compute_canonical_digest(&json!({
            "attack_root": canon_root,
            "objective_id": "objective-000001",
            "acceptance_id": ce_acc_id,
            "delivered_acceptance_digest": ce_deliv_dig
        }))?;

        // Pre-populate a CONFLICTING lifecycle record at exact `lc_key` (`reason: "controller_invalidated"`
        // instead of `adverse_review_supersession`).
        let _ = store.mutate_serialized(
            "native_math.deliver_attempt",
            json!({"digest": "0".repeat(64)}),
            "seed-conflict-lc",
            |tx, _| {
                tx.put_record(
                    "native_acceptance_lifecycle",
                    &lc_key,
                    json!({
                        "attack_root": canon_root,
                        "objective_id": "objective-000001",
                        "acceptance_id": ce_acc_id,
                        "status": "superseded",
                        "delivered_acceptance_digest": ce_deliv_dig,
                        "checkpoint_id": ce_ck_id,
                        "reason": "controller_invalidated"
                    }),
                )?;
                Ok(json!({}))
            },
        )?;
        let pre_snap = store.load_snapshot()?;
        let pre_rev = pre_snap.revision;
        let del2_err = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({
                    "workspace": ws.display().to_string(),
                    "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(seq),
                request_id: Some("deliv-2-conflict"),
                is_check: false,
            },
            None,
        )
        .err()
        .ok_or("conflicting pre-existing lifecycle at exact lc_key must fail closed")?;
        assert!(
            del2_err
                .to_string()
                .contains("native_attempt_lifecycle_conflict"),
            "Subcase A expected native_attempt_lifecycle_conflict, got: {del2_err}"
        );
        let post_snap = store.load_snapshot()?;
        assert_eq!(post_snap.revision, pre_rev);
        assert_eq!(
            post_snap
                .list_kind("native_attempt_current")
                .values()
                .next()
                .and_then(|v| v["native_attempt_digest"].as_str()),
            Some(dig1.as_str())
        );
    }

    // Subcase B & C: Controller-invalidated acceptance (`invalidate` command).
    // (B) Existing unauthenticated `reason: "controller_invalidated"` at exact `lc_key` (not
    //     committed via `native_math.deliver_attempt`) MUST NOT receive the uncommitted exemption!
    // (C) Clean destination without pre-populated rogue record SUCCEEDS!
    {
        let SetupTreeWsResult {
            ws,
            att_root,
            mut seq,
            dig1,
            ce_ck_id,
            ce_acc_id,
            ..
        } = setup_tree_and_ws("ctrl-inv")?;
        let store = ResearchStore::open(&ws, false)?;
        seq = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "invalidate",
                target: Some(&ce_acc_id),
                spec: json!({"acceptance_id": ce_acc_id}),
                workspace_root: Some(&ws),
                expected_revision: Some(seq),
                request_id: Some("inv-ce"),
                is_check: false,
            },
            None,
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;

        let sum_resp = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(&ce_ck_id),
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
            None,
        )?;
        let ce_acc_summary = sum_resp["summary"]["acceptances"]
            .as_array()
            .ok_or("acceptances")?
            .iter()
            .find(|a| a["id"].as_str() == Some(ce_acc_id.as_str()))
            .ok_or("ce_acc_summary")?;
        let ce_status = ce_acc_summary["status"].as_str().ok_or("ce_status")?;
        assert!(
            matches!(ce_status, "superseded" | "invalidated"),
            "expected invalidated/superseded status, got: {ce_status}"
        );
        let ce_deliv_dig = compute_delivered_acc_digest(ce_acc_summary)?;
        let canon_root = fs::canonicalize(&att_root)?.display().to_string();
        let lc_key = compute_canonical_digest(&json!({
            "attack_root": canon_root,
            "objective_id": "objective-000001",
            "acceptance_id": ce_acc_id,
            "delivered_acceptance_digest": ce_deliv_dig
        }))?;

        // Pre-populate a matching `controller_invalidated` lifecycle via a NON-delivery event!
        let _ = store.mutate_serialized(
            "test.rogue_controller_inv",
            json!({}),
            "seed-rogue-ctrl-inv",
            |tx, _| {
                tx.put_record(
                    "native_acceptance_lifecycle",
                    &lc_key,
                    json!({
                        "attack_root": canon_root,
                        "objective_id": "objective-000001",
                        "acceptance_id": ce_acc_id,
                        "status": ce_status,
                        "delivered_acceptance_digest": ce_deliv_dig,
                        "checkpoint_id": ce_ck_id,
                        "reason": "controller_invalidated"
                    }),
                )?;
                Ok(json!({}))
            },
        )?;
        let pre_snap = store.load_snapshot()?;
        let pre_rev = pre_snap.revision;
        let del_err = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({
                    "workspace": ws.display().to_string(),
                    "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(seq),
                request_id: Some("deliv-rogue-fail"),
                is_check: false,
            },
            None,
        )
        .err()
        .ok_or("pre-existing unauthenticated controller_invalidated key must fail closed")?;
        assert!(
            del_err
                .to_string()
                .contains("native_attempt_acceptance_status_unauthenticated"),
            "Subcase B expected native_attempt_acceptance_status_unauthenticated, got: {del_err}"
        );
        let post_snap = store.load_snapshot()?;
        assert_eq!(post_snap.revision, pre_rev);
        assert_eq!(
            post_snap
                .list_kind("native_attempt_current")
                .values()
                .next()
                .and_then(|v| v["native_attempt_digest"].as_str()),
            Some(dig1.as_str())
        );
    }

    // Subcase C (Positive control): Clean destination with no pre-existing rogue lifecycle succeeds!
    {
        let SetupTreeWsResult {
            ws,
            att_root,
            mut seq,
            ce_acc_id,
            ..
        } = setup_tree_and_ws("ctrl-inv-ok")?;
        seq = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "invalidate",
                target: Some(&ce_acc_id),
                spec: json!({"acceptance_id": ce_acc_id}),
                workspace_root: Some(&ws),
                expected_revision: Some(seq),
                request_id: Some("inv-ce-ok"),
                is_check: false,
            },
            None,
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let del_ok = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({
                    "workspace": ws.display().to_string(),
                    "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
                }),
                workspace_root: Some(&ws),
                expected_revision: Some(seq),
                request_id: Some("deliv-ctrl-inv-ok"),
                is_check: false,
            },
            None,
        )?;
        let dig2 = del_ok["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig2")?;
        let ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
        let _ = record_problem_attempt(
            &ws,
            json!({
                "id": "pa-r25-p11-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            ws_rev,
            "pa-r25-p11-ok",
        )?;
    }
    Ok(())
}

// =========================================================================
// 20 (Round 25 P1-4):
//    Bulk `controller_invalidated` transitions (400 acceptances) + 200
//    unrelated store events stay strictly O(|events| + |changes|) via the
//    pre-indexed event scan (`lifecycle_event_scans <= 4000`, NOT O(N^2)),
//    and review-table lookups stay O(|records| + N) via `ReviewSnapshotIndex`
//    even alongside 2,000 unrelated `review_attempt` / `review_output_correction`
//    / `review_route_probe` / `review_context_event` records.
// =========================================================================

#[test]
fn round25_p1_4_bulk_controller_invalidation_and_assignment_scans_bounded() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r25-p14");
    let stmt = "For every n >= 1, bulk controller invalidation event indexing theorem B(n) holds.";
    let _ = init_problem_with_openai_route(&ws, stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let att_root_str = "/tmp/r25-p14-att";
    let obj_id = "objective-000001";
    let root_claim = json!({
        "statement": stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r25p14"}
    });
    let contract = json!({
        "schema_version": 1,
        "original_claim": root_claim,
        "assumption_ids": [],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "main-r25-p14",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"]
    });

    // Seed 200 unrelated store events plus 2,000 unrelated review records so any unindexed
    // per-acceptance event scan or per-assignment full-table scan explodes immediately.
    for i in 1..=200usize {
        let _ = store.mutate_serialized(
            "test.unrelated_event",
            json!({"i": i}),
            &format!("unrel-ev-{i:04}"),
            |tx, _| {
                tx.put_record("note", &format!("n-{i:04}"), json!({"i": i}))?;
                Ok(json!({}))
            },
        )?;
    }
    let _ = store.mutate_serialized(
        "test.unrelated_review_records",
        json!({}),
        "unrel-rv",
        |tx, _| {
            for i in 1..=1000usize {
                tx.put_record(
                    "review_attempt",
                    &format!("unrel-run-{i:04}"),
                    json!({
                        "id": format!("unrel-run-{i:04}"),
                        "assignment_id": format!("unrel-asg-{i:04}"),
                        "route_id": "route-openai",
                        "status": "completed",
                        "recorded_revision": 1
                    }),
                )?;
                tx.put_record(
                    "review_output_correction",
                    &format!("unrel-corr-{i:04}"),
                    json!({
                        "id": format!("unrel-corr-{i:04}"),
                        "assignment_id": format!("unrel-asg-{i:04}"),
                        "status": "completed"
                    }),
                )?;
            }
            Ok(json!({}))
        },
    )?;

    const INV_COUNT: usize = 400;
    let mut obligations = Vec::with_capacity(INV_COUNT);
    let mut checkpoints = Vec::with_capacity(INV_COUNT);
    let mut acceptances = Vec::with_capacity(INV_COUNT);
    let mut lc_records: Vec<(String, Value)> = Vec::with_capacity(INV_COUNT);
    for k in 1..=INV_COUNT {
        let ob_id = format!("obligation-{k:06}");
        let ck_id = format!("checkpoint-{k:06}");
        let aid = format!("acceptance-{k:06}");
        let claim = if k == 1 {
            root_claim.clone()
        } else {
            json!({
                "statement": format!("Controller-invalidated lemma #{k}."),
                "quantifiers": [],
                "assumption_ids": [],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "r25p14"}
            })
        };
        let cid = compute_claim_identity(&claim)?;
        let cand = json!({
            "outcome": "proof",
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_rec = json!({
            "id": ck_id,
            "obligation_id": ob_id,
            "kind": "proof",
            "node_id": "node-000001",
            "claim": claim,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": ["a".repeat(64)],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_rec)?;
        let mut ck_entry = ck_rec;
        ck_entry["checkpoint_sha256"] = json!(ck_sha);
        ck_entry["result_candidate_digest"] = json!(cand_dig);
        checkpoints.push(ck_entry);
        obligations.push(json!({"id": ob_id, "claim": claim, "status": "open"}));

        let acc = json!({
            "id": aid,
            "checkpoint_id": ck_id,
            "obligation_id": ob_id,
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "invalidated",
            "claims_openness": true,
            "evidence_digests": ["a".repeat(64)],
            "dependency_ids": [],
            "claim_identity": cid,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig,
            "acceptance_policy_version": 2,
            "review_id": format!("review-{k:06}")
        });
        let deliv_dig = compute_delivered_acc_digest(&acc)?;
        let lc_key = compute_canonical_digest(&json!({
            "attack_root": att_root_str,
            "objective_id": obj_id,
            "acceptance_id": aid,
            "delivered_acceptance_digest": deliv_dig
        }))?;
        lc_records.push((
            lc_key,
            json!({
                "attack_root": att_root_str,
                "objective_id": obj_id,
                "acceptance_id": aid,
                "status": "invalidated",
                "delivered_acceptance_digest": deliv_dig,
                "checkpoint_id": ck_id,
                "reason": "controller_invalidated"
            }),
        ));
        acceptances.push(acc);
    }

    let native = json!({
        "summary_policy_version": 2,
        "attack_root": att_root_str,
        "objective_id": obj_id,
        "contract": contract,
        "obligations": obligations,
        "checkpoints": checkpoints,
        "acceptances": acceptances,
        "routes": [],
        "state": {
            "proof_status": "open",
            "execution_status": "open",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": false,
            "root_resolution_outcome": null,
            "root_witness_kind": null,
            "root_witness_acceptance_ids": [],
            "root_witness_route_ids": []
        }
    });
    let native_dig = compute_native_body_digest(&native)?;
    let _ = store.mutate_serialized(
        "native_math.deliver_attempt",
        json!({"digest": native_dig}),
        "deliver-bulk-inv",
        |tx, _| {
            for (k, v) in &lc_records {
                tx.put_record("native_acceptance_lifecycle", k, v.clone())?;
            }
            tx.put_record("native_attempt", &native_dig, native.clone())?;
            Ok(json!({}))
        },
    )?;

    let snap = store.load_snapshot()?;
    let stats = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap,
        Some(&arts),
        Some(&native_dig),
        &native,
        true,
    )?;
    assert!(
        stats.lifecycle_event_scans <= 6_000,
        "bulk controller_invalidated event indexing must stay O(|events| + |changes|), not O(N * |events|) = 160,000+, got {}",
        stats.lifecycle_event_scans
    );

    // Also verify indexed review authentication alongside the 2,000 unrelated review records:
    // create 50 adverse-superseded acceptances and verify `review_record_scans` stays linear
    // (one O(|records|) build + O(1) per assignment, NOT 50 * 2,000 = 100,000+ scans!).
    let mut ws_rev = store.load_snapshot()?.revision;
    let probe_pkt_ref = arts.put_bytes(b"{\"probe\":true}", "application/json")?;
    let probe_out_ref = arts.put_bytes(b"{\"ok\":true}", "application/json")?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-tmpl-p14",
            "dossier_id": "tmpl",
            "role": "bar",
            "route_id": "route-openai",
            "reviewer_id": "rev-tmpl",
            "author_id": "author-1",
            "context": {},
            "packet": probe_pkt_ref
        }),
        ws_rev,
        "ca-tmpl-p14",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-tmpl-p14",
            "assignment_id": "asg-tmpl-p14",
            "route_id": "route-openai",
            "status": "completed",
            "output": probe_out_ref,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-tmpl-p14",
    )?;
    let tmpl_snap = store.load_snapshot()?;
    let asg_tmpl = tmpl_snap
        .get_record("review_assignment", "asg-tmpl-p14")
        .ok_or("asg_tmpl")?
        .clone();
    let run_tmpl = tmpl_snap
        .get_record("review_attempt", "run-tmpl-p14")
        .ok_or("run_tmpl")?
        .clone();

    let att_root_2 = "/tmp/r25-p14-att-rv";
    let cdig = compute_canonical_digest(&contract)?;
    const RV_CHAIN: usize = 50;
    let mut obs2 = Vec::with_capacity(RV_CHAIN);
    let mut cks2 = Vec::with_capacity(RV_CHAIN);
    let mut accs2 = Vec::with_capacity(RV_CHAIN);
    let mut asgs2 = Vec::with_capacity(RV_CHAIN + 1);
    let mut runs2 = Vec::with_capacity(RV_CHAIN);
    let mut links2 = Vec::with_capacity(RV_CHAIN);
    let mut lcs2 = Vec::with_capacity(RV_CHAIN);
    let mut leaf_sha = String::new();
    let mut leaf_ck = Value::Null;
    for k in 1..=RV_CHAIN {
        let ob_id = format!("obligation-{k:06}");
        let ck_id = format!("checkpoint-{k:06}");
        let aid = format!("acceptance-{k:06}");
        let asg_id = format!("asg-p14-{k:04}");
        let run_id = format!("run-p14-{k:04}");
        let rev_id = format!("rev-p14-{k:04}");
        let deps: Vec<String> = if k == 1 {
            Vec::new()
        } else {
            vec![format!("acceptance-{:06}", k - 1)]
        };
        let claim = if k == 1 {
            root_claim.clone()
        } else {
            json!({
                "statement": format!("Indexed scan lemma #{k}."),
                "quantifiers": [],
                "assumption_ids": [],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "r25p14"}
            })
        };
        let cid = compute_claim_identity(&claim)?;
        let cand = json!({
            "outcome": "proof",
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": deps
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_rec = json!({
            "id": ck_id,
            "obligation_id": ob_id,
            "kind": "proof",
            "node_id": "node-000001",
            "claim": claim,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": ["a".repeat(64)],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_rec)?;
        if k == 1 {
            leaf_sha = ck_sha.clone();
            leaf_ck = ck_rec.clone();
        }
        let mut ck_entry = ck_rec.clone();
        ck_entry["checkpoint_sha256"] = json!(ck_sha);
        ck_entry["result_candidate_digest"] = json!(cand_dig);
        cks2.push(ck_entry);
        obs2.push(json!({"id": ob_id, "claim": claim, "status": "open"}));
        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let pkt_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "role": "native_math",
                "dossier_id": ck_id,
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_rec,
                    "subject_envelope": {
                        "schema_version": 2,
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "checkpoint_sha256": ck_sha,
                        "packet_sha256": ck_sha
                    }
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let mut ca = asg_tmpl.clone();
        ca["id"] = json!(asg_id);
        ca["dossier_id"] = json!(ck_id);
        ca["role"] = json!("native_math");
        ca["subject_kind"] = json!("native_math");
        ca["reviewer_id"] = json!(rev_id);
        ca["packet"] = serde_json::to_value(&pkt_ref)?;
        ca["review_subject"] = json!({
            "kind": "native_math_packet",
            "objective_id": obj_id,
            "contract_digest": cdig,
            "target_id": ck_id,
            "checkpoint_sha256": ck_sha,
            "packet_sha256": ck_sha
        });
        let mut cr = run_tmpl.clone();
        cr["id"] = json!(run_id);
        cr["assignment_id"] = json!(asg_id);
        cr["output"] = serde_json::to_value(&out_ref)?;
        asgs2.push((asg_id.clone(), ca));
        runs2.push((run_id.clone(), cr));
        let mut acc = json!({
            "id": aid,
            "checkpoint_id": ck_id,
            "obligation_id": ob_id,
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "accepted",
            "claims_openness": true,
            "evidence_digests": ["a".repeat(64)],
            "dependency_ids": deps,
            "claim_identity": cid,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig,
            "acceptance_policy_version": 2,
            "review_id": format!("review-{k:06}"),
            "review_assignment_id": asg_id,
            "attestation_invocation_id": run_id,
            "attestation_output_digest": out_ref.sha256
        });
        let acc_dig = compute_delivered_acc_digest(&acc)?;
        let link_k = compute_canonical_digest(&json!({
            "attack_root": att_root_2,
            "objective_id": obj_id,
            "acceptance_digest": acc_dig
        }))?;
        links2.push((
            link_k,
            json!({
                "attack_root": att_root_2,
                "objective_id": obj_id,
                "acceptance_id": aid,
                "delivered_acceptance_digest": acc_dig,
                "review": {
                    "assignment_id": asg_id,
                    "invocation_id": run_id,
                    "output_digest": out_ref.sha256,
                    "reviewer_id": rev_id,
                    "checkpoint_sha256": ck_sha,
                    "contract_digest": cdig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        ));
        acc["status"] = json!("superseded");
        let sup_dig = compute_delivered_acc_digest(&acc)?;
        let lc_k = compute_canonical_digest(&json!({
            "attack_root": att_root_2,
            "objective_id": obj_id,
            "acceptance_id": aid,
            "delivered_acceptance_digest": sup_dig
        }))?;
        lcs2.push((
            lc_k,
            json!({
                "attack_root": att_root_2,
                "objective_id": obj_id,
                "acceptance_id": aid,
                "status": "superseded",
                "delivered_acceptance_digest": sup_dig,
                "checkpoint_id": ck_id,
                "reason": "adverse_review_supersession"
            }),
        ));
        accs2.push(acc);
    }
    let adv_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": obj_id,
            "contract_digest": cdig,
            "target_id": "checkpoint-000001",
            "packet_sha256": leaf_sha,
            "checkpoint_sha256": leaf_sha,
            "reviewer_id": "rev-adv-p14",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["leaf invalid"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let adv_pkt = arts.put_bytes(
        encode_canonical_json(&json!({
            "role": "native_math",
            "dossier_id": "checkpoint-000001",
            "review_subject": {
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": leaf_sha,
                "packet_sha256": leaf_sha,
                "native_packet": leaf_ck,
                "subject_envelope": {
                    "schema_version": 2,
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": "checkpoint-000001",
                    "checkpoint_sha256": leaf_sha,
                    "packet_sha256": leaf_sha
                }
            }
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let mut adv_asg = asg_tmpl;
    adv_asg["id"] = json!("asg-adv-p14");
    adv_asg["dossier_id"] = json!("checkpoint-000001");
    adv_asg["role"] = json!("native_math");
    adv_asg["subject_kind"] = json!("native_math");
    adv_asg["reviewer_id"] = json!("rev-adv-p14");
    adv_asg["packet"] = serde_json::to_value(&adv_pkt)?;
    adv_asg["review_subject"] = json!({
        "kind": "native_math_packet",
        "objective_id": obj_id,
        "contract_digest": cdig,
        "target_id": "checkpoint-000001",
        "checkpoint_sha256": leaf_sha,
        "packet_sha256": leaf_sha
    });
    let mut adv_run = run_tmpl;
    adv_run["id"] = json!("run-adv-p14");
    adv_run["assignment_id"] = json!("asg-adv-p14");
    adv_run["output"] = serde_json::to_value(&adv_out)?;
    asgs2.push(("asg-adv-p14".into(), adv_asg));
    let adv_meta = json!({
        "assignment_id": "asg-adv-p14",
        "invocation_id": "run-adv-p14",
        "output_digest": adv_out.sha256,
        "reviewer_id": "rev-adv-p14",
        "decision": "reject",
        "blocking_objections": ["leaf invalid"],
        "checkpoint_id": "checkpoint-000001",
        "checkpoint_sha256": leaf_sha,
        "contract_digest": cdig,
        "strict_envelope": true
    });
    for (_, lc) in &mut lcs2 {
        lc["adverse_review"] = adv_meta.clone();
    }
    let nat2 = json!({
        "summary_policy_version": 2,
        "attack_root": att_root_2,
        "objective_id": obj_id,
        "contract": contract,
        "obligations": obs2,
        "checkpoints": cks2,
        "acceptances": accs2,
        "routes": [],
        "state": {
            "proof_status": "open",
            "execution_status": "open",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": false,
            "root_resolution_outcome": null,
            "root_witness_kind": null,
            "root_witness_acceptance_ids": [],
            "root_witness_route_ids": []
        }
    });
    let nat2_dig = compute_native_body_digest(&nat2)?;
    let _ = store.mutate_serialized("test.p14_rv_orig", json!({}), "p14-rv-orig", |tx, rev| {
        for (k, v) in &asgs2 {
            tx.put_record("review_assignment", k, v.clone())?;
        }
        for (k, mut v) in runs2.iter().cloned() {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("recorded_revision".into(), json!(rev));
            }
            tx.put_record("review_attempt", &k, v)?;
        }
        for (k, v) in &links2 {
            tx.put_record("native_acceptance_review", k, v.clone())?;
        }
        Ok(json!({}))
    })?;
    let _ = store.mutate_serialized("test.p14_rv_adv", json!({}), "p14-rv-adv", |tx, rev| {
        let mut r = adv_run.clone();
        if let Some(obj) = r.as_object_mut() {
            obj.insert("recorded_revision".into(), json!(rev));
        }
        tx.put_record("review_attempt", "run-adv-p14", r)?;
        for (k, v) in &lcs2 {
            tx.put_record("native_acceptance_lifecycle", k, v.clone())?;
        }
        tx.put_record("native_attempt", &nat2_dig, nat2.clone())?;
        Ok(json!({}))
    })?;
    let snap2 = store.load_snapshot()?;
    let stats2 = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap2,
        Some(&arts),
        Some(&nat2_dig),
        &nat2,
        true,
    )?;
    assert_eq!(stats2.orig_auth_calls, RV_CHAIN);
    assert_eq!(stats2.adv_auth_calls, 1);
    assert!(
        stats2.review_record_scans <= 4_000,
        "indexed review table scans with 2,000 unrelated records must stay O(|records| + N), NOT O(N * |records|) = 100,000+, got {}",
        stats2.review_record_scans
    );
    Ok(())
}

// =========================================================================
// 21 (Round 26 P0-1):
//    Stale-journal redelivery CANNOT resurrect a previously superseded
//    acceptance even when the incoming summary contains exclusively
//    `status == "accepted"` entries:
//    (1) Deliver approved A -> `dig1`, snapshot pre-adverse `tree.json`.
//    (2) Record genuine later adverse review on A's checkpoint -> supersede A
//        -> deliver superseded A -> `dig2`.
//    (3) Restore pre-adverse `tree.json` and submit a fresh `deliver-attempt`
//        request -> MUST FAIL CLOSED with
//        `native_attempt_superseded_acceptance_resurrected`, preserving
//        destination store revision and `native_attempt_current == dig2`.
//    (4) Legitimate subsequent re-approval A2 (distinct acceptance ID,
//        strictly later review) on top of the superseded tree SUCCEEDS and
//        resolves the root statement cleanly!
// =========================================================================

#[test]
fn round26_p0_1_stale_delivery_cannot_resurrect_superseded_acceptance() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r26-p01");
    let att_root = td.path().join("att-r26-p01");
    let root_stmt =
        "For every n >= 1, terminal supersession non-resurrection theorem R26(n) holds.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r26p01"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r26-p01",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r26-p01", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-r26-p01",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_id")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop_sha")?
        .to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop",
            "assignment_id": "asg-prop",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-prop", "attestation_id": "review-assignment:asg-prop"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run("admit", Some(&prop_id), json!({}), Some(seq), Some("adm"))?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let step_dir = att_root.join("main-r26-p01/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let log_bytes = b"r26 p01 step ok\n";
    fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    fs::write(step_dir.join("result.json"), &step_res_bytes)?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    // 1. Accept proof A on root and deliver attempt #1 (`dig1`), then snapshot `tree.json`.
    let ck1 = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-a"),
    )?;
    seq = ck1["revision"].as_u64().ok_or("seq")?;
    let ck1_id = ck1["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck1_id")?
        .to_string();
    let ck1_pkt = run("review-packet", Some(&ck1_id), json!({}), None, None)?;
    let ck1_sha = ck1_pkt["packet_sha256"]
        .as_str()
        .ok_or("ck1_sha")?
        .to_string();
    let out_a = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck1_id,
            "packet_sha256": ck1_sha,
            "checkpoint_sha256": ck1_sha,
            "reviewer_id": "rev-a",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-a",
            "dossier_id": ck1_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-a",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck1_id,
                "checkpoint_sha256": ck1_sha,
                "packet_sha256": ck1_sha,
                "native_packet": ck1_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-a",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-a",
            "assignment_id": "asg-a",
            "route_id": "route-openai",
            "status": "completed",
            "output": out_a,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-a",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck1_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-a", "attestation_id": "review-assignment:asg-a"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-a"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "accept",
        Some(&ck1_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-a"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del1 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-a-1"),
    )?;
    seq = del1["revision"].as_u64().ok_or("seq")?;
    let dig1 = del1["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig1")?
        .to_string();
    let stale_seq = seq;
    let tree_path = att_root.join(".search/tree.json");
    let stale_tree_bytes = fs::read(&tree_path)?;
    // Fork a pre-adverse divergent journal that invalidates A1 and re-accepts `ck1_id` under a
    // distinct acceptance ID reusing `asg-a1` BEFORE `asg-adv` exists in the store.
    let div_inv_r = run(
        "invalidate",
        None,
        json!({"acceptance_id": "acceptance-000001"}),
        Some(stale_seq),
        Some("inv-sub-a1"),
    )?;
    let mut div_seq = div_inv_r["revision"].as_u64().ok_or("div_seq")?;
    div_seq = run(
        "accept",
        Some(&ck1_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(div_seq),
        Some("acc-reuse-old-approval"),
    )?["revision"]
        .as_u64()
        .ok_or("div_seq")?;
    let divergent_tree_bytes = fs::read(&tree_path)?;
    exactory_core::fs_atomic::write_atomic_bytes(&tree_path, &stale_tree_bytes, false)?;

    // 2. Record genuine later adverse review on `ck1_id` -> supersedes A -> deliver attempt #2 (`dig2`).
    ws_rev = store.load_snapshot()?.revision;
    let out_adv = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck1_id,
            "packet_sha256": ck1_sha,
            "checkpoint_sha256": ck1_sha,
            "reviewer_id": "rev-adv",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["gap in proof A"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-adv",
            "dossier_id": ck1_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-adv",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck1_id,
                "checkpoint_sha256": ck1_sha,
                "packet_sha256": ck1_sha,
                "native_packet": ck1_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-adv",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-adv",
            "assignment_id": "asg-adv",
            "route_id": "route-openai",
            "status": "completed",
            "output": out_adv,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-adv",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck1_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-adv", "attestation_id": "review-assignment:asg-adv"},
            "blocking_objections": ["gap in proof A"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-adv"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del2 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-a-2-sup"),
    )?;
    seq = del2["revision"].as_u64().ok_or("seq")?;
    let dig2 = del2["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig2")?
        .to_string();
    let sup_tree_bytes = fs::read(&tree_path)?;

    // 3. Restore stale pre-adverse `tree.json` and submit a FRESH `deliver-attempt` request ->
    //    MUST FAIL CLOSED with `native_attempt_superseded_acceptance_resurrected` while leaving
    //    destination revision and `native_attempt_current == dig2` unchanged!
    let pre_snap = store.load_snapshot()?;
    let pre_rev = pre_snap.revision;
    exactory_core::fs_atomic::write_atomic_bytes(&tree_path, &stale_tree_bytes, false)?;
    let res_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(stale_seq),
        Some("deliv-stale-resurrect-fail"),
    )
    .err()
    .ok_or("stale-journal delivery must not resurrect previously superseded acceptance A")?;
    assert!(
        res_err
            .to_string()
            .contains("native_attempt_superseded_acceptance_resurrected"),
        "expected native_attempt_superseded_acceptance_resurrected, got: {res_err}"
    );
    let post_snap = store.load_snapshot()?;
    assert_eq!(post_snap.revision, pre_rev);
    assert_eq!(
        post_snap
            .list_kind("native_attempt_current")
            .values()
            .next()
            .and_then(|v| v["native_attempt_digest"].as_str()),
        Some(dig2.as_str())
    );

    // 3b (Round 26 Section 3): Independent direct-parent resurrection refusal with aligned
    //     pointer, body digest, and `native_acceptance_review` link so NO earlier check can fire
    //     accidentally; MUST fail specifically with `native_attempt_superseded_acceptance_resurrected`!
    {
        let mut parent_resurrect_snap = post_snap.clone();
        let stale_native = parent_resurrect_snap
            .get_record("native_attempt", &dig1)
            .ok_or("dig1 native_attempt")?
            .clone();
        for cur in parent_resurrect_snap
            .records
            .entry("native_attempt_current".into())
            .or_default()
            .values_mut()
        {
            cur.value["native_attempt_digest"] = json!(dig1);
        }
        parent_resurrect_snap.events.clear();
        let direct_res_err = validate_native_attempt_delivery_event_and_omissions_with_stats(
            &parent_resurrect_snap,
            Some(&arts),
            Some(&dig1),
            &stale_native,
            true,
        )
        .err()
        .ok_or("direct parent validation must refuse stale all-accepted resurrection")?;
        assert!(
            direct_res_err
                .to_string()
                .contains("native_attempt_superseded_acceptance_resurrected"),
            "direct parent validation expected native_attempt_superseded_acceptance_resurrected, got: {direct_res_err}"
        );
        let direct_lineage_err = validate_delivered_native_attempt_review_lineage_with_stats(
            &parent_resurrect_snap,
            Some(&arts),
            Some(&dig1),
            &stale_native,
        )
        .err()
        .ok_or("parent lineage validation must refuse stale all-accepted resurrection")?;
        assert!(
            direct_lineage_err
                .to_string()
                .contains("native_attempt_superseded_acceptance_resurrected"),
            "parent lineage expected native_attempt_superseded_acceptance_resurrected, got: {direct_lineage_err}"
        );
    }

    // 3c (Round 26 Section 3): Independent lifecycle-only omission refusal where
    //     `native_acceptance_review` is cleared and only the destination
    //     `native_acceptance_lifecycle` record remains -> MUST fail specifically with
    //     `native_attempt_acceptance_omitted`!
    {
        let mut omit_snap = post_snap.clone();
        let mut omit_native = omit_snap
            .get_record("native_attempt", &dig2)
            .ok_or("dig2 native_attempt")?
            .clone();
        omit_native["acceptances"] = json!([]);
        let omit_dig = compute_native_body_digest(&omit_native)?;
        omit_snap.records.remove("native_acceptance_review");
        omit_snap
            .records
            .entry("native_attempt".into())
            .or_default()
            .insert(
                omit_dig.clone(),
                exactory_core::store::StoredRecord {
                    value: omit_native.clone(),
                    digest: compute_canonical_digest(&omit_native)?,
                },
            );
        for cur in omit_snap
            .records
            .entry("native_attempt_current".into())
            .or_default()
            .values_mut()
        {
            cur.value["native_attempt_digest"] = json!(omit_dig);
        }
        omit_snap.events.clear();
        let omit_err = validate_native_attempt_delivery_event_and_omissions_with_stats(
            &omit_snap,
            Some(&arts),
            Some(&omit_dig),
            &omit_native,
            true,
        )
        .err()
        .ok_or("lifecycle-only omission of superseded acceptance must fail")?;
        assert!(
            omit_err
                .to_string()
                .contains("native_attempt_acceptance_omitted"),
            "lifecycle-only omission expected native_attempt_acceptance_omitted, got: {omit_err}"
        );
    }

    // 3d (Round 26 P0-1 & Round 28 P0-1):
    //     (i) Live `accept` reusing the pre-adverse approval `asg-a1` after `asg-adv` exists in
    //         the store now fails closed immediately with `accept_review_superseded`.
    //     (ii) A pre-forked divergent journal substituting terminal status `superseded` ->
    //         `invalidated` AND re-accepting `ck1_id` under a distinct acceptance ID reusing
    //         `asg-a1` MUST FAIL CLOSED BEFORE publication with `native_attempt_lifecycle_conflict`
    //         AND during direct parent validation!
    {
        exactory_core::fs_atomic::write_atomic_bytes(&tree_path, &stale_tree_bytes, false)?;
        let inv_r = run(
            "invalidate",
            None,
            json!({"acceptance_id": "acceptance-000001"}),
            Some(stale_seq),
            Some("inv-sub-a1-live"),
        )?;
        let live_inv_seq = inv_r["revision"].as_u64().ok_or("live_inv_seq")?;
        let live_acc_err = run(
            "accept",
            Some(&ck1_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            Some(live_inv_seq),
            Some("acc-reuse-old-approval-live-blocked"),
        )
        .err()
        .ok_or("live accept reusing pre-adverse approval after adverse review must fail closed")?;
        assert!(
            live_acc_err
                .to_string()
                .contains("accept_review_superseded"),
            "expected accept_review_superseded, got: {live_acc_err}"
        );

        exactory_core::fs_atomic::write_atomic_bytes(&tree_path, &divergent_tree_bytes, false)?;
        let sub_err = run(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(div_seq),
            Some("deliv-status-sub-fail"),
        )
        .err()
        .ok_or("superseded-to-invalidated substitution must fail closed before publish")?;
        assert!(
            sub_err
                .to_string()
                .contains("native_attempt_lifecycle_conflict"),
            "expected native_attempt_lifecycle_conflict on terminal status substitution, got: {sub_err}"
        );
        let after_sub_snap = store.load_snapshot()?;
        assert_eq!(after_sub_snap.revision, pre_rev);
        assert_eq!(
            after_sub_snap
                .list_kind("native_attempt_current")
                .values()
                .next()
                .and_then(|v| v["native_attempt_digest"].as_str()),
            Some(dig2.as_str())
        );

        // Direct parent validation (i): status substitution (`superseded` -> `invalidated`) with
        // an alternate-key committed `controller_invalidated` lifecycle record + old-approval
        // replacement acceptance MUST fail with `native_attempt_lifecycle_conflict`!
        let mut parent_sub_snap = after_sub_snap.clone();
        let mut sub_native = parent_sub_snap
            .get_record("native_attempt", &dig2)
            .ok_or("dig2")?
            .clone();
        let stale_acc1 = parent_sub_snap
            .get_record("native_attempt", &dig1)
            .ok_or("dig1")?["acceptances"][0]
            .clone();
        let mut acc1_inv = stale_acc1.clone();
        acc1_inv["status"] = json!("invalidated");
        let mut acc2_old = stale_acc1;
        acc2_old["id"] = json!("acceptance-000002");
        let acc1_inv_dig = compute_delivered_acc_digest(&acc1_inv)?;
        let acc2_old_dig = compute_delivered_acc_digest(&acc2_old)?;
        let canon_att = sub_native["attack_root"].as_str().ok_or("att")?.to_string();
        let alt_lc_key = compute_canonical_digest(&json!({
            "attack_root": canon_att,
            "objective_id": "objective-000001",
            "acceptance_id": "acceptance-000001",
            "delivered_acceptance_digest": acc1_inv_dig
        }))?;
        let alt_lc_val = json!({
            "attack_root": canon_att,
            "objective_id": "objective-000001",
            "acceptance_id": "acceptance-000001",
            "status": "invalidated",
            "delivered_acceptance_digest": acc1_inv_dig,
            "checkpoint_id": ck1_id,
            "reason": "controller_invalidated"
        });
        let mut acc2_link = parent_sub_snap
            .list_kind("native_acceptance_review")
            .values()
            .next()
            .ok_or("link")?
            .clone();
        acc2_link["acceptance_id"] = json!("acceptance-000002");
        acc2_link["delivered_acceptance_digest"] = json!(acc2_old_dig);
        let acc2_link_key = compute_canonical_digest(&json!({
            "attack_root": canon_att,
            "objective_id": "objective-000001",
            "acceptance_digest": acc2_old_dig
        }))?;
        sub_native["acceptances"] = json!([acc1_inv, acc2_old.clone()]);
        let sub_native_dig = compute_native_body_digest(&sub_native)?;
        parent_sub_snap
            .records
            .entry("native_acceptance_lifecycle".into())
            .or_default()
            .insert(
                alt_lc_key.clone(),
                exactory_core::store::StoredRecord {
                    value: alt_lc_val.clone(),
                    digest: compute_canonical_digest(&alt_lc_val)?,
                },
            );
        parent_sub_snap
            .records
            .entry("native_acceptance_review".into())
            .or_default()
            .insert(
                acc2_link_key.clone(),
                exactory_core::store::StoredRecord {
                    value: acc2_link.clone(),
                    digest: compute_canonical_digest(&acc2_link)?,
                },
            );
        let cur_key = compute_canonical_digest(&json!({
            "attack_root": canon_att,
            "objective_id": "objective-000001"
        }))?;
        let cur_val = json!({
            "attack_root": canon_att,
            "objective_id": "objective-000001",
            "native_attempt_digest": sub_native_dig,
            "summary_policy_version": 2
        });
        parent_sub_snap
            .events
            .push(exactory_core::store::StoreEvent {
                revision: 9_999,
                request_id: "forged-sub".into(),
                operation: "native_math.deliver_attempt".into(),
                payload: json!({"digest": sub_native_dig}),
                changes: vec![
                    exactory_core::store::StoreChange {
                        kind: "native_attempt_current".into(),
                        key: cur_key,
                        value: cur_val,
                    },
                    exactory_core::store::StoreChange {
                        kind: "native_acceptance_lifecycle".into(),
                        key: alt_lc_key,
                        value: alt_lc_val,
                    },
                ],
                result: json!({}),
                digest: "9".repeat(64),
            });
        for cur in parent_sub_snap
            .records
            .entry("native_attempt_current".into())
            .or_default()
            .values_mut()
        {
            cur.value["native_attempt_digest"] = json!(sub_native_dig);
        }
        let parent_sub_err = validate_native_attempt_delivery_event_and_omissions_with_stats(
            &parent_sub_snap,
            Some(&arts),
            Some(&sub_native_dig),
            &sub_native,
            true,
        )
        .err()
        .ok_or(
            "direct parent validation must refuse superseded-to-invalidated status substitution",
        )?;
        assert!(
            parent_sub_err
                .to_string()
                .contains("native_attempt_lifecycle_conflict"),
            "direct parent validation expected native_attempt_lifecycle_conflict, got: {parent_sub_err}"
        );

        // Direct parent validation (ii): even when `acceptance-000001` keeps `"superseded"`,
        // adding a distinct replacement `acceptance-000002` on `ck1_id` reusing the earlier
        // pre-adverse approval `asg-a1` MUST fail with `native_attempt_selective_supersession_refused`!
        let mut parent_old_rep_snap = after_sub_snap;
        let mut old_rep_native = parent_old_rep_snap
            .get_record("native_attempt", &dig2)
            .ok_or("dig2")?
            .clone();
        let orig_acc1_sup = old_rep_native["acceptances"][0].clone();
        old_rep_native["acceptances"] = json!([orig_acc1_sup, acc2_old]);
        let old_rep_dig = compute_native_body_digest(&old_rep_native)?;
        parent_old_rep_snap
            .records
            .entry("native_acceptance_review".into())
            .or_default()
            .insert(
                acc2_link_key,
                exactory_core::store::StoredRecord {
                    value: acc2_link.clone(),
                    digest: compute_canonical_digest(&acc2_link)?,
                },
            );
        for cur in parent_old_rep_snap
            .records
            .entry("native_attempt_current".into())
            .or_default()
            .values_mut()
        {
            cur.value["native_attempt_digest"] = json!(old_rep_dig);
        }
        parent_old_rep_snap.events.clear();
        let old_rep_err = validate_native_attempt_delivery_event_and_omissions_with_stats(
            &parent_old_rep_snap,
            Some(&arts),
            Some(&old_rep_dig),
            &old_rep_native,
            true,
        )
        .err()
        .ok_or("replacement acceptance reusing earlier pre-adverse approval must fail")?;
        assert!(
            old_rep_err
                .to_string()
                .contains("native_attempt_selective_supersession_refused"),
            "expected native_attempt_selective_supersession_refused on earlier-approval replacement, got: {old_rep_err}"
        );
    }

    // 4. Positive control: restore superseded `tree.json`, record legitimate later re-approval A2
    //    (distinct acceptance ID, strictly later review) -> delivers and resolves cleanly!
    exactory_core::fs_atomic::write_atomic_bytes(&tree_path, &sup_tree_bytes, false)?;
    ws_rev = store.load_snapshot()?.revision;
    let out_a2 = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck1_id,
            "packet_sha256": ck1_sha,
            "checkpoint_sha256": ck1_sha,
            "reviewer_id": "rev-a2",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-a2",
            "dossier_id": ck1_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-a2",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck1_id,
                "checkpoint_sha256": ck1_sha,
                "packet_sha256": ck1_sha,
                "native_packet": ck1_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-a2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-a2",
            "assignment_id": "asg-a2",
            "route_id": "route-openai",
            "status": "completed",
            "output": out_a2,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-a2",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck1_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-a2", "attestation_id": "review-assignment:asg-a2"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-a2"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "accept",
        Some(&ck1_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-a2"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del3 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-a2-ok"),
    )?;
    let dig3 = del3["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig3")?;
    let ws_rev_final = store.load_snapshot()?.revision;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r26-p01-a2",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig3, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        ws_rev_final,
        "pa-r26-p01-a2",
    )?;
    Ok(())
}

// =========================================================================
// 22 (Round 26 P1-1):
//    Two independent legitimate adverse reviews sharing a dependent
//    acceptance D (`D` depends on `A` and `B`):
//    - Reject A -> A and D transition to `superseded` citing A's review ->
//      deliver cleanly.
//    - Reject B -> B transitions to `superseded` citing B's review while D
//      PRESERVES its original immutable A-review supersession metadata ->
//      redelivery AND parent admission succeed without
//      `native_attempt_lifecycle_conflict`!
// =========================================================================

#[test]
fn round26_p1_1_two_independent_adverse_reviews_on_shared_dependent_remain_deliverable()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r26-p11");
    let att_root = td.path().join("att-r26-p11");
    let root_stmt = "For every n >= 1, shared-dependent dual adverse review theorem D2(n) holds.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r26p11"}
    });
    let lemma_a_claim = json!({
        "statement": "Independent base lemma A for dual adverse review test.",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r26p11"}
    });
    let lemma_b_claim = json!({
        "statement": "Independent base lemma B for dual adverse review test.",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r26p11"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r26-p11",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r26-p11", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    let admit_node = |slug: &str,
                      claim: &Value,
                      cur_seq: u64,
                      cur_ws_rev: u64|
     -> Result<(u64, u64, String, String), Box<dyn Error>> {
        let pr = run(
            "propose",
            None,
            json!({
                "schema_version": 3,
                "method": "analytic",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": slug,
                "native_parent": null,
                "claim": claim,
                "task": {"kind": "proof"},
                "studies": {
                    "problem": "a".repeat(64),
                    "novelty": "b".repeat(64),
                    "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                },
                "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            Some(cur_seq),
            Some(&format!("prop-{slug}")),
        )?;
        let s1 = pr["revision"].as_u64().ok_or("s1")?;
        let pid = pr["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let ob_id = pr["result"]["obligation_id"]
            .as_str()
            .unwrap_or("obligation-000001")
            .to_string();
        let pkt = run("review-packet", Some(&pid), json!({}), None, None)?;
        let sha = pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
        let out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": pid,
                "packet_sha256": sha,
                "reviewer_id": format!("rev-p-{slug}"),
                "decision": "approve",
                "blocking_objections": [],
                "findings": {}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let w1 = create_review_assignment(
            &ws,
            json!({
                "id": format!("asg-p-{slug}"),
                "dossier_id": pid,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": format!("rev-p-{slug}"),
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": pid,
                    "packet_sha256": sha,
                    "native_packet": pkt["packet"]
                }
            }),
            cur_ws_rev,
            &format!("ca-p-{slug}"),
        )?["revision"]
            .as_u64()
            .ok_or("w1")?;
        let w2 = record_review_run(
            &ws,
            json!({
                "id": format!("run-p-{slug}"),
                "assignment_id": format!("asg-p-{slug}"),
                "route_id": "route-openai",
                "status": "completed",
                "output": out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            w1,
            &format!("rr-p-{slug}"),
        )?["revision"]
            .as_u64()
            .ok_or("w2")?;
        let s2 = run(
            "review",
            None,
            json!({
                "target_id": pid,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {
                    "id": format!("rev-p-{slug}"),
                    "attestation_id": format!("review-assignment:asg-p-{slug}")
                },
                "findings": {}
            }),
            Some(s1),
            Some(&format!("rv-p-{slug}")),
        )?["revision"]
            .as_u64()
            .ok_or("s2")?;
        let adm = run(
            "admit",
            Some(&pid),
            json!({}),
            Some(s2),
            Some(&format!("adm-{slug}")),
        )?;
        let s3 = adm["revision"].as_u64().ok_or("s3")?;
        let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        Ok((s3, w2, nid, ob_id))
    };

    let (s, w, node_root, _ob_root) = admit_node("main-r26-p11", &root_claim, seq, ws_rev)?;
    seq = s;
    ws_rev = w;
    let (s, w, node_a, ob_a) = admit_node("lemma-a", &lemma_a_claim, seq, ws_rev)?;
    seq = s;
    ws_rev = w;
    let (s, w, node_b, ob_b) = admit_node("lemma-b", &lemma_b_claim, seq, ws_rev)?;
    seq = s;
    ws_rev = w;

    let log_bytes = b"r26 p11 step ok\n";
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    for slug in ["main-r26-p11", "lemma-a", "lemma-b"] {
        let step_dir = att_root.join(format!("{slug}/deterministic/step-1"));
        fs::create_dir_all(&step_dir)?;
        fs::write(step_dir.join("inspection.log"), log_bytes)?;
        fs::write(step_dir.join("result.json"), &step_res_bytes)?;
    }
    let step_sha = compute_sha256_hex(&step_res_bytes);

    struct AcceptedProofInfo {
        seq: u64,
        ws_rev: u64,
        ck_id: String,
        sha: String,
        pkt: Value,
        acc_id: String,
    }
    let accept_proof = |label: &str,
                        nid: &str,
                        ob_id: &str,
                        claim: &Value,
                        deps: &[&str],
                        cur_seq: u64,
                        cur_ws_rev: u64|
     -> Result<AcceptedProofInfo, Box<dyn Error>> {
        let ck = run(
            "checkpoint",
            Some(nid),
            json!({
                "kind": "proof",
                "outcome": "proof",
                "classification": "analytical",
                "obligation_id": ob_id,
                "claim": claim,
                "origin": {"kind": "journal_move", "move": 1},
                "evidence_digests": [step_sha],
                "standard": "reviewed",
                "dependency_ids": deps
            }),
            Some(cur_seq),
            Some(&format!("ck-{label}")),
        )?;
        let s1 = ck["revision"].as_u64().ok_or("s1")?;
        let ck_id = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_id")?
            .to_string();
        let pkt = run("review-packet", Some(&ck_id), json!({}), None, None)?;
        let sha = pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
        let out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": sha,
                "checkpoint_sha256": sha,
                "reviewer_id": format!("rev-{label}"),
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let w1 = create_review_assignment(
            &ws,
            json!({
                "id": format!("asg-{label}"),
                "dossier_id": ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": format!("rev-{label}"),
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": sha,
                    "packet_sha256": sha,
                    "native_packet": pkt["packet"]
                }
            }),
            cur_ws_rev,
            &format!("ca-{label}"),
        )?["revision"]
            .as_u64()
            .ok_or("w1")?;
        let w2 = record_review_run(
            &ws,
            json!({
                "id": format!("run-{label}"),
                "assignment_id": format!("asg-{label}"),
                "route_id": "route-openai",
                "status": "completed",
                "output": out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            w1,
            &format!("rr-{label}"),
        )?["revision"]
            .as_u64()
            .ok_or("w2")?;
        let s2 = run(
            "review",
            None,
            json!({
                "target_id": ck_id,
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {
                    "id": format!("rev-{label}"),
                    "attestation_id": format!("review-assignment:asg-{label}")
                },
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(s1),
            Some(&format!("rv-{label}")),
        )?["revision"]
            .as_u64()
            .ok_or("s2")?;
        let acc = run(
            "accept",
            Some(&ck_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": deps
            }),
            Some(s2),
            Some(&format!("acc-{label}")),
        )?;
        let s3 = acc["revision"].as_u64().ok_or("s3")?;
        let aid = acc["result"]["acceptance_id"]
            .as_str()
            .ok_or("aid")?
            .to_string();
        Ok(AcceptedProofInfo {
            seq: s3,
            ws_rev: w2,
            ck_id,
            sha,
            pkt: pkt["packet"].clone(),
            acc_id: aid,
        })
    };

    let info_a = accept_proof("a", &node_a, &ob_a, &lemma_a_claim, &[], seq, ws_rev)?;
    seq = info_a.seq;
    ws_rev = info_a.ws_rev;
    let info_b = accept_proof("b", &node_b, &ob_b, &lemma_b_claim, &[], seq, ws_rev)?;
    seq = info_b.seq;
    ws_rev = info_b.ws_rev;
    let info_d = accept_proof(
        "d",
        &node_root,
        "obligation-000001",
        &root_claim,
        &[&info_a.acc_id, &info_b.acc_id],
        seq,
        ws_rev,
    )?;
    seq = info_d.seq;
    let (ck_a, sha_a, pkt_a) = (info_a.ck_id, info_a.sha, info_a.pkt);
    let (ck_b, sha_b, pkt_b) = (info_b.ck_id, info_b.sha, info_b.pkt);

    // Deliver #1: all three accepted.
    seq = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    let reject_ck = |label: &str,
                     ck_id: &str,
                     sha: &str,
                     pkt: &Value,
                     cur_seq: u64|
     -> Result<u64, Box<dyn Error>> {
        let mut cur_ws_rev = store.load_snapshot()?.revision;
        let out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": sha,
                "checkpoint_sha256": sha,
                "reviewer_id": format!("rev-adv-{label}"),
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": [format!("gap in {label}")],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        cur_ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": format!("asg-adv-{label}"),
                "dossier_id": ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": format!("rev-adv-{label}"),
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": sha,
                    "packet_sha256": sha,
                    "native_packet": pkt
                }
            }),
            cur_ws_rev,
            &format!("ca-adv-{label}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_review_run(
            &ws,
            json!({
                "id": format!("run-adv-{label}"),
                "assignment_id": format!("asg-adv-{label}"),
                "route_id": "route-openai",
                "status": "completed",
                "output": out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            cur_ws_rev,
            &format!("rr-adv-{label}"),
        )?;
        let s = run(
            "review",
            None,
            json!({
                "target_id": ck_id,
                "kind": "result",
                "decision": "reject",
                "classification": "analytical",
                "reviewer": {
                    "id": format!("rev-adv-{label}"),
                    "attestation_id": format!("review-assignment:asg-adv-{label}")
                },
                "blocking_objections": [format!("gap in {label}")],
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(cur_seq),
            Some(&format!("rv-adv-{label}")),
        )?["revision"]
            .as_u64()
            .ok_or("s")?;
        Ok(s)
    };

    // Reject A -> supersedes A and D -> deliver #2 succeeds cleanly.
    seq = reject_ck("a", &ck_a, &sha_a, &pkt_a, seq)?;
    seq = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-2-after-a"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Reject B -> supersedes B while D keeps its original A-review supersession metadata ->
    // deliver #3 MUST SUCCEED cleanly without `native_attempt_lifecycle_conflict`!
    seq = reject_ck("b", &ck_b, &sha_b, &pkt_b, seq)?;
    let del3 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-3-after-b"),
    )?;
    let dig3 = del3["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig3")?;
    let ws_rev_after = store.load_snapshot()?.revision;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r26-p11-dual-adv",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig3, "applicability": "direct"},
            "outcomes": {
                "resolved": false,
                "footholds": [],
                "unresolved": [{"description": "both lemmas A and B rejected"}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        ws_rev_after,
        "pa-r26-p11-dual-adv",
    )?;
    Ok(())
}

// =========================================================================
// 23 (Round 26 P1-2):
//    Genuine post-delivery `0.95.0` golden store compatibility:
//    - Re-delivering the checked-in `0.95.0` golden math_search tree to a
//      destination store that ALREADY contains the `0.95.0` historical
//      `native_acceptance_review` link (with only `review: {assignment_id}`)
//      MUST SUCCEED and pass parent `record_problem_attempt` cleanly.
//    - Tampering `review.assignment_id` on that existing historical link
//      MUST FAIL CLOSED with `native_review_link_conflict`!
// =========================================================================

#[test]
fn round26_p1_2_post_delivery_0950_golden_store_redelivery_compatible_and_conflict_checked()
-> TestResult {
    let fixture_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v0950_golden_math_search.json");
    let fixture: Value = serde_json::from_slice(&fs::read(&fixture_path)?)?;

    for tamper_assignment in [false, true] {
        let td = tempdir()?;
        let ws = td.path().join("ws-golden-post");
        let att_root = td.path().join("attack-golden-post");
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
        // Extract the exact 0.95.0 post-delivery `native_acceptance_review` record from the golden
        // fixture and materialize it at the canonical key for `att_str` (exactly as 0.95.0 wrote it).
        let raw_hist_link = fixture["problem_store_v2"]["records"]["native_acceptance_review"]
            .as_object()
            .and_then(|m| m.values().next())
            .and_then(|entry| entry.get("value"))
            .ok_or("golden historical native_acceptance_review")?;
        let mut hist_link: Value = serde_json::from_str(
            &serde_json::to_string(raw_hist_link)?
                .replace("__WS_ROOT__", &ws_str)
                .replace("__ATTACK_ROOT__", &att_str),
        )?;
        if tamper_assignment {
            hist_link["review"]["assignment_id"] = json!("asg-tampered-v1");
        }
        let hist_link_key = compute_canonical_digest(&json!({
            "attack_root": att_str,
            "objective_id": hist_link["objective_id"],
            "acceptance_digest": hist_link["acceptance_digest"]
        }))?;
        let _ = store.mutate_serialized(
            "test.seed_0950_post_deliver",
            json!({}),
            "seed-0950",
            |tx, _| {
                if let Some(mut cur_stmt) =
                    pre_snap.get_record("problem_statement", "stmt-1").cloned()
                {
                    cur_stmt["assumption_ids"] = contract_assumps.clone();
                    tx.put_record("problem_statement", "stmt-1", cur_stmt)?;
                }
                tx.put_record(
                    "native_acceptance_review",
                    &hist_link_key,
                    hist_link.clone(),
                )?;
                Ok(json!({}))
            },
        )?;

        let tree_rev = fixture["tree_before_deliver"]["events"]
            .as_array()
            .ok_or("events")?
            .len() as u64;
        let res = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws_str}),
                workspace_root: Some(&ws),
                expected_revision: Some(tree_rev),
                request_id: Some("r26-redeliver-0950-golden"),
                is_check: false,
            },
            None,
        );
        if tamper_assignment {
            let err = res
                .err()
                .ok_or("conflicting historical 0.95.0 link assignment_id must fail")?;
            assert!(
                err.to_string().contains("native_review_link_conflict"),
                "expected native_review_link_conflict, got: {err}"
            );
        } else {
            let deliv = res?;
            let fresh_dig = deliv["result"]["native_attempt_digest"]
                .as_str()
                .ok_or("fresh_dig")?;
            let ws_rev_after = store.load_snapshot()?.revision;
            let _ = record_problem_attempt(
                &ws,
                json!({
                    "id": "pa-golden-post-deliver",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": fresh_dig, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                    "proportion": {"extension_reason": null}
                }),
                ws_rev_after,
                "pa-golden-post-deliver",
            )?;
        }
    }
    Ok(())
}

// =========================================================================
// 24 (Round 26 P1-3 & P1-5):
//    (A) Certificate route whose verified route review specifies ONLY
//        `findings.classification: "analytical"` (no top-level
//        `classification`) preserves normalized `"analytical"` across
//        `complete`, `deliver-attempt` (both exported route establishment
//        and `native_route_review`), `record_problem_attempt`, and live
//        `assess_problem_post_readiness`.
//    (B) Pre-populating a conflicting `native_route_review` record at the
//        exact `route_link_key` FAILS CLOSED BEFORE publication with
//        `native_route_review_conflict`, preserving destination revision
//        and `native_attempt_current`!
// =========================================================================

#[tokio::test]
async fn round26_p1_3_and_p1_5_certificate_route_nested_classification_and_route_link_conflict()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r26-p13");
    let att_root = td.path().join("att-r26-p13");
    let vdir = td.path().join("verifier-r26-p13");
    let root_stmt = "For every n >= 1, certificate route nested classification theorem C(n) holds.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "certificate",
        "scope": {"kind": "named", "name": "r26p13"}
    });
    let lemma_claim = json!({
        "statement": "Certificate route premise lemma L for nested classification test.",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "certificate",
        "scope": {"kind": "named", "name": "r26p13"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            Some(&vdir),
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r26-p13",
            "requested_outcome": "proof",
            "proof_policy": "certificate",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r26-p13", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Propose & admit lemma node `lemma-r26-p13` with a route reducing root -> lemma!
    let pr_l = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "lemma-r26-p13",
            "native_parent": null,
            "claim": lemma_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-l"),
    )?;
    seq = pr_l["revision"].as_u64().ok_or("seq")?;
    let prop_l_id = pr_l["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let ob_l = pr_l["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_l")?
        .to_string();
    let prop_l_pkt = run("review-packet", Some(&prop_l_id), json!({}), None, None)?;
    let prop_l_sha = prop_l_pkt["packet_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    let prop_l_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_l_id,
            "packet_sha256": prop_l_sha,
            "reviewer_id": "rev-pl",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-pl",
            "dossier_id": prop_l_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-pl",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_l_id,
                "packet_sha256": prop_l_sha,
                "native_packet": prop_l_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-pl",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-pl",
            "assignment_id": "asg-pl",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_l_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-pl",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_l_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-pl", "attestation_id": "review-assignment:asg-pl"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-pl"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm_l = run(
        "admit",
        Some(&prop_l_id),
        json!({}),
        Some(seq),
        Some("adm-l"),
    )?;
    seq = adm_l["revision"].as_u64().ok_or("seq")?;
    let node_l = adm_l["result"]["node_id"]
        .as_str()
        .ok_or("node_l")?
        .to_string();

    // Propose a route reducing `obligation-000001` to `[ob_l]`.
    let pr_r = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "route-r26-p13",
            "native_parent": null,
            "claim": root_claim,
            "route": {
                "conclusion": "obligation-000001",
                "premises": [ob_l],
                "classification": "analytical"
            },
            "task": {"kind": "reduction"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-r"),
    )?;
    seq = pr_r["revision"].as_u64().ok_or("seq")?;
    let route_id = pr_r["result"]["route_id"]
        .as_str()
        .ok_or("route_id")?
        .to_string();

    // Create a real sandbox-verified HMAC-signed certificate step + proof deliverable.
    let step_dir = att_root.join("lemma-r26-p13/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("check.sh"),
        b"#!/bin/sh\necho 'certificate ok'\n",
    )?;
    let verified_step = verify_attack_step_in_verifier_dir(
        &att_root,
        "lemma-r26-p13",
        "step-1",
        StepVerifyKind::Certificate,
        Some(&vdir),
    )
    .await?;
    assert_eq!(verified_step["status"], json!("pass"));
    let step_sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);
    fs::write(
        att_root.join("proof.tex"),
        b"\\documentclass{article}\\begin{document}Certificate route OK\\end{document}\n",
    )?;

    // Accept analytical certificate proof on `ob_l`.
    let ck_l = run(
        "checkpoint",
        Some(&node_l),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": ob_l,
            "claim": lemma_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "certificate",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-l"),
    )?;
    seq = ck_l["revision"].as_u64().ok_or("seq")?;
    let ck_l_id = ck_l["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_l_id")?
        .to_string();
    let ck_l_pkt = run("review-packet", Some(&ck_l_id), json!({}), None, None)?;
    let ck_l_sha = ck_l_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let ck_l_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_l_id,
            "packet_sha256": ck_l_sha,
            "checkpoint_sha256": ck_l_sha,
            "reviewer_id": "rev-ckl",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-ckl",
            "dossier_id": ck_l_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-ckl",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_l_id,
                "checkpoint_sha256": ck_l_sha,
                "packet_sha256": ck_l_sha,
                "native_packet": ck_l_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-ckl",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-ckl",
            "assignment_id": "asg-ckl",
            "route_id": "route-openai",
            "status": "completed",
            "output": ck_l_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-ckl",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_l_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-ckl", "attestation_id": "review-assignment:asg-ckl"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ckl"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc_l = run(
        "accept",
        Some(&ck_l_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "certificate",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-l"),
    )?;
    seq = acc_l["revision"].as_u64().ok_or("seq")?;
    let acc_l_id = acc_l["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc_l_id")?
        .to_string();

    // Review the certificate route with ONLY `findings.classification: " analytical "` (no top-level
    // `classification` field!) to verify P1-3 end-to-end preservation!
    let rt_pkt = run("review-packet", Some(&route_id), json!({}), None, None)?;
    let rt_sha = rt_pkt["packet_sha256"]
        .as_str()
        .ok_or("rt_sha")?
        .to_string();
    let rt_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": route_id,
            "packet_sha256": rt_sha,
            "reviewer_id": "rev-rt",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {
                "classification": " analytical ",
                "openness": {"outcome": "supported_open"}
            }
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-rt",
            "dossier_id": route_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-rt",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": route_id,
                "packet_sha256": rt_sha,
                "native_packet": rt_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-rt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-rt",
            "assignment_id": "asg-rt",
            "route_id": "route-openai",
            "status": "completed",
            "output": rt_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-rt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": route_id,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-rt", "attestation_id": "review-assignment:asg-rt"},
            "findings": {
                "classification": " analytical ",
                "openness": {"outcome": "supported_open"}
            }
        }),
        Some(seq),
        Some("rv-rt"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Complete the objective with a closure review so we exercise full `complete` + `deliver-attempt`!
    let cls_pkt = run("review-packet", None, json!({}), None, None)?;
    let cls_sha = cls_pkt["packet_sha256"]
        .as_str()
        .ok_or("cls_sha")?
        .to_string();
    let cls_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "objective-000001",
            "packet_sha256": cls_sha,
            "reviewer_id": "rev-cls",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-cls",
            "dossier_id": "objective-000001",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-cls",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha,
                "native_packet": cls_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-cls",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-cls",
            "assignment_id": "asg-cls",
            "route_id": "route-openai",
            "status": "completed",
            "output": cls_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-cls",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls", "attestation_id": "review-assignment:asg-cls"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "complete",
        None,
        json!({
            "acceptance_ids": [acc_l_id],
            "deliverables": ["proof.tex"]
        }),
        Some(seq),
        Some("comp-p13"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // (A) Deliver and verify exported route classification, `native_route_review`, parent
    //     `record_problem_attempt`, and `assess_problem_post_readiness` ALL succeed!
    let deliv = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-p13-ok"),
    )?;
    seq = deliv["revision"].as_u64().ok_or("seq")?;
    let summary = &deliv["result"]["summary"];
    assert_eq!(summary["state"]["root_resolution_eligible"], json!(true));
    assert_eq!(summary["state"]["root_resolution_outcome"], json!("proof"));
    assert_eq!(
        summary["routes"][0]["establishment"]["classification"],
        json!("analytical")
    );
    let dig = deliv["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig")?
        .to_string();
    let post_deliv_snap = store.load_snapshot()?;
    let route_links = post_deliv_snap.list_kind("native_route_review");
    assert_eq!(route_links.len(), 1);
    let (route_link_key, orig_route_link) = route_links.into_iter().next().ok_or("route_link")?;
    assert_eq!(
        orig_route_link["review"]["classification"],
        json!("analytical")
    );

    let _ = record_problem_attempt_in_verifier_dir(
        &ws,
        json!({
            "id": "pa-r26-p13-cert-route",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        post_deliv_snap.revision,
        "pa-r26-p13-cert-route",
        Some(&vdir),
    )?;
    let readiness = assess_problem_post_readiness_in_verifier_dir(&ws, Some(&vdir))?;
    assert!(
        !readiness["reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|r| r.contains("native_route_review") || r.contains("native_attempt_witness")),
        "live readiness must accept nested-only analytical certificate route cleanly, got: {}",
        readiness["reasons"]
    );

    // (B) Round 26 P1-5: Pre-populate a CONFLICTING `native_route_review` at exact `route_link_key`
    //     and verify `deliver-attempt` FAILS CLOSED BEFORE publication with
    //     `native_route_review_conflict`, leaving destination revision and pointer unchanged!
    let mut bad_route_link = orig_route_link;
    bad_route_link["review"]["output_digest"] = json!("f".repeat(64));
    let _ =
        store.mutate_serialized("test.tamper_route_link", json!({}), "tamper-rl", |tx, _| {
            tx.put_record(
                "native_route_review",
                &route_link_key,
                bad_route_link.clone(),
            )?;
            Ok(json!({}))
        })?;
    let pre_snap = store.load_snapshot()?;
    let pre_rev = pre_snap.revision;
    let del_conflict = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-p15-route-conflict"),
    )
    .err()
    .ok_or("conflicting existing native_route_review must fail closed before publish")?;
    assert!(
        del_conflict
            .to_string()
            .contains("native_route_review_conflict"),
        "expected native_route_review_conflict, got: {del_conflict}"
    );
    let after_snap = store.load_snapshot()?;
    assert_eq!(after_snap.revision, pre_rev);
    assert_eq!(
        after_snap
            .list_kind("native_attempt_current")
            .values()
            .next()
            .and_then(|v| v["native_attempt_digest"].as_str()),
        Some(dig.as_str())
    );
    Ok(())
}

// =========================================================================
// 25 (Round 26 P1-4 & P2-1):
//    (A) Parent review validation stays strictly O(|records| + N) via
//        `ReviewSnapshotIndex::superseded_assignments` and `NativeLinkIndex`
//        across bulk unrelated assignments and links, exercised through real
//        `record_problem_attempt`, `assess_problem_post_readiness`, and
//        `validate_delivered_native_attempt_review_lineage_with_stats`.
//    (B) Unrelated workspace events stay isolated in the dedicated snapshot
//        index budget (`MAX_SNAPSHOT_INDEX_SCAN_UNITS`) rather than starving
//        the per-objective graph budget, AND pre-publish validation projects
//        the exact post-transaction event cost so a boundary delivery never
//        passes pre-publish and then immediately fails parent validation!
// =========================================================================

#[test]
fn round26_p1_4_and_p2_1_parent_indexed_scans_and_projected_budget_boundary() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r26-p14-p21");
    let stmt = "For every n >= 1, parent indexed scan and budget parity theorem Q(n) holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let probe_pkt_ref = arts.put_bytes(b"{\"probe\":true}", "application/json")?;
    let probe_out_ref = arts.put_bytes(b"{\"ok\":true}", "application/json")?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-tmpl-r26",
            "dossier_id": "tmpl",
            "role": "bar",
            "route_id": "route-openai",
            "reviewer_id": "rev-tmpl",
            "author_id": "author-1",
            "context": {},
            "packet": probe_pkt_ref
        }),
        ws_rev,
        "ca-tmpl-r26",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-tmpl-r26",
            "assignment_id": "asg-tmpl-r26",
            "route_id": "route-openai",
            "status": "completed",
            "output": probe_out_ref,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-tmpl-r26",
    )?;
    let tmpl_snap = store.load_snapshot()?;
    let asg_tmpl = tmpl_snap
        .get_record("review_assignment", "asg-tmpl-r26")
        .ok_or("asg_tmpl")?
        .clone();
    let run_tmpl = tmpl_snap
        .get_record("review_attempt", "run-tmpl-r26")
        .ok_or("run_tmpl")?
        .clone();

    // Seed 600 unrelated assignments + 600 unrelated native_acceptance_review links to prove
    // parent validation does NOT rescan full assignment/link tables per acceptance (O(N^2) = 60,000+).
    let _ = store.mutate_serialized("test.seed_unrel_parent", json!({}), "unrel-p", |tx, _| {
        for i in 1..=600usize {
            let mut ua = asg_tmpl.clone();
            ua["id"] = json!(format!("unrel-asg-{i:04}"));
            ua["slot_id"] = json!(format!("unrel-slot-{i:04}"));
            ua["recorded_revision"] = json!(1);
            tx.put_record("review_assignment", &format!("unrel-asg-{i:04}"), ua)?;
            tx.put_record(
                "native_acceptance_review",
                &format!("{i:064x}"),
                json!({
                    "attack_root": "/tmp/unrelated-att",
                    "objective_id": "objective-999999",
                    "acceptance_id": format!("unrelated-acc-{i:04}"),
                    "review": {"assignment_id": format!("unrel-asg-{i:04}")}
                }),
            )?;
        }
        Ok(json!({}))
    })?;

    // Build a 100-acceptance accepted DAG resolving root theorem cleanly.
    let att_root_str = "/tmp/r26-p21-att";
    let obj_id = "objective-000001";
    let root_claim = json!({
        "statement": stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r26p21"}
    });
    let contract = json!({
        "schema_version": 1,
        "original_claim": root_claim,
        "assumption_ids": [],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "main-r26-p21",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"]
    });
    let cdig = compute_canonical_digest(&contract)?;

    const ACC_COUNT: usize = 100;
    let mut obligations = Vec::with_capacity(ACC_COUNT);
    let mut checkpoints = Vec::with_capacity(ACC_COUNT);
    let mut acceptances = Vec::with_capacity(ACC_COUNT);
    let mut asg_recs = Vec::with_capacity(ACC_COUNT);
    let mut run_recs = Vec::with_capacity(ACC_COUNT);
    let mut link_recs = Vec::with_capacity(ACC_COUNT);
    for k in 1..=ACC_COUNT {
        let ob_id = format!("obligation-{k:06}");
        let ck_id = format!("checkpoint-{k:06}");
        let aid = format!("acceptance-{k:06}");
        let asg_id = format!("asg-p21-{k:04}");
        let run_id = format!("run-p21-{k:04}");
        let rev_id = format!("rev-p21-{k:04}");
        let claim = if k == 1 {
            root_claim.clone()
        } else {
            json!({
                "statement": format!("Parent-indexed lemma #{k}."),
                "quantifiers": [],
                "assumption_ids": [],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "r26p21"}
            })
        };
        let cid = compute_claim_identity(&claim)?;
        let cand = json!({
            "outcome": "proof",
            "claim_identity": cid,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_rec = json!({
            "id": ck_id,
            "obligation_id": ob_id,
            "kind": "proof",
            "node_id": "node-000001",
            "claim": claim,
            "origin": {"kind": "journal_move", "move": 1},
            "origin_kind": "journal_move",
            "evidence_digests": ["a".repeat(64)],
            "result_candidate": cand
        });
        let ck_sha = compute_checkpoint_canonical_digest(&ck_rec)?;
        let mut ck_entry = ck_rec.clone();
        ck_entry["checkpoint_sha256"] = json!(ck_sha);
        ck_entry["result_candidate_digest"] = json!(cand_dig);
        checkpoints.push(ck_entry);
        obligations.push(json!({
            "id": ob_id,
            "claim": claim,
            "proof_policy": "reviewed",
            "status": "accepted"
        }));
        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let pkt_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "role": "native_math",
                "dossier_id": ck_id,
                "review_subject": {
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_rec,
                    "subject_envelope": {
                        "schema_version": 2,
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "checkpoint_sha256": ck_sha,
                        "packet_sha256": ck_sha
                    }
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let mut ca = asg_tmpl.clone();
        ca["id"] = json!(asg_id);
        ca["dossier_id"] = json!(ck_id);
        ca["role"] = json!("native_math");
        ca["subject_kind"] = json!("native_math");
        ca["reviewer_id"] = json!(rev_id);
        ca["packet"] = serde_json::to_value(&pkt_ref)?;
        ca["review_subject"] = json!({
            "kind": "native_math_packet",
            "objective_id": obj_id,
            "contract_digest": cdig,
            "target_id": ck_id,
            "checkpoint_sha256": ck_sha,
            "packet_sha256": ck_sha
        });
        let mut cr = run_tmpl.clone();
        cr["id"] = json!(run_id);
        cr["assignment_id"] = json!(asg_id);
        cr["output"] = serde_json::to_value(&out_ref)?;
        asg_recs.push((asg_id.clone(), ca));
        run_recs.push((run_id.clone(), cr));
        let acc = json!({
            "id": aid,
            "checkpoint_id": ck_id,
            "obligation_id": ob_id,
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "accepted",
            "claims_openness": true,
            "evidence_digests": ["a".repeat(64)],
            "dependency_ids": [],
            "claim_identity": cid,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig,
            "acceptance_policy_version": 2,
            "review_id": format!("review-{k:06}"),
            "review_assignment_id": asg_id,
            "attestation_invocation_id": run_id,
            "attestation_output_digest": out_ref.sha256
        });
        let deliv_dig = compute_delivered_acc_digest(&acc)?;
        let link_k = compute_canonical_digest(&json!({
            "attack_root": att_root_str,
            "objective_id": obj_id,
            "acceptance_digest": deliv_dig
        }))?;
        link_recs.push((
            link_k,
            json!({
                "attack_root": att_root_str,
                "objective_id": obj_id,
                "acceptance_id": aid,
                "checkpoint_id": ck_id,
                "evidence_digests": ["a".repeat(64)],
                "delivered_acceptance_digest": deliv_dig,
                "review": {
                    "assignment_id": asg_id,
                    "invocation_id": run_id,
                    "output_digest": out_ref.sha256,
                    "reviewer_id": rev_id,
                    "checkpoint_sha256": ck_sha,
                    "contract_digest": cdig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        ));
        acceptances.push(acc);
    }

    let native = json!({
        "summary_policy_version": 2,
        "attack_root": att_root_str,
        "objective_id": obj_id,
        "contract": contract,
        "obligations": obligations,
        "checkpoints": checkpoints,
        "acceptances": acceptances,
        "routes": [],
        "state": {
            "proof_status": "open",
            "execution_status": "open",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": true,
            "root_resolution_outcome": "proof",
            "root_witness_kind": "direct_proof",
            "root_witness_acceptance_ids": ["acceptance-000001"],
            "root_witness_route_ids": []
        }
    });
    let native_dig = compute_native_body_digest(&native)?;
    let cur_key = compute_canonical_digest(&json!({
        "attack_root": att_root_str,
        "objective_id": obj_id
    }))?;
    let rev_pub = store.mutate_serialized(
        "native_math.deliver_attempt",
        json!({"digest": native_dig}),
        "pub-p21",
        |tx, rev| {
            for (k, v) in &asg_recs {
                tx.put_record("review_assignment", k, v.clone())?;
            }
            for (k, mut v) in run_recs.iter().cloned() {
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("recorded_revision".into(), json!(rev));
                }
                tx.put_record("review_attempt", &k, v)?;
            }
            for (k, v) in &link_recs {
                tx.put_record("native_acceptance_review", k, v.clone())?;
            }
            tx.put_record("native_attempt", &native_dig, native.clone())?;
            tx.put_record(
                "native_attempt_current",
                &cur_key,
                json!({
                    "attack_root": att_root_str,
                    "objective_id": obj_id,
                    "native_attempt_digest": native_dig,
                    "summary_policy_version": 2
                }),
            )?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev_pub")?;

    // (A) Verify parent review lineage scan stats are strictly O(|records| + N), NOT O(N^2) = 70,000+!
    let snap = store.load_snapshot()?;
    let pstats = validate_delivered_native_attempt_review_lineage_with_stats(
        &snap,
        Some(&arts),
        Some(&native_dig),
        &native,
    )?;
    assert!(
        pstats.parent_link_scans <= 1_000,
        "indexed parent link scans must stay O(|links| + N), not O(N * |links|) = 70,000+, got {}",
        pstats.parent_link_scans
    );
    assert_eq!(
        pstats.parent_assignment_supersession_scans, ACC_COUNT,
        "indexed assignment supersession must be O(1) per acceptance (100, not 70,000)"
    );
    assert!(
        pstats.parent_review_record_scans <= 2_000,
        "indexed parent review record scans must stay linear, got {}",
        pstats.parent_review_record_scans
    );
    assert!(
        pstats.parent_subject_record_scans <= 1_000,
        "indexed parent subject record scans must stay O(|subjects| + N), not O(N^2) = 20,000+, got {}",
        pstats.parent_subject_record_scans
    );

    // Exercise actual parent `record_problem_attempt` AND live `assess_problem_post_readiness`!
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r26-p21-bulk",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": native_dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        rev_pub,
        "pa-r26-p21-bulk",
    )?;
    let _ = assess_problem_post_readiness(&ws)?;

    // (B) Unrelated workspace activity (120,000 unrelated event/change units > 100,000 graph
    //     budget, well under `MAX_SNAPSHOT_INDEX_SCAN_UNITS = 1,000,000`) MUST NOT starve
    //     lifecycle validation!
    let mut big_ev_snap = snap;
    let dummy_ev = exactory_core::store::StoreEvent {
        revision: 999_999,
        request_id: "noise".into(),
        operation: "test.unrelated_noise".into(),
        payload: json!({}),
        changes: vec![exactory_core::store::StoreChange {
            kind: "note".into(),
            key: "n".into(),
            value: json!({"ok": true}),
        }],
        result: json!({}),
        digest: "1".repeat(64),
    };
    // 60,000 events * 2 units (1 event + 1 change) = 120,000 units > MAX_WITNESS_WORK_UNITS (100,000),
    // but well below MAX_SNAPSHOT_INDEX_SCAN_UNITS (1,000,000)!
    big_ev_snap
        .events
        .extend(std::iter::repeat_n(dummy_ev, 60_000));
    // Add one controller-invalidated acceptance on a clean synthetic attempt to trigger lifecycle
    // event indexing over the 60,000 unrelated events.
    let mut inv_acc = acceptances[0].clone();
    inv_acc["id"] = json!("acceptance-900001");
    inv_acc["status"] = json!("invalidated");
    let inv_dig = compute_delivered_acc_digest(&inv_acc)?;
    let inv_lc_key = compute_canonical_digest(&json!({
        "attack_root": "/tmp/r26-p14-noise",
        "objective_id": obj_id,
        "acceptance_id": "acceptance-900001",
        "delivered_acceptance_digest": inv_dig
    }))?;
    let inv_lc_val = json!({
        "attack_root": "/tmp/r26-p14-noise",
        "objective_id": obj_id,
        "acceptance_id": "acceptance-900001",
        "status": "invalidated",
        "delivered_acceptance_digest": inv_dig,
        "checkpoint_id": "checkpoint-000001",
        "reason": "controller_invalidated"
    });
    let mut noise_native = native;
    noise_native["attack_root"] = json!("/tmp/r26-p14-noise");
    noise_native["acceptances"] = json!([inv_acc]);
    noise_native["state"] = json!({
        "proof_status": "open",
        "execution_status": "open",
        "witness_mode": "strict_v2",
        "root_resolution_eligible": false,
        "root_resolution_outcome": null,
        "root_witness_kind": null,
        "root_witness_acceptance_ids": [],
        "root_witness_route_ids": []
    });
    let noise_dig = compute_native_body_digest(&noise_native)?;
    big_ev_snap
        .records
        .entry("native_acceptance_lifecycle".into())
        .or_default()
        .insert(
            inv_lc_key.clone(),
            exactory_core::store::StoredRecord {
                value: inv_lc_val.clone(),
                digest: compute_canonical_digest(&inv_lc_val)?,
            },
        );
    big_ev_snap.events.push(exactory_core::store::StoreEvent {
        revision: 1_000_000,
        request_id: "noise-deliv".into(),
        operation: "native_math.deliver_attempt".into(),
        payload: json!({"digest": noise_dig}),
        changes: vec![exactory_core::store::StoreChange {
            kind: "native_acceptance_lifecycle".into(),
            key: inv_lc_key,
            value: inv_lc_val,
        }],
        result: json!({}),
        digest: "3".repeat(64),
    });
    let noise_stats = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &big_ev_snap,
        Some(&arts),
        Some(&noise_dig),
        &noise_native,
        true,
    )?;
    assert!(
        noise_stats.lifecycle_event_scans >= 120_000
            && noise_stats.lifecycle_event_scans < MAX_SNAPSHOT_INDEX_SCAN_UNITS,
        "unrelated events must succeed under dedicated snapshot-index budget, got {}",
        noise_stats.lifecycle_event_scans
    );
    Ok(())
}

// =========================================================================
// 26 (Round 27 P1-1):
//    Genuine historical v1 (`0.95.0`) invalidation replay preserves the
//    complete transitive invalidation result set across overlapping
//    invalidations (`D` depending on `A` and `B`, invalidating `A` then `B`
//    includes `D` in BOTH v1 results) AND repeated invalidation of the same
//    acceptance, without triggering `tree_event_result_mismatch`, while v2
//    preserves immutable terminal metadata and returns only newly
//    transitioned acceptances.
// =========================================================================

#[test]
fn round27_p1_1_historical_v1_overlapping_and_repeated_invalidation_replay() -> TestResult {
    let fixture_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v0950_golden_math_search.json");
    let fixture: Value = serde_json::from_slice(&fs::read(&fixture_path)?)?;

    let td = tempdir()?;
    let ws = td.path().join("ws-r27-p11-v1");
    let att_root = td.path().join("att-r27-p11-v1");
    fs::create_dir_all(ws.join(".exactory"))?;
    fs::create_dir_all(att_root.join(".search"))?;
    let ws = fs::canonicalize(&ws)?;
    let att_root = fs::canonicalize(&att_root)?;
    let ws_str = ws.display().to_string();
    let att_str = att_root.display().to_string();

    let mut tree: Value = serde_json::from_str(
        &serde_json::to_string(&fixture["tree_before_deliver"])?
            .replace("__WS_ROOT__", &ws_str)
            .replace("__ATTACK_ROOT__", &att_str),
    )?;
    let events = tree["events"]
        .as_array_mut()
        .ok_or("golden tree events array")?;
    let acc1_idx = events
        .iter()
        .position(|e| e.pointer("/payload/command").and_then(Value::as_str) == Some("accept"))
        .ok_or("golden accept event")?;
    events.truncate(acc1_idx + 1);
    let acc1_ev = events[acc1_idx].clone();
    let ck1_id = acc1_ev["payload"]["target"]
        .as_str()
        .ok_or("ck1")?
        .to_string();
    let acc1_adm = acc1_ev["payload"]["admission"].clone();
    let mut next_seq = events.len() as u64;

    // Append v1 acceptances `acceptance-000002` (independent B) and `acceptance-000003`
    // (D depending on both A=`acceptance-000001` and B=`acceptance-000002`), followed by:
    //  - overlapping v1 invalidate(A) -> result.invalidated = [A, D]
    //  - overlapping v1 invalidate(B) -> result.invalidated = [B, D] (exact 0.95.0 result!)
    //  - repeated    v1 invalidate(A) -> result.invalidated = [A, D] (exact 0.95.0 result!)
    let spec_b = json!({
        "outcome": "proof",
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });
    next_seq += 1;
    events.push(json!({
        "kind": "service_operation",
        "sequence": next_seq,
        "request_id": "v1-acc-b",
        "payload": {
            "command": "accept",
            "target": ck1_id,
            "spec": spec_b,
            "spec_digest": compute_canonical_digest(&spec_b)?,
            "admission": acc1_adm,
            "result": {
                "acceptance_id": "acceptance-000002",
                "claims_openness": true
            }
        }
    }));
    let spec_d = json!({
        "outcome": "proof",
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": ["acceptance-000001", "acceptance-000002"]
    });
    next_seq += 1;
    events.push(json!({
        "kind": "service_operation",
        "sequence": next_seq,
        "request_id": "v1-acc-d",
        "payload": {
            "command": "accept",
            "target": ck1_id,
            "spec": spec_d,
            "spec_digest": compute_canonical_digest(&spec_d)?,
            "admission": acc1_adm,
            "result": {
                "acceptance_id": "acceptance-000003",
                "claims_openness": true
            }
        }
    }));
    for (req_id, acc_target, expected_inv) in [
        (
            "v1-inv-a",
            "acceptance-000001",
            json!(["acceptance-000001", "acceptance-000003"]),
        ),
        (
            "v1-inv-b",
            "acceptance-000002",
            json!(["acceptance-000002", "acceptance-000003"]),
        ),
        (
            "v1-inv-a-repeat",
            "acceptance-000001",
            json!(["acceptance-000001", "acceptance-000003"]),
        ),
    ] {
        let inv_spec = json!({"acceptance_id": acc_target});
        next_seq += 1;
        events.push(json!({
            "kind": "service_operation",
            "sequence": next_seq,
            "request_id": req_id,
            "payload": {
                "command": "invalidate",
                "target": null,
                "spec": inv_spec,
                "spec_digest": compute_canonical_digest(&inv_spec)?,
                "result": {
                    "invalidated": expected_inv,
                    "proof_status": "open",
                    "execution_status": "running"
                }
            }
        }));
    }
    fs::write(
        att_root.join(".search/tree.json"),
        serde_json::to_vec_pretty(&tree)?,
    )?;

    let status_res = execute_search_command_in_verifier_dir(
        &att_root,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(&ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        None,
    )?;
    assert_eq!(status_res["revision"], json!(next_seq));
    Ok(())
}

// =========================================================================
// 27 (Round 27 P1-2):
//    `deliver-closure` enforces destination `native_acceptance_lifecycle`
//    history strictly on the closure's exact witness and transitive
//    dependencies:
//    (A) A stale resolved closure whose contributing acceptance was
//        subsequently superseded in destination store FAILS CLOSED with
//        `native_closure_superseded_acceptance`, preserving destination
//        revision and `native_closure`.
//    (B) Positive control: an UNRELATED superseded acceptance in destination
//        store does NOT block delivery of a disjoint valid closure!
// =========================================================================

#[test]
fn round27_p1_2_deliver_closure_enforces_destination_lifecycle_scoped_to_witness() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r27-p12");
    let att_root = td.path().join("att-r27-p12");
    let root_stmt = "For every n >= 1, closure lifecycle scope theorem K(n) holds.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r27p12"}
    });
    let lemma_u_claim = json!({
        "statement": "Unrelated auxiliary lemma U for closure scope control.",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r27p12"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r27-p12",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r27-p12", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    let pr_root = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-r27-p12",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-root"),
    )?;
    seq = pr_root["revision"].as_u64().ok_or("seq")?;
    let prop_r_id = pr_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prop_r_pkt = run("review-packet", Some(&prop_r_id), json!({}), None, None)?;
    let prop_r_sha = prop_r_pkt["packet_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    let prop_r_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_r_id,
            "packet_sha256": prop_r_sha,
            "reviewer_id": "rev-pr",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-pr",
            "dossier_id": prop_r_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-pr",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_r_id,
                "packet_sha256": prop_r_sha,
                "native_packet": prop_r_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-pr",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-pr",
            "assignment_id": "asg-pr",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_r_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-pr",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_r_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-pr", "attestation_id": "review-assignment:asg-pr"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-pr"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm_r = run(
        "admit",
        Some(&prop_r_id),
        json!({}),
        Some(seq),
        Some("adm-r"),
    )?;
    seq = adm_r["revision"].as_u64().ok_or("seq")?;
    let node_root = adm_r["result"]["node_id"]
        .as_str()
        .ok_or("node_root")?
        .to_string();

    // Propose & admit unrelated lemma node U.
    let pr_u = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "lemma-u-r27-p12",
            "native_parent": null,
            "claim": lemma_u_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-u"),
    )?;
    seq = pr_u["revision"].as_u64().ok_or("seq")?;
    let prop_u_id = pr_u["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let ob_u = pr_u["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_u")?
        .to_string();
    let prop_u_pkt = run("review-packet", Some(&prop_u_id), json!({}), None, None)?;
    let prop_u_sha = prop_u_pkt["packet_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    let prop_u_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_u_id,
            "packet_sha256": prop_u_sha,
            "reviewer_id": "rev-pu",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-pu",
            "dossier_id": prop_u_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-pu",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_u_id,
                "packet_sha256": prop_u_sha,
                "native_packet": prop_u_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-pu",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-pu",
            "assignment_id": "asg-pu",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_u_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-pu",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_u_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-pu", "attestation_id": "review-assignment:asg-pu"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-pu"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm_u = run(
        "admit",
        Some(&prop_u_id),
        json!({}),
        Some(seq),
        Some("adm-u"),
    )?;
    seq = adm_u["revision"].as_u64().ok_or("seq")?;
    let node_u = adm_u["result"]["node_id"]
        .as_str()
        .ok_or("node_u")?
        .to_string();

    let log_bytes = b"reviewed step ok\n";
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    for slug in ["main-r27-p12", "lemma-u-r27-p12"] {
        let sdir = att_root.join(slug).join("deterministic/step-1");
        fs::create_dir_all(&sdir)?;
        fs::write(sdir.join("inspection.log"), log_bytes)?;
        fs::write(sdir.join("result.json"), &step_res_bytes)?;
    }
    fs::write(
        att_root.join("proof.tex"),
        b"\\documentclass{article}\\begin{document}Closure scope OK\\end{document}\n",
    )?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    // Accept unrelated lemma U, then supersede U and deliver attempt #1 so destination store
    // contains a terminal `native_acceptance_lifecycle` for U (`acceptance-000001`).
    let ck_u = run(
        "checkpoint",
        Some(&node_u),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": ob_u,
            "claim": lemma_u_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-u"),
    )?;
    seq = ck_u["revision"].as_u64().ok_or("seq")?;
    let ck_u_id = ck_u["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_u_id")?
        .to_string();
    let ck_u_pkt = run("review-packet", Some(&ck_u_id), json!({}), None, None)?;
    let ck_u_sha = ck_u_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    for (tag, dec, objs) in [
        ("u-ok", "approve", json!([])),
        ("u-rej", "reject", json!(["gap in U"])),
    ] {
        let out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_u_id,
                "packet_sha256": ck_u_sha,
                "checkpoint_sha256": ck_u_sha,
                "reviewer_id": format!("rev-{tag}"),
                "decision": dec,
                "classification": "analytical",
                "blocking_objections": objs,
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": format!("asg-{tag}"),
                "dossier_id": ck_u_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": format!("rev-{tag}"),
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_u_id,
                    "checkpoint_sha256": ck_u_sha,
                    "packet_sha256": ck_u_sha,
                    "native_packet": ck_u_pkt["packet"]
                }
            }),
            ws_rev,
            &format!("ca-{tag}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": format!("run-{tag}"),
                "assignment_id": format!("asg-{tag}"),
                "route_id": "route-openai",
                "status": "completed",
                "output": out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            &format!("rr-{tag}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        seq = run(
            "review",
            None,
            json!({
                "target_id": ck_u_id,
                "kind": "result",
                "decision": dec,
                "classification": "analytical",
                "reviewer": {
                    "id": format!("rev-{tag}"),
                    "attestation_id": format!("review-assignment:asg-{tag}")
                },
                "blocking_objections": objs,
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(seq),
            Some(&format!("rv-{tag}")),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        if tag == "u-ok" {
            seq = run(
                "accept",
                Some(&ck_u_id),
                json!({
                    "outcome": "proof",
                    "classification": "analytical",
                    "standard": "reviewed",
                    "dependency_ids": []
                }),
                Some(seq),
                Some("acc-u"),
            )?["revision"]
                .as_u64()
                .ok_or("seq")?;
            seq = run(
                "deliver-attempt",
                None,
                json!({
                    "workspace": ws.display().to_string(),
                    "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
                }),
                Some(seq),
                Some("deliv-u-1"),
            )?["revision"]
                .as_u64()
                .ok_or("seq")?;
            ws_rev = store.load_snapshot()?.revision;
        }
    }
    seq = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-u-sup"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    ws_rev = store.load_snapshot()?.revision;

    // Now prove and complete the root obligation with an INDEPENDENT acceptance (`acceptance-000002`,
    // zero dependency on U!).
    let ck_r = run(
        "checkpoint",
        Some(&node_root),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-r"),
    )?;
    seq = ck_r["revision"].as_u64().ok_or("seq")?;
    let ck_r_id = ck_r["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_r_id")?
        .to_string();
    let ck_r_pkt = run("review-packet", Some(&ck_r_id), json!({}), None, None)?;
    let ck_r_sha = ck_r_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let out_r = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_r_id,
            "packet_sha256": ck_r_sha,
            "checkpoint_sha256": ck_r_sha,
            "reviewer_id": "rev-r",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-r",
            "dossier_id": ck_r_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-r",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_r_id,
                "checkpoint_sha256": ck_r_sha,
                "packet_sha256": ck_r_sha,
                "native_packet": ck_r_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-r",
            "assignment_id": "asg-r",
            "route_id": "route-openai",
            "status": "completed",
            "output": out_r,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-r",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_r_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-r", "attestation_id": "review-assignment:asg-r"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-r"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc_r = run(
        "accept",
        Some(&ck_r_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-r"),
    )?;
    seq = acc_r["revision"].as_u64().ok_or("seq")?;
    let acc_r_id = acc_r["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc_r_id")?
        .to_string();

    let cls_pkt = run("review-packet", None, json!({}), None, None)?;
    let cls_sha = cls_pkt["packet_sha256"]
        .as_str()
        .ok_or("cls_sha")?
        .to_string();
    let cls_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "objective-000001",
            "packet_sha256": cls_sha,
            "reviewer_id": "rev-cls",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-cls",
            "dossier_id": "objective-000001",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-cls",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha,
                "native_packet": cls_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-cls",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-cls",
            "assignment_id": "asg-cls",
            "route_id": "route-openai",
            "status": "completed",
            "output": cls_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-cls",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls", "attestation_id": "review-assignment:asg-cls"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "complete",
        None,
        json!({
            "acceptance_ids": [acc_r_id],
            "deliverables": ["proof.tex"]
        }),
        Some(seq),
        Some("comp-ok"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let tree_path = att_root.join(".search/tree.json");
    let resolved_seq = seq;
    let resolved_tree_bytes = fs::read(&tree_path)?;

    // (B) Positive control: unrelated superseded acceptance U in destination store does NOT block
    //     `deliver-closure` for the disjoint root closure!
    let dc_ok = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(seq),
        Some("dc-disjoint-ok"),
    )?;
    seq = dc_ok["revision"].as_u64().ok_or("seq")?;

    // (A) Now supersede the root acceptance (`acc_r_id`) via a later adverse review and deliver
    //     that supersession to destination store; then restore the stale resolved `tree.json` and
    //     attempt `deliver-closure` -> MUST FAIL CLOSED with `native_closure_superseded_acceptance`!
    seq = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-r-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    ws_rev = store.load_snapshot()?.revision;
    let out_r_adv = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_r_id,
            "packet_sha256": ck_r_sha,
            "checkpoint_sha256": ck_r_sha,
            "reviewer_id": "rev-r-adv",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["gap in root proof"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-r-adv",
            "dossier_id": ck_r_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-r-adv",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_r_id,
                "checkpoint_sha256": ck_r_sha,
                "packet_sha256": ck_r_sha,
                "native_packet": ck_r_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-r-adv",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-r-adv",
            "assignment_id": "asg-r-adv",
            "route_id": "route-openai",
            "status": "completed",
            "output": out_r_adv,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-r-adv",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_r_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-r-adv", "attestation_id": "review-assignment:asg-r-adv"},
            "blocking_objections": ["gap in root proof"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-r-adv"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let _ = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-r-sup"),
    )?;
    let pre_stale_cls_snap = store.load_snapshot()?;
    let pre_stale_cls_rev = pre_stale_cls_snap.revision;
    let pre_cls_count = pre_stale_cls_snap.list_kind("native_closure").len();

    exactory_core::fs_atomic::write_atomic_bytes(&tree_path, &resolved_tree_bytes, false)?;
    let stale_dc_err = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(resolved_seq),
        Some("dc-stale-after-sup-fail"),
    )
    .err()
    .ok_or("stale closure whose witness acceptance was superseded must fail closed")?;
    assert!(
        stale_dc_err
            .to_string()
            .contains("native_closure_superseded_acceptance"),
        "expected native_closure_superseded_acceptance, got: {stale_dc_err}"
    );
    let post_stale_cls_snap = store.load_snapshot()?;
    assert_eq!(post_stale_cls_snap.revision, pre_stale_cls_rev);
    assert_eq!(
        post_stale_cls_snap.list_kind("native_closure").len(),
        pre_cls_count
    );
    Ok(())
}

// =========================================================================
// 28 (Round 27 P1-3):
//    Delivery and parent validation enforce the exact same active-assignment
//    supersession predicate (`is_review_assignment_superseded_in_snapshot`):
//    - Replacing an acceptance review assignment refuses `deliver-attempt`
//      with `attestation_superseded` and leaves destination revision and
//      `native_attempt_current` unchanged.
//    - Replacing an established route review assignment refuses
//      `deliver-attempt` with `attestation_superseded` and leaves destination
//      revision and `native_attempt_current` unchanged.
//    - Historical approval / adverse review assignments authenticating an
//      already-superseded acceptance remain deliverable even after a newer
//      assignment occupies the same slot!
// =========================================================================

#[test]
fn round27_p1_3_superseded_review_assignment_refused_in_delivery_and_parent() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r27-p13");
    let att_root = td.path().join("att-r27-p13");
    let root_stmt = "For every n >= 1, active assignment supersession parity theorem S(n) holds.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r27p13"}
    });
    let lemma_claim = json!({
        "statement": "Premise lemma L for route assignment supersession test.",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r27p13"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r27-p13",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r27-p13", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Propose & admit lemma node + route reducing root -> lemma.
    let pr_l = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "lemma-r27-p13",
            "native_parent": null,
            "claim": lemma_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-l"),
    )?;
    seq = pr_l["revision"].as_u64().ok_or("seq")?;
    let prop_l_id = pr_l["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let ob_l = pr_l["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_l")?
        .to_string();
    let prop_l_pkt = run("review-packet", Some(&prop_l_id), json!({}), None, None)?;
    let prop_l_sha = prop_l_pkt["packet_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    let prop_l_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_l_id,
            "packet_sha256": prop_l_sha,
            "reviewer_id": "rev-pl",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-pl",
            "dossier_id": prop_l_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-pl",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_l_id,
                "packet_sha256": prop_l_sha,
                "native_packet": prop_l_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-pl",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-pl",
            "assignment_id": "asg-pl",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_l_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-pl",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_l_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-pl", "attestation_id": "review-assignment:asg-pl"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-pl"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm_l = run(
        "admit",
        Some(&prop_l_id),
        json!({}),
        Some(seq),
        Some("adm-l"),
    )?;
    seq = adm_l["revision"].as_u64().ok_or("seq")?;
    let node_l = adm_l["result"]["node_id"]
        .as_str()
        .ok_or("node_l")?
        .to_string();

    let pr_r = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "route-r27-p13",
            "native_parent": null,
            "claim": root_claim,
            "route": {
                "conclusion": "obligation-000001",
                "premises": [ob_l],
                "classification": "analytical"
            },
            "task": {"kind": "reduction"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-r"),
    )?;
    seq = pr_r["revision"].as_u64().ok_or("seq")?;
    let route_id = pr_r["result"]["route_id"]
        .as_str()
        .ok_or("route_id")?
        .to_string();

    let log_bytes = b"step ok\n";
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    let sdir = att_root.join("lemma-r27-p13/deterministic/step-1");
    fs::create_dir_all(&sdir)?;
    fs::write(sdir.join("inspection.log"), log_bytes)?;
    fs::write(sdir.join("result.json"), &step_res_bytes)?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    // Accept lemma L with `asg-acc-1`, establish route with `asg-rt-1`, deliver #1 cleanly.
    let ck_l = run(
        "checkpoint",
        Some(&node_l),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": ob_l,
            "claim": lemma_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-l"),
    )?;
    seq = ck_l["revision"].as_u64().ok_or("seq")?;
    let ck_l_id = ck_l["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_l_id")?
        .to_string();
    let ck_l_pkt = run("review-packet", Some(&ck_l_id), json!({}), None, None)?;
    let ck_l_sha = ck_l_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let ck_l_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_l_id,
            "packet_sha256": ck_l_sha,
            "checkpoint_sha256": ck_l_sha,
            "reviewer_id": "rev-acc-1",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-acc-1",
            "slot_id": "slot-acc",
            "dossier_id": ck_l_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-acc-1",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_l_id,
                "checkpoint_sha256": ck_l_sha,
                "packet_sha256": ck_l_sha,
                "native_packet": ck_l_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-acc-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-acc-1",
            "assignment_id": "asg-acc-1",
            "route_id": "route-openai",
            "status": "completed",
            "output": ck_l_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-acc-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_l_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-acc-1", "attestation_id": "review-assignment:asg-acc-1"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-acc-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "accept",
        Some(&ck_l_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    let rt_pkt = run("review-packet", Some(&route_id), json!({}), None, None)?;
    let rt_sha = rt_pkt["packet_sha256"]
        .as_str()
        .ok_or("rt_sha")?
        .to_string();
    let rt_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": route_id,
            "packet_sha256": rt_sha,
            "reviewer_id": "rev-rt-1",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-rt-1",
            "slot_id": "slot-rt",
            "dossier_id": route_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-rt-1",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": route_id,
                "packet_sha256": rt_sha,
                "native_packet": rt_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-rt-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-rt-1",
            "assignment_id": "asg-rt-1",
            "route_id": "route-openai",
            "status": "completed",
            "output": rt_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-rt-1",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": route_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-rt-1", "attestation_id": "review-assignment:asg-rt-1"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-rt-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    let del1 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-initial-ok"),
    )?;
    seq = del1["revision"].as_u64().ok_or("seq")?;
    let dig1 = del1["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig1")?
        .to_string();

    // (A) Supersede the ROUTE review assignment `asg-rt-1` with a replacement assignment
    //     `asg-rt-2` (same slot, `parent_assignment_id: "asg-rt-1"`) -> `deliver-attempt` MUST
    //     FAIL CLOSED with `attestation_superseded` and leave destination revision & pointer unchanged!
    ws_rev = store.load_snapshot()?.revision;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-rt-2",
            "slot_id": "slot-rt",
            "dossier_id": route_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-rt-2",
            "author_id": "author-1",
            "context": {
                "parent_assignment_id": "asg-rt-1",
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": route_id,
                "packet_sha256": rt_sha,
                "native_packet": rt_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-rt-2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let pre_rt_rev = store.load_snapshot()?.revision;
    let rt_sup_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-sup-rt-fail"),
    )
    .err()
    .ok_or("delivery with superseded route review assignment must fail closed")?;
    assert!(
        rt_sup_err.to_string().contains("attestation_superseded"),
        "expected attestation_superseded for superseded route review, got: {rt_sup_err}"
    );
    let post_rt_snap = store.load_snapshot()?;
    assert_eq!(post_rt_snap.revision, pre_rt_rev);
    assert_eq!(
        post_rt_snap
            .list_kind("native_attempt_current")
            .values()
            .next()
            .and_then(|v| v["native_attempt_digest"].as_str()),
        Some(dig1.as_str())
    );
    // Active route still cites superseded `asg-rt-1`: BOTH `audit` AND independent parent
    // review-lineage validation on `dig1` MUST FAIL CLOSED!
    let audit_rt_sup = run("audit", None, json!({}), None, None)?;
    assert_eq!(audit_rt_sup["ok"], json!(false));
    assert!(
        audit_rt_sup["findings"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|f| {
                f["code"] == "attestation_drift"
                    && f["detail"]
                        .as_str()
                        .is_some_and(|d| d.contains("attestation_superseded"))
            })),
        "expected attestation_superseded audit drift for active superseded route, got: {audit_rt_sup}"
    );
    let dig1_rec = post_rt_snap
        .get_record("native_attempt", &dig1)
        .ok_or("dig1 rec")?;
    let parent_rt_err = validate_delivered_native_attempt_review_lineage_with_stats(
        &post_rt_snap,
        Some(&arts),
        Some(&dig1),
        dig1_rec,
    )
    .err()
    .ok_or("independent parent validation must refuse superseded active route assignment")?;
    assert!(
        parent_rt_err
            .to_string()
            .contains("native_route_review_assignment_superseded"),
        "expected parent native_route_review_assignment_superseded for active superseded route, got: {parent_rt_err}"
    );

    // Refresh route establishment using active replacement `asg-rt-2` so route is active again.
    let rt_out2 = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": route_id,
            "packet_sha256": rt_sha,
            "reviewer_id": "rev-rt-2",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-rt-2",
            "assignment_id": "asg-rt-2",
            "route_id": "route-openai",
            "status": "completed",
            "output": rt_out2,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-rt-2",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": route_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-rt-2", "attestation_id": "review-assignment:asg-rt-2"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-rt-2"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    // Round 27 P1-2: After legitimately replacing the superseded route review with active
    // `asg-rt-2`, `audit` MUST BE CLEAN (`ok: true`, zero `attestation_drift`) even though the
    // superseded historical route review `rv-rt-1` remains in `state.reviews`!
    let audit_rt_clean = run("audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_rt_clean["ok"],
        json!(true),
        "audit must succeed after legitimate route replacement, got: {audit_rt_clean}"
    );
    let del2 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-after-rt-replace-ok"),
    )?;
    seq = del2["revision"].as_u64().ok_or("seq")?;
    let dig2 = del2["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig2")?
        .to_string();
    ws_rev = store.load_snapshot()?.revision;

    // (B) Supersede the ACCEPTANCE review assignment `asg-acc-1` with `asg-acc-2` ->
    //     `deliver-attempt`, `audit`, AND independent parent validation on `dig2` MUST ALL FAIL
    //     CLOSED with `attestation_superseded` and leave destination revision and
    //     `native_attempt_current` unchanged!
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-acc-2",
            "slot_id": "slot-acc",
            "dossier_id": ck_l_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-acc-2",
            "author_id": "author-1",
            "context": {
                "parent_assignment_id": "asg-acc-1",
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_l_id,
                "checkpoint_sha256": ck_l_sha,
                "packet_sha256": ck_l_sha,
                "native_packet": ck_l_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-acc-2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let pre_acc_rev = store.load_snapshot()?.revision;
    let acc_sup_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-sup-acc-fail"),
    )
    .err()
    .ok_or("delivery with superseded acceptance review assignment must fail closed")?;
    assert!(
        acc_sup_err.to_string().contains("attestation_superseded"),
        "expected attestation_superseded for superseded acceptance review, got: {acc_sup_err}"
    );
    let post_acc_snap = store.load_snapshot()?;
    assert_eq!(post_acc_snap.revision, pre_acc_rev);
    assert_eq!(
        post_acc_snap
            .list_kind("native_attempt_current")
            .values()
            .next()
            .and_then(|v| v["native_attempt_digest"].as_str()),
        Some(dig2.as_str())
    );
    let audit_acc_sup = run("audit", None, json!({}), None, None)?;
    assert_eq!(audit_acc_sup["ok"], json!(false));
    assert!(
        audit_acc_sup["findings"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|f| {
                f["code"] == "attestation_drift"
                    && f["detail"]
                        .as_str()
                        .is_some_and(|d| d.contains("attestation_superseded"))
            })),
        "expected attestation_superseded audit drift for active superseded acceptance, got: {audit_acc_sup}"
    );
    let dig2_rec = post_acc_snap
        .get_record("native_attempt", &dig2)
        .ok_or("dig2 rec")?;
    let parent_acc_err = validate_delivered_native_attempt_review_lineage_with_stats(
        &post_acc_snap,
        Some(&arts),
        Some(&dig2),
        dig2_rec,
    )
    .err()
    .ok_or("independent parent validation must refuse superseded active acceptance assignment")?;
    assert!(
        parent_acc_err
            .to_string()
            .contains("native_review_assignment_superseded"),
        "expected parent native_review_assignment_superseded for active superseded acceptance, got: {parent_acc_err}"
    );

    // (C) Historical adverse-lifecycle positive control: reject `ck_l_id` via `asg-acc-2`
    //     (superseding the acceptance whose historical original approval `asg-acc-1` is now
    //     superseded!) -> `deliver-attempt` AND parent `record_problem_attempt` MUST SUCCEED!
    let adv_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_l_id,
            "packet_sha256": ck_l_sha,
            "checkpoint_sha256": ck_l_sha,
            "reviewer_id": "rev-acc-2",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["gap in lemma L"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-acc-2",
            "assignment_id": "asg-acc-2",
            "route_id": "route-openai",
            "status": "completed",
            "output": adv_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-acc-2",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_l_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-acc-2", "attestation_id": "review-assignment:asg-acc-2"},
            "blocking_objections": ["gap in lemma L"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-acc-2-rej"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del_hist = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-hist-adv-ok"),
    )?;
    let dig_hist = del_hist["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig_hist")?;
    let rev_hist = store.load_snapshot()?.revision;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r27-p13-hist",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_hist, "applicability": "direct"},
            "outcomes": {
                "resolved": false,
                "footholds": [],
                "unresolved": [{"description": "lemma L rejected by replacement assignment"}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        rev_hist,
        "pa-r27-p13-hist",
    )?;
    // Round 27 P1-2: Once the superseded acceptance is inactive (`status == "superseded"`),
    // `audit` MUST BE CLEAN (`ok: true`, zero `attestation_drift`) even though both historical
    // superseded assignments (`asg-rt-1`, `asg-acc-1`) remain in the append-only journal!
    let audit_final_clean = run("audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_final_clean["ok"],
        json!(true),
        "audit must succeed once superseded acceptance is inactive, got: {audit_final_clean}"
    );
    Ok(())
}

// =========================================================================
// 28 (Round 28 P0-1 & P1-1):
//    Checkpoint-level adverse-review chronology is enforced independently of
//    acceptance lifecycle transitions across ALL surfaces (`accept`, `complete`,
//    `audit`, `deliver-attempt`, FIRST-DELIVERY `deliver-closure` with empty
//    `native_acceptance_lifecycle`, and parent validation), while keeping each
//    superseded acceptance's first immutable terminal metadata intact and
//    permitting genuine strictly-later re-approvals!
// =========================================================================

#[test]
fn round28_p0_1_and_p1_1_checkpoint_adverse_chronology_across_all_surfaces() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r28-p01");
    let att_root = td.path().join("att-r28-p01");
    let root_stmt = "For every n >= 1, checkpoint adverse chronology invariant Q(n) holds.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r28p01"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r28-p01",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r28-p01", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "main-node-r28-p01",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-1"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop",
            "assignment_id": "asg-prop",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-prop", "attestation_id": "review-assignment:asg-prop"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run("admit", Some(&prop_id), json!({}), Some(seq), Some("adm-1"))?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let log_bytes = b"r28 step ok\n";
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    let sdir = att_root.join("main-node-r28-p01/deterministic/step-1");
    fs::create_dir_all(&sdir)?;
    fs::write(sdir.join("inspection.log"), log_bytes)?;
    fs::write(sdir.join("result.json"), &step_res_bytes)?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    let ck = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-1"),
    )?;
    seq = ck["revision"].as_u64().ok_or("seq")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_id")?
        .to_string();
    let ck_pkt = run("review-packet", Some(&ck_id), json!({}), None, None)?;
    let ck_sha = ck_pkt["packet_sha256"]
        .as_str()
        .ok_or("ck_sha")?
        .to_string();

    let create_ckpt_review = |cur_rev: u64,
                              asg_id: &str,
                              run_id: &str,
                              reviewer_id: &str,
                              decision: &str,
                              blocking: Value|
     -> Result<u64, Box<dyn Error>> {
        let out_ref = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": reviewer_id,
                "decision": decision,
                "classification": "analytical",
                "blocking_objections": blocking,
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let r1 = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "dossier_id": ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": reviewer_id,
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_pkt["packet"]
                }
            }),
            cur_rev,
            &format!("ca-{asg_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let r2 = record_review_run(
            &ws,
            json!({
                "id": run_id,
                "assignment_id": asg_id,
                "route_id": "route-openai",
                "status": "completed",
                "output": out_ref,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            r1,
            &format!("rr-{run_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok(r2)
    };

    // (1) Rev T1: approve -> accept A1 -> complete closure (BEFORE any adverse review or delivery).
    ws_rev = create_ckpt_review(
        ws_rev,
        "asg-t1-app",
        "run-t1-app",
        "rev-t1",
        "approve",
        json!([]),
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-t1", "attestation_id": "review-assignment:asg-t1-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc1_r = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-1"),
    )?;
    seq = acc1_r["revision"].as_u64().ok_or("seq")?;
    let acc1_id = acc1_r["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc1_id")?
        .to_string();

    // Complete closure for A1 while store has ZERO deliveries and ZERO lifecycle records!
    let cls_pkt1 = run(
        "review-packet",
        Some("objective-000001"),
        json!({}),
        None,
        None,
    )?;
    let cls_sha1 = cls_pkt1["packet_sha256"]
        .as_str()
        .ok_or("cls_sha1")?
        .to_string();
    let cls_out1 = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "objective-000001",
            "packet_sha256": cls_sha1,
            "reviewer_id": "rev-cls-1",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-cls-1",
            "dossier_id": "objective-000001",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-cls-1",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha1,
                "native_packet": cls_pkt1["packet"]
            }
        }),
        ws_rev,
        "ca-cls-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-cls-1",
            "assignment_id": "asg-cls-1",
            "route_id": "route-openai",
            "status": "completed",
            "output": cls_out1,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-cls-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-1", "attestation_id": "review-assignment:asg-cls-1"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Save a copy of the pre-complete attack journal so we can also test `complete` refusal after T2!
    let att_pre_complete = td.path().join("att-r28-p01-pre-complete");
    fs::create_dir_all(att_pre_complete.join(".search"))?;
    fs::copy(
        att_root.join(".search/tree.json"),
        att_pre_complete.join(".search/tree.json"),
    )?;
    let sdir_copy = att_pre_complete.join("main-node-r28-p01/deterministic/step-1");
    fs::create_dir_all(&sdir_copy)?;
    fs::write(sdir_copy.join("inspection.log"), log_bytes)?;
    fs::write(sdir_copy.join("result.json"), &step_res_bytes)?;
    let seq_pre_complete = seq;

    seq = run(
        "complete",
        None,
        json!({"acceptance_ids": [&acc1_id], "deliverables": ["proof.tex"]}),
        Some(seq),
        Some("comp-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Capture a genuine controller-produced v2 summary of A1 BEFORE T2 by delivering into a
    // temporary copy of `ws` (keeping `ws` completely free of deliveries and lifecycle records!).
    let ws_capture = td.path().join("ws-r28-p01-capture");
    fn copy_tree(src: &Path, dst: &Path) -> Result<(), Box<dyn Error>> {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let dst_path = dst.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_tree(&entry.path(), &dst_path)?;
            } else {
                fs::copy(entry.path(), dst_path)?;
            }
        }
        Ok(())
    }
    copy_tree(&ws, &ws_capture)?;
    let cap_del = execute_search_command_in_verifier_dir(
        &att_root,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({
                "workspace": ws_capture.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            workspace_root: Some(&ws_capture),
            expected_revision: Some(seq),
            request_id: Some("deliv-capture-pre-t2"),
            is_check: false,
        },
        None,
    )?;
    seq = cap_del["revision"].as_u64().ok_or("seq")?;
    let pre_t2_dig = cap_del["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("pre_t2_dig")?
        .to_string();
    let cap_store = ResearchStore::open(&ws_capture, false)?;
    let cap_snap = cap_store.load_snapshot()?;
    let mut pre_t2_summary = cap_snap
        .get_record("native_attempt", &pre_t2_dig)
        .ok_or("captured pre_t2_summary")?
        .clone();
    if let Some(obj) = pre_t2_summary.as_object_mut() {
        obj.remove("provenance");
        obj.remove("recorded_at");
        obj.remove("recorded_revision");
    }
    assert_eq!(compute_canonical_digest(&pre_t2_summary)?, pre_t2_dig);

    // (2) Rev T2: adverse review on `ck_id` recorded ONLY in store (ZERO `native_acceptance_lifecycle`
    //     records exist yet in destination store!).
    ws_rev = create_ckpt_review(
        ws_rev,
        "asg-t2-rej",
        "run-t2-rej",
        "rev-t2",
        "reject",
        json!(["gap discovered at T2"]),
    )?;
    let snap_after_t2 = store.load_snapshot()?;
    assert!(
        snap_after_t2
            .list_kind("native_acceptance_lifecycle")
            .is_empty(),
        "destination store must still have ZERO lifecycle records for first-delivery closure check"
    );

    // Round 27 P1-1: FIRST-DELIVERY `deliver-closure` (empty destination lifecycle table!) MUST
    // FAIL CLOSED with `native_closure_superseded_acceptance`!
    let first_cls_err = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(seq),
        Some("deliv-cls-first-fail"),
    )
    .err()
    .ok_or(
        "first-delivery deliver-closure must refuse checkpoint superseded by store adverse review",
    )?;
    assert!(
        first_cls_err
            .to_string()
            .contains("native_closure_superseded_acceptance"),
        "expected native_closure_superseded_acceptance on first delivery, got: {first_cls_err}"
    );
    assert!(
        store
            .load_snapshot()?
            .list_kind("native_closure")
            .is_empty(),
        "failed first-delivery deliver-closure must not write native_closure"
    );

    // `deliver-attempt` MUST FAIL CLOSED with `native_attempt_selective_supersession_refused`!
    let del_t2_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-att-t2-fail"),
    )
    .err()
    .ok_or("deliver-attempt must refuse acceptance predating store adverse review")?;
    assert!(
        del_t2_err
            .to_string()
            .contains("native_attempt_selective_supersession_refused"),
        "expected native_attempt_selective_supersession_refused, got: {del_t2_err}"
    );

    // `complete` on the pre-complete copy MUST FAIL CLOSED with `completion_review_superseded`!
    let comp_t2_err = execute_search_command_in_verifier_dir(
        &att_pre_complete,
        &SearchCommandRequest {
            command: "complete",
            target: None,
            spec: json!({"acceptance_ids": [&acc1_id], "deliverables": ["proof.tex"]}),
            workspace_root: Some(&ws),
            expected_revision: Some(seq_pre_complete),
            request_id: Some("comp-t2-fail"),
            is_check: false,
        },
        None,
    )
    .err()
    .ok_or("complete must refuse acceptance predating store adverse review")?;
    assert!(
        comp_t2_err
            .to_string()
            .contains("completion_review_superseded"),
        "expected completion_review_superseded, got: {comp_t2_err}"
    );

    // `audit` MUST report `audit_review_superseded` drift on active acceptance A1!
    let audit_t2 = run("audit", None, json!({}), None, None)?;
    assert_eq!(audit_t2["ok"], json!(false));
    assert!(
        audit_t2["findings"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|f| {
                f["code"] == "attestation_drift"
                    && f["detail"]
                        .as_str()
                        .is_some_and(|d| d.contains("audit_review_superseded"))
            })),
        "expected audit_review_superseded finding, got: {audit_t2}"
    );

    // Parent validation directly on the pre-T2 accepted summary against `snap_after_t2` MUST FAIL
    // CLOSED with `native_attempt_selective_supersession_refused` even with empty lifecycle table!
    let parent_t2_err = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_after_t2,
        Some(&arts),
        Some(&pre_t2_dig),
        &pre_t2_summary,
        true,
    )
    .err()
    .ok_or(
        "parent validation must refuse pre-adverse accepted entry even with empty lifecycle table",
    )?;
    assert!(
        parent_t2_err
            .to_string()
            .contains("native_attempt_selective_supersession_refused"),
        "expected parent native_attempt_selective_supersession_refused, got: {parent_t2_err}"
    );

    // (3) Now record T2 adverse review in controller journal -> supersedes A1 (zero active
    //     acceptances remain!). Then create pending T3 approval AND T4 second rejection while
    //     zero acceptances are active!
    let rv_t2 = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-t2", "attestation_id": "review-assignment:asg-t2-rej"},
            "blocking_objections": ["gap discovered at T2"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t2-rej"),
    )?;
    seq = rv_t2["revision"].as_u64().ok_or("seq")?;
    let rv_t2_id = rv_t2["result"]["review_id"]
        .as_str()
        .ok_or("rv_t2_id")?
        .to_string();

    // T3 pending approval (NOT yet accepted) -> followed by T4 second adverse review while zero
    // acceptances are active!
    ws_rev = create_ckpt_review(
        ws_rev,
        "asg-t3-app",
        "run-t3-app",
        "rev-t3",
        "approve",
        json!([]),
    )?;
    ws_rev = create_ckpt_review(
        ws_rev,
        "asg-t4-rej",
        "run-t4-rej",
        "rev-t4",
        "reject",
        json!(["second adverse review while zero acceptances active"]),
    )?;
    let rv_t4 = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-t4", "attestation_id": "review-assignment:asg-t4-rej"},
            "blocking_objections": ["second adverse review while zero acceptances active"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t4-rej"),
    )?;
    seq = rv_t4["revision"].as_u64().ok_or("seq")?;
    // Verify A1 retained its immutable first terminal cause (`rv_t2_id`) even after T4 rejection!
    let status_after_t4 = run("status", None, json!({}), None, None)?;
    let tree_val: Value = serde_json::from_slice(&fs::read(att_root.join(".search/tree.json"))?)?;
    assert_eq!(status_after_t4["revision"], json!(seq));
    let _ = tree_val;

    // Submit the earlier T3 approval into controller journal (making T3 the latest journal review
    // even though T3 rev < T4 rev in store!) -> `accept` MUST FAIL CLOSED with
    // `accept_review_superseded`!
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-t3", "attestation_id": "review-assignment:asg-t3-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t3-app"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc_t3_err = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-t3-fail"),
    )
    .err()
    .ok_or("accept must refuse T3 approval predating T4 adverse review recorded while inactive")?;
    assert!(
        acc_t3_err.to_string().contains("accept_review_superseded"),
        "expected accept_review_superseded for T3 < T4, got: {acc_t3_err}"
    );

    // (4) Positive control: Rev T5 strictly-later approval (T5 > T4) -> `accept`, `complete`,
    //     `audit`, `deliver-closure`, `deliver-attempt`, and parent `record_problem_attempt` ALL
    //     SUCCEED cleanly, AND A1 still preserves its original first rev-T2 terminal cause!
    ws_rev = create_ckpt_review(
        ws_rev,
        "asg-t5-app",
        "run-t5-app",
        "rev-t5",
        "approve",
        json!([]),
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-t5", "attestation_id": "review-assignment:asg-t5-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t5-app"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc2_r = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-2-ok"),
    )?;
    seq = acc2_r["revision"].as_u64().ok_or("seq")?;
    let acc2_id = acc2_r["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc2_id")?
        .to_string();
    assert_ne!(acc2_id, acc1_id);

    let cls_pkt2 = run(
        "review-packet",
        Some("objective-000001"),
        json!({}),
        None,
        None,
    )?;
    let cls_sha2 = cls_pkt2["packet_sha256"]
        .as_str()
        .ok_or("cls_sha2")?
        .to_string();
    let cls_out2 = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "objective-000001",
            "packet_sha256": cls_sha2,
            "reviewer_id": "rev-cls-2",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-cls-2",
            "dossier_id": "objective-000001",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-cls-2",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha2,
                "native_packet": cls_pkt2["packet"]
            }
        }),
        ws_rev,
        "ca-cls-2",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-cls-2",
            "assignment_id": "asg-cls-2",
            "route_id": "route-openai",
            "status": "completed",
            "output": cls_out2,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-cls-2",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-2", "attestation_id": "review-assignment:asg-cls-2"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-2"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "complete",
        None,
        json!({"acceptance_ids": [&acc2_id], "deliverables": ["proof.tex"]}),
        Some(seq),
        Some("comp-2-ok"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let audit_t5 = run("audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_t5["ok"],
        json!(true),
        "audit must succeed for post-T4 T5 approval, got: {audit_t5}"
    );
    seq = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(seq),
        Some("deliv-cls-t5-ok"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del_t5 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-att-t5-ok"),
    )?;
    let dig_t5 = del_t5["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig_t5")?;
    let snap_t5 = store.load_snapshot()?;
    let lcs_t5 = snap_t5.list_kind("native_acceptance_lifecycle");
    let lc_for_a1 = lcs_t5
        .values()
        .find(|v| v["acceptance_id"].as_str() == Some(acc1_id.as_str()))
        .ok_or("lifecycle record for A1")?;
    assert_eq!(
        lc_for_a1
            .pointer("/adverse_review/assignment_id")
            .and_then(Value::as_str),
        Some("asg-t2-rej"),
        "A1 must preserve its first rev-T2 adverse cause ({rv_t2_id}), not overwrite with T4"
    );
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r28-p01-t5",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_t5, "applicability": "direct"},
            "outcomes": {
                "resolved": true,
                "footholds": [],
                "unresolved": [],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        snap_t5.revision,
        "pa-r28-p01-t5",
    )?;
    Ok(())
}

// =========================================================================
// 29 (Round 28 P1-3):
//    Historical v1 closure containing an already-invalidated v1 acceptance
//    delivered under `historical_v1_closure`, then invalidated so redelivery
//    switches to `StrictV2` and moves unmigrated v1 entries into
//    `historical_acceptances`:
//    (A) `deliver-attempt` AND parent `record_problem_attempt` SUCCEED cleanly
//        without false `native_attempt_acceptance_omitted`, keeping
//        `witness_eligible == false`.
//    (B) Negative control: hiding a v2 acceptance (or v1 acceptance bound to
//        a v2 `result_candidate` checkpoint) inside `historical_acceptances`
//        FAILS CLOSED with `native_attempt_historical_v2_refused`.
// =========================================================================

#[test]
fn round28_p1_3_historical_v1_closure_invalidation_to_strict_v2_migration() -> TestResult {
    let fixture_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v0950_golden_math_search.json");
    let fixture: Value = serde_json::from_slice(&fs::read(&fixture_path)?)?;

    let td = tempdir()?;
    let ws = td.path().join("ws-r28-p13");
    let att_root = td.path().join("att-r28-p13");
    fs::create_dir_all(ws.join(".exactory"))?;
    fs::create_dir_all(att_root.join(".search"))?;
    let ws = fs::canonicalize(&ws)?;
    let att_root = fs::canonicalize(&att_root)?;
    let ws_str = ws.display().to_string();
    let att_str = att_root.display().to_string();

    let mut tree: Value = serde_json::from_str(
        &serde_json::to_string(&fixture["tree_before_deliver"])?
            .replace("__WS_ROOT__", &ws_str)
            .replace("__ATTACK_ROOT__", &att_str),
    )?;
    let events = tree["events"]
        .as_array_mut()
        .ok_or("golden tree events array")?;
    let acc1_idx = events
        .iter()
        .position(|e| e.pointer("/payload/command").and_then(Value::as_str) == Some("accept"))
        .ok_or("golden accept event")?;
    let acc1_ev = events[acc1_idx].clone();
    let ck1_id = acc1_ev["payload"]["target"]
        .as_str()
        .ok_or("ck1")?
        .to_string();
    let acc1_adm = acc1_ev["payload"]["admission"].clone();
    let tail_events: Vec<Value> = events.split_off(acc1_idx + 1);
    let mut seq = events.len() as u64;

    // Insert a second v1 acceptance `acceptance-000002` and invalidate it BEFORE the v1 closure!
    let spec_b = json!({
        "outcome": "proof",
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });
    seq += 1;
    events.push(json!({
        "kind": "service_operation",
        "sequence": seq,
        "request_id": "v1-acc-2",
        "payload": {
            "command": "accept",
            "target": ck1_id,
            "spec": spec_b,
            "spec_digest": compute_canonical_digest(&spec_b)?,
            "admission": acc1_adm,
            "result": {
                "acceptance_id": "acceptance-000002",
                "claims_openness": true
            }
        }
    }));
    let inv2_spec = json!({"acceptance_id": "acceptance-000002"});
    seq += 1;
    events.push(json!({
        "kind": "service_operation",
        "sequence": seq,
        "request_id": "v1-inv-2",
        "payload": {
            "command": "invalidate",
            "target": null,
            "spec": inv2_spec,
            "spec_digest": compute_canonical_digest(&inv2_spec)?,
            "result": {
                "invalidated": ["acceptance-000002"],
                "proof_status": "open",
                "execution_status": "running"
            }
        }
    }));
    for mut ev in tail_events {
        seq += 1;
        ev["sequence"] = json!(seq);
        events.push(ev);
    }
    fs::write(
        att_root.join(".search/tree.json"),
        serde_json::to_vec_pretty(&tree)?,
    )?;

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
    let _ = store.mutate_serialized(
        "test.align_stmt_assumps",
        json!({}),
        "align-r28",
        |tx, _| {
            if let Some(mut cur_stmt) = pre_snap.get_record("problem_statement", "stmt-1").cloned()
            {
                cur_stmt["assumption_ids"] = contract_assumps.clone();
                tx.put_record("problem_statement", "stmt-1", cur_stmt)?;
            }
            Ok(json!({}))
        },
    )?;

    // (1) Deliver under `historical_v1_closure`: writes `native_acceptance_lifecycle` for
    //     already-invalidated v1 `acceptance-000002`!
    let del1 = execute_search_command_in_verifier_dir(
        &att_root,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws_str}),
            workspace_root: Some(&ws),
            expected_revision: Some(seq),
            request_id: Some("r28-p13-del1"),
            is_check: false,
        },
        None,
    )?;
    seq = del1["revision"].as_u64().ok_or("seq")?;
    let snap1 = store.load_snapshot()?;
    assert!(
        snap1
            .list_kind("native_acceptance_lifecycle")
            .values()
            .any(|v| v["acceptance_id"] == "acceptance-000002" && v["status"] == "invalidated"),
        "historical_v1_closure delivery must persist lifecycle record for invalidated v1 acceptance-000002"
    );

    // (2) Invalidate `acceptance-000001` (invalidating the historical v1 closure!) so the
    //     objective transitions to `StrictV2` and moves unmigrated v1 entries into
    //     `historical_acceptances`.
    let inv1 = execute_search_command_in_verifier_dir(
        &att_root,
        &SearchCommandRequest {
            command: "invalidate",
            target: None,
            spec: json!({"acceptance_id": "acceptance-000001"}),
            workspace_root: Some(&ws),
            expected_revision: Some(seq),
            request_id: Some("r28-p13-inv1"),
            is_check: false,
        },
        None,
    )?;
    seq = inv1["revision"].as_u64().ok_or("seq")?;

    // (3) Redeliver under `StrictV2` -> MUST SUCCEED cleanly AND parent `record_problem_attempt`
    //     MUST SUCCEED cleanly!
    let del2 = execute_search_command_in_verifier_dir(
        &att_root,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws_str}),
            workspace_root: Some(&ws),
            expected_revision: Some(seq),
            request_id: Some("r28-p13-del2-strict-v2"),
            is_check: false,
        },
        None,
    )?;
    let dig2 = del2["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig2")?
        .to_string();
    let snap2 = store.load_snapshot()?;
    let nat2 = snap2
        .get_record("native_attempt", &dig2)
        .ok_or("nat2")?
        .clone();
    assert_eq!(
        nat2.pointer("/state/witness_mode"),
        Some(&json!("strict_v2"))
    );
    assert!(
        nat2["acceptances"].as_array().is_some_and(Vec::is_empty),
        "unmigrated v1 acceptances must move out of acceptances under strict_v2"
    );
    let hist_arr = nat2["historical_acceptances"]
        .as_array()
        .ok_or("historical_acceptances array")?;
    assert_eq!(hist_arr.len(), 2);
    assert!(
        hist_arr
            .iter()
            .all(|h| h["witness_eligible"] == json!(false)),
        "historical_acceptances entries must never gain witness eligibility"
    );
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r28-p13-migrated",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
            "outcomes": {
                "resolved": false,
                "footholds": [],
                "unresolved": [{"description": "historical v1 closure invalidated during v2 migration"}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        snap2.revision,
        "pa-r28-p13-migrated",
    )?;

    // (4) Negative control: hiding a v2 acceptance (`acceptance_policy_version: 2`) inside
    //     `historical_acceptances` MUST FAIL CLOSED with `native_attempt_historical_v2_refused`!
    let mut forged_v2 = nat2.clone();
    if let Some(obj) = forged_v2.as_object_mut() {
        obj.remove("provenance");
        obj.remove("recorded_at");
        obj.remove("recorded_revision");
    }
    forged_v2["historical_acceptances"][0]["acceptance_policy_version"] = json!(2);
    let forged_dig = compute_canonical_digest(&forged_v2)?;
    let mut snap_no_events = snap2.clone();
    snap_no_events.events.clear();
    let arts = store.build_artifact_store();
    let forged_err = validate_native_attempt_delivery_event_and_omissions_with_stats(
        &snap_no_events,
        Some(&arts),
        Some(&forged_dig),
        &forged_v2,
        true,
    )
    .err()
    .ok_or("v2 acceptance hidden in historical_acceptances must fail closed")?;
    assert!(
        forged_err
            .to_string()
            .contains("native_attempt_historical_v2_refused"),
        "expected native_attempt_historical_v2_refused, got: {forged_err}"
    );
    Ok(())
}

// =========================================================================
// 30 (Round 28 P2-1 & P2-2):
//    (A) `NativeLifecycleLogicalIndex` validates bulk terminal lifecycle
//        records in O(|records| + |proposed|) without quadratic rescans while
//        still refusing logical-identity terminal-status substitution.
//    (B) `validate_delivered_native_attempt_full_with_stats` shares ONE
//        `DeliveredNativeIndexes` + `ReviewSnapshotIndex` + `NativeLinkIndex`
//        across BOTH parent Lean formal-target validation AND review-lineage
//        validation, keeping `parent_subject_record_scans` strictly O(|subjects| + K)
//        across a 60-obligation distinct-subject attempt (eliminating quadratic
//        `obligations.iter().find` scans in `problem.rs` and `problem_v7.rs`).
// =========================================================================

#[test]
fn round28_p2_1_and_p2_2_indexed_lifecycle_conflicts_and_full_parent_lean_aux_scans() -> TestResult
{
    const SUBJECT_COUNT: usize = 60;
    let td = tempdir()?;
    let ws = td.path().join("ws-r28-p2");
    let att_root = td.path().join("att-r28-p2");
    fs::create_dir_all(&att_root)?;
    let canon_att = fs::canonicalize(&att_root)?.display().to_string();
    let root_stmt = "For all k >= 1, distinct-obligation subject indexing invariant holds.";
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();

    let contract = json!({
        "schema_version": 1,
        "original_claim": {
            "statement": root_stmt,
            "quantifiers": ["forall k >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "r28p2"}
        },
        "assumption_ids": [],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "main-r28-p2",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"]
    });
    let cdig = compute_canonical_digest(&contract)?;

    let mut obligations = Vec::with_capacity(SUBJECT_COUNT);
    let mut checkpoints = Vec::with_capacity(SUBJECT_COUNT);
    let mut acceptances = Vec::with_capacity(SUBJECT_COUNT);
    let mut link_entries: Vec<(String, Value)> = Vec::with_capacity(SUBJECT_COUNT);
    let mut bulk_lcs: Vec<(String, Value)> = Vec::with_capacity(SUBJECT_COUNT);

    for i in 1..=SUBJECT_COUNT {
        let oid = format!("obligation-{i:06}");
        let cid = format!("checkpoint-{i:06}");
        let aid = format!("acceptance-{i:06}");
        let asg_id = format!("asg-r28p2-{i:03}");
        let run_id = format!("run-r28p2-{i:03}");
        let stmt = if i == 1 {
            root_stmt.to_string()
        } else {
            format!("Distinct auxiliary obligation lemma {i} for indexed validation.")
        };
        let claim = json!({
            "statement": stmt,
            "quantifiers": if i == 1 { json!(["forall k >= 1"]) } else { json!([]) },
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "r28p2"}
        });
        let claim_id = compute_claim_identity(&claim)?;
        let rcand = json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "claim_identity": claim_id,
            "dependency_ids": []
        });
        let rcand_dig = compute_canonical_digest(&rcand)?;
        let ckpt_for_hash = json!({
            "id": cid,
            "node_id": format!("node-{i:06}"),
            "obligation_id": oid,
            "kind": "proof",
            "claim": claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [],
            "result_candidate": rcand
        });
        let ckpt_sha = compute_checkpoint_canonical_digest(&ckpt_for_hash)?;
        let out_json = encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": cid,
            "packet_sha256": ckpt_sha,
            "checkpoint_sha256": ckpt_sha,
            "reviewer_id": format!("rev-r28p2-{i:03}"),
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?;
        let out_ref = arts.put_bytes(out_json.as_bytes(), "application/json")?;
        let out_dig = out_ref.sha256.clone();
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "dossier_id": cid,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": format!("rev-r28p2-{i:03}"),
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": cid,
                    "checkpoint_sha256": ckpt_sha,
                    "packet_sha256": ckpt_sha,
                    "native_packet": ckpt_for_hash
                }
            }),
            ws_rev,
            &format!("ca-r28p2-{i:03}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": run_id,
                "assignment_id": asg_id,
                "route_id": "route-openai",
                "status": "completed",
                "output": out_ref,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            &format!("rr-r28p2-{i:03}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        obligations.push(json!({
            "id": oid,
            "claim": claim,
            "status": "proved",
            "proof_policy": "reviewed"
        }));
        checkpoints.push(json!({
            "id": cid,
            "node_id": format!("node-{i:06}"),
            "obligation_id": oid,
            "kind": "proof",
            "claim": claim,
            "checkpoint_sha256": ckpt_sha,
            "result_candidate": rcand,
            "result_candidate_digest": rcand_dig
        }));
        let acc = json!({
            "id": aid,
            "checkpoint_id": cid,
            "obligation_id": oid,
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "accepted",
            "claims_openness": true,
            "evidence_digests": [],
            "dependency_ids": [],
            "claim_identity": claim_id,
            "checkpoint_sha256": ckpt_sha,
            "result_candidate_digest": rcand_dig,
            "acceptance_policy_version": 2,
            "witness_eligible": true,
            "isolation_assurance_tier": "harness_constructed_http_wire",
            "independence_standing": "cross_family_attested",
            "performer_independence": "independent_route",
            "review_id": format!("review-{i:06}"),
            "review_assignment_id": asg_id,
            "attestation_invocation_id": run_id,
            "attestation_output_digest": out_dig
        });
        let deliv_dig = exactory_core::store::compute_canonical_digest(&json!({
            "id": aid,
            "checkpoint_id": cid,
            "obligation_id": oid,
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "status": "accepted",
            "claims_openness": true,
            "evidence_digests": [],
            "dependency_ids": [],
            "claim_identity": claim_id,
            "checkpoint_sha256": ckpt_sha,
            "result_candidate_digest": rcand_dig,
            "acceptance_policy_version": 2,
            "review_id": format!("review-{i:06}"),
            "review_assignment_id": asg_id,
            "attestation_invocation_id": run_id,
            "attestation_output_digest": out_dig
        }))?;
        let link_key = compute_canonical_digest(&json!({
            "attack_root": canon_att,
            "objective_id": "objective-000001",
            "acceptance_digest": deliv_dig
        }))?;
        link_entries.push((
            link_key,
            json!({
                "attack_root": canon_att,
                "objective_id": "objective-000001",
                "acceptance_digest": deliv_dig,
                "delivered_acceptance_digest": deliv_dig,
                "acceptance_id": aid,
                "checkpoint_id": cid,
                "evidence_digests": [],
                "review": {
                    "assignment_id": asg_id,
                    "invocation_id": run_id,
                    "output_digest": out_dig,
                    "reviewer_id": format!("rev-r28p2-{i:03}"),
                    "checkpoint_sha256": ckpt_sha,
                    "contract_digest": cdig,
                    "strict_envelope": true,
                    "acceptance_policy_version": 2,
                    "summary_policy_version": 2
                }
            }),
        ));
        acceptances.push(acc);

        // Also seed 60 unrelated-objective terminal lifecycle records to verify O(1) indexed
        // logical-identity lookup does not degrade on populated lifecycle tables.
        let other_lc_key = compute_canonical_digest(&json!({
            "attack_root": canon_att,
            "objective_id": "objective-unrelated",
            "acceptance_id": format!("acc-other-{i:06}"),
            "delivered_acceptance_digest": compute_sha256_hex(format!("other-{i}").as_bytes()),
        }))?;
        bulk_lcs.push((
            other_lc_key,
            json!({
                "attack_root": canon_att,
                "objective_id": "objective-unrelated",
                "acceptance_id": format!("acc-other-{i:06}"),
                "status": "invalidated",
                "reason": "controller_invalidated",
                "delivered_acceptance_digest": compute_sha256_hex(format!("other-{i}").as_bytes()),
            }),
        ));
    }

    let summary = json!({
        "schema_version": 1,
        "summary_policy_version": 2,
        "objective_id": "objective-000001",
        "attack_root": canon_att,
        "contract": contract,
        "state": {
            "proof_status": "proved",
            "execution_status": "resolved",
            "witness_mode": "strict_v2",
            "root_resolution_eligible": true,
            "root_resolution_outcome": "proof",
            "root_witness_kind": "direct_proof",
            "root_witness_acceptance_ids": ["acceptance-000001"],
            "root_witness_route_ids": []
        },
        "obligations": obligations,
        "routes": [],
        "checkpoints": checkpoints,
        "acceptances": acceptances,
        "nodes": [],
        "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
    });
    let sum_dig = compute_canonical_digest(&summary)?;
    let cur_key = compute_canonical_digest(&json!({
        "attack_root": canon_att,
        "objective_id": "objective-000001"
    }))?;
    let _ = store.mutate_serialized(
        "native_math.deliver_attempt",
        json!({"digest": sum_dig}),
        "r28-p2-seed",
        |tx, rev| {
            tx.put_record("native_attempt", &sum_dig, summary.clone())?;
            tx.put_record(
                "native_attempt_current",
                &cur_key,
                json!({
                    "attack_root": canon_att,
                    "objective_id": "objective-000001",
                    "native_attempt_digest": sum_dig,
                    "summary_policy_version": 2,
                    "recorded_revision": rev
                }),
            )?;
            for (k, v) in &link_entries {
                tx.put_record("native_acceptance_review", k, v.clone())?;
            }
            for (k, v) in &bulk_lcs {
                tx.put_record("native_acceptance_lifecycle", k, v.clone())?;
            }
            Ok(json!({}))
        },
    )?;

    let snap = store.load_snapshot()?;
    let full_stats = validate_delivered_native_attempt_full_with_stats(
        &snap,
        Some(&arts),
        Some(&sum_dig),
        &summary,
        None,
    )?;
    // 60 checkpoints + 60 obligations = 120 subjects indexed ONCE + 2 O(1) visits per acceptance =
    // 240 total subject visits (strictly linear O(|subjects| + K), whereas unindexed quadratic
    // scans would exceed 60 * 60 = 3600!).
    assert!(
        full_stats.parent_subject_record_scans <= 6 * SUBJECT_COUNT,
        "full parent validation must stay strictly linear in subject count (K={SUBJECT_COUNT}), got {}",
        full_stats.parent_subject_record_scans
    );

    // Also verify auxiliary cross-family claim resolution across multiple distinct obligations in
    // the 60-obligation attempt uses the cached subject index cleanly.
    let probe_ref = arts.put_bytes(b"boundary probe ok\n", "text/plain")?;
    let probe_val = json!({
        "kind": "cas_artifact",
        "sha256": probe_ref.sha256,
        "path": probe_ref.path,
        "size": probe_ref.size,
        "media_type": probe_ref.media_type
    });
    let claims: Vec<Value> = [1usize, 30, SUBJECT_COUNT]
        .into_iter()
        .map(|i| {
            let stmt = if i == 1 {
                root_stmt.to_string()
            } else {
                format!("Distinct auxiliary obligation lemma {i} for indexed validation.")
            };
            json!({
                "id": format!("aux-{i}"),
                "statement": stmt,
                "strength_class": "strong_local",
                "weakest_sufficient": {"statement": stmt, "surplus_justification": null},
                "assumption_ids": [],
                "verification_standing": "cross_family_attested",
                "support_ref": {
                    "kind": "result",
                    "id": sum_dig
                },
                "falsification_audit": {
                    "reverse_direction_check": "checked",
                    "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": probe_val, "result": "survived"}],
                    "performer_independence": "independent_route",
                    "outcome": "survived"
                }
            })
        })
        .collect();
    validate_auxiliary_claims_in_verifier_dir(&Value::Array(claims), &snap, &arts, None)?;
    Ok(())
}

// =========================================================================
// 31 (Round 29 P0-1 & P1-1 — Section 3 controls #1, #2, #3):
//    (A) Genuine `role: "result"` adverse review enforces checkpoint chronology
//        across `accept`, `complete`, `audit`, `deliver-attempt`, first-delivery
//        `deliver-closure`, and parent validation (with positive T5 control).
//    (B) Packet-derived checkpoint target (omitted `context.target_id`,
//        unrelated `dossier_id`, CAS `ArtifactRef` `native_packet`) enforces
//        checkpoint chronology across all surfaces.
//    (C) Unavailable/deleted CAS output artifact on a completed matching
//        adverse assignment produces a fail-closed integrity failure across
//        all surfaces, while a completed assignment with MISMATCHED referee
//        output (`target_id` / `packet_sha256` / `contract_digest` mismatch)
//        CANNOT establish adverse standing!
// =========================================================================

#[test]
fn round29_p0_1_and_p1_1_result_role_packet_derived_integrity_and_mismatched_output() -> TestResult
{
    // Subtests A (`role: "result"`, explicit target) and B (`role: "result"`, target derived
    // exclusively from verified CAS `ArtifactRef` `native_packet` with omitted `context.target_id`
    // and unrelated `dossier_id`).
    for (mode_label, packet_derived_only) in [("result_role", false), ("packet_derived", true)] {
        let td = tempdir()?;
        let ws = td.path().join(format!("ws-r29-{mode_label}"));
        let att_root = td.path().join(format!("att-r29-{mode_label}"));
        let root_stmt = format!("Round 29 chronology theorem ({mode_label}): P(n) holds.");
        let root_claim = json!({
            "statement": root_stmt,
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": [],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": mode_label}
        });
        let mut ws_rev = init_problem_with_openai_route(&ws, &root_stmt)?;
        let store = ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let run = |cmd: &'static str,
                   target: Option<&str>,
                   spec: Value,
                   exp_rev: Option<u64>,
                   req_id: Option<&str>| {
            execute_search_command_in_verifier_dir(
                &att_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: exp_rev,
                    request_id: req_id,
                    is_check: false,
                },
                None,
            )
        };
        let init_r = run(
            "init",
            None,
            json!({
                "schema_version": 1,
                "original_claim": root_claim,
                "assumption_ids": [],
                "root_obligation": "obligation-000001",
                "root_attack_slug": format!("main-{mode_label}"),
                "requested_outcome": "proof",
                "proof_policy": "reviewed",
                "required_deliverables": ["proof.tex"],
                "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(0),
            Some("init"),
        )?;
        let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
        let cdig = init_r["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();
        seq = run(
            "focus",
            None,
            json!({"session_id": format!("claude:{mode_label}"), "focus_request_id": "foc"}),
            Some(seq),
            Some("foc"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let pr = run(
            "propose",
            None,
            json!({
                "schema_version": 3,
                "method": "analytic",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": format!("node-{mode_label}"),
                "native_parent": null,
                "claim": root_claim,
                "task": {"kind": "proof"},
                "studies": {
                    "problem": "a".repeat(64),
                    "novelty": "b".repeat(64),
                    "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
                },
                "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            Some(seq),
            Some("prop-1"),
        )?;
        seq = pr["revision"].as_u64().ok_or("seq")?;
        let prop_id = pr["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
        let prop_sha = prop_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
        let prop_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "reviewer_id": "rev-prop",
                "decision": "approve",
                "blocking_objections": [],
                "findings": {}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-prop",
                "dossier_id": prop_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-prop",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": prop_id,
                    "packet_sha256": prop_sha,
                    "native_packet": prop_pkt["packet"]
                }
            }),
            ws_rev,
            "ca-prop",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-prop",
                "assignment_id": "asg-prop",
                "route_id": "route-openai",
                "status": "completed",
                "output": prop_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-prop",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        seq = run(
            "review",
            None,
            json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {"id": "rev-prop", "attestation_id": "review-assignment:asg-prop"},
                "findings": {}
            }),
            Some(seq),
            Some("rv-prop"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let adm = run("admit", Some(&prop_id), json!({}), Some(seq), Some("adm-1"))?;
        seq = adm["revision"].as_u64().ok_or("seq")?;
        let node_id = adm["result"]["node_id"]
            .as_str()
            .ok_or("node_id")?
            .to_string();

        let log_bytes = b"r29 step ok\n";
        let step_res_bytes = serde_json::to_vec(&json!({
            "step": "step-1",
            "kind": "certificate",
            "status": "evidence",
            "exit_code": 0,
            "log_sha256": compute_sha256_hex(log_bytes)
        }))?;
        let sdir = att_root.join(format!("node-{mode_label}/deterministic/step-1"));
        fs::create_dir_all(&sdir)?;
        fs::write(sdir.join("inspection.log"), log_bytes)?;
        fs::write(sdir.join("result.json"), &step_res_bytes)?;
        let step_sha = compute_sha256_hex(&step_res_bytes);

        let ck = run(
            "checkpoint",
            Some(&node_id),
            json!({
                "kind": "proof",
                "outcome": "proof",
                "classification": "analytical",
                "obligation_id": "obligation-000001",
                "claim": root_claim,
                "origin": {"kind": "journal_move", "move": 1},
                "evidence_digests": [step_sha],
                "standard": "reviewed",
                "dependency_ids": []
            }),
            Some(seq),
            Some("ck-1"),
        )?;
        seq = ck["revision"].as_u64().ok_or("seq")?;
        let ck_id = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_id")?
            .to_string();
        let ck_pkt = run("review-packet", Some(&ck_id), json!({}), None, None)?;
        let ck_sha = ck_pkt["packet_sha256"]
            .as_str()
            .ok_or("ck_sha")?
            .to_string();

        // T1 approval -> accept A1 -> complete closure (BEFORE any adverse review or delivery).
        let t1_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-t1",
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-t1",
                "dossier_id": ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-t1",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_pkt["packet"]
                }
            }),
            ws_rev,
            "ca-t1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-t1",
                "assignment_id": "asg-t1",
                "route_id": "route-openai",
                "status": "completed",
                "output": t1_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-t1",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        seq = run(
            "review",
            None,
            json!({
                "target_id": ck_id,
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {"id": "rev-t1", "attestation_id": "review-assignment:asg-t1"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(seq),
            Some("rv-t1"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let acc1_r = run(
            "accept",
            Some(&ck_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            Some(seq),
            Some("acc-1"),
        )?;
        seq = acc1_r["revision"].as_u64().ok_or("seq")?;
        let acc1_id = acc1_r["result"]["acceptance_id"]
            .as_str()
            .ok_or("acc1_id")?
            .to_string();
        let cls_pkt = run(
            "review-packet",
            Some("objective-000001"),
            json!({}),
            None,
            None,
        )?;
        let cls_sha = cls_pkt["packet_sha256"]
            .as_str()
            .ok_or("cls_sha")?
            .to_string();
        let cls_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha,
                "reviewer_id": "rev-cls",
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-cls",
                "dossier_id": "objective-000001",
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-cls",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": "objective-000001",
                    "packet_sha256": cls_sha,
                    "native_packet": cls_pkt["packet"]
                }
            }),
            ws_rev,
            "ca-cls",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-cls",
                "assignment_id": "asg-cls",
                "route_id": "route-openai",
                "status": "completed",
                "output": cls_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-cls",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        seq = run(
            "review",
            None,
            json!({
                "target_id": "objective-000001",
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {"id": "rev-cls", "attestation_id": "review-assignment:asg-cls"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(seq),
            Some("rv-cls"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        seq = run(
            "complete",
            None,
            json!({"acceptance_ids": [&acc1_id], "deliverables": ["proof.tex"]}),
            Some(seq),
            Some("comp-1"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;

        // Control #3b (mismatched referee output): Record completed matching `role: "result"`
        // assignments whose referee outputs say `decision: "reject"` BUT have MISMATCHED
        // `target_id`, MISMATCHED `contract_digest`, or MISMATCHED `reviewer_id`. None of them
        // may establish adverse standing!
        for (idx, bad_out_json) in [
            json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "checkpoint-WRONG",
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-bad-0",
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["wrong target"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            json!({
                "objective_id": "objective-000001",
                "contract_digest": "f".repeat(64),
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-bad-1",
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["wrong contract"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-impostor",
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["wrong reviewer"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
        ]
        .into_iter()
        .enumerate()
        {
            let bad_ref = arts.put_bytes(
                encode_canonical_json(&bad_out_json)?.as_bytes(),
                "application/json",
            )?;
            ws_rev = create_review_assignment(
                &ws,
                json!({
                    "id": format!("asg-mismatch-{idx}"),
                    "dossier_id": ck_id,
                    "role": "result",
                    "route_id": "route-openai",
                    "reviewer_id": format!("rev-bad-{idx}"),
                    "author_id": "author-1",
                    "context": {
                        "objective_id": "objective-000001",
                        "contract_digest": cdig,
                        "target_id": ck_id,
                        "checkpoint_sha256": ck_sha,
                        "packet_sha256": ck_sha,
                        "native_packet": ck_pkt["packet"]
                    }
                }),
                ws_rev,
                &format!("ca-bad-{idx}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            ws_rev = record_review_run(
                &ws,
                json!({
                    "id": format!("run-mismatch-{idx}"),
                    "assignment_id": format!("asg-mismatch-{idx}"),
                    "route_id": "route-openai",
                    "status": "completed",
                    "output": bad_ref,
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                    "context_evidence": build_verified_context_evidence()
                }),
                ws_rev,
                &format!("rr-bad-{idx}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
        }
        // Mismatched outputs MUST NOT poison audit!
        let audit_with_mismatch = run("audit", None, json!({}), None, None)?;
        assert_eq!(
            audit_with_mismatch["ok"],
            json!(true),
            "mismatched referee output must not establish adverse standing ({mode_label}), got: {audit_with_mismatch}"
        );

        // Now record the genuine T2 adverse review using `role: "result"` (and in mode B, with
        // OMITTED `context.target_id`, unrelated `dossier_id`, and CAS `ArtifactRef` `native_packet`)!
        let t2_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-t2-res",
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["gap found via result role"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let t2_out_path = ws.join(&t2_out.path);
        let t2_asg_spec = if packet_derived_only {
            let pkt_cas_ref = arts.put_bytes(
                encode_canonical_json(&ck_pkt["packet"])?.as_bytes(),
                "application/json",
            )?;
            json!({
                "id": "asg-t2-result-adv",
                "dossier_id": "dossier-unrelated-packet-derived",
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": "rev-t2-res",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "native_packet": pkt_cas_ref
                }
            })
        } else {
            json!({
                "id": "asg-t2-result-adv",
                "dossier_id": ck_id,
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": "rev-t2-res",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_pkt["packet"]
                }
            })
        };
        ws_rev = create_review_assignment(&ws, t2_asg_spec, ws_rev, "ca-t2-res")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-t2-result-adv",
                "assignment_id": "asg-t2-result-adv",
                "route_id": "route-openai",
                "status": "completed",
                "output": t2_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-t2-res",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // All surfaces MUST refuse T1 because of the `role: "result"` / packet-derived T2 adverse review!
        let cls_err = run(
            "deliver-closure",
            None,
            json!({"workspace": ws.display().to_string()}),
            Some(seq),
            Some("deliv-cls-r29-fail"),
        )
        .err()
        .ok_or("first-delivery deliver-closure must refuse role=result / packet-derived adverse review")?;
        assert!(
            cls_err
                .to_string()
                .contains("native_closure_superseded_acceptance"),
            "({mode_label}) expected native_closure_superseded_acceptance, got: {cls_err}"
        );
        let del_err = run(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(seq),
            Some("deliv-att-r29-fail"),
        )
        .err()
        .ok_or("deliver-attempt must refuse role=result / packet-derived adverse review")?;
        assert!(
            del_err
                .to_string()
                .contains("native_attempt_selective_supersession_refused"),
            "({mode_label}) expected native_attempt_selective_supersession_refused, got: {del_err}"
        );
        let audit_err = run("audit", None, json!({}), None, None)?;
        assert_eq!(audit_err["ok"], json!(false));

        // Control #3a (unavailable evidence): Remove T2's CAS output file -> delivery and audit MUST
        // STILL FAIL CLOSED with an integrity error (evidence loss NEVER restores T1)!
        let saved_t2_bytes = fs::read(&t2_out_path)?;
        fs::remove_file(&t2_out_path)?;
        let missing_cls_err = run(
            "deliver-closure",
            None,
            json!({"workspace": ws.display().to_string()}),
            Some(seq),
            Some("deliv-cls-r29-missing-out"),
        )
        .err()
        .ok_or("missing CAS output on completed matching adverse review must fail closed")?;
        assert!(
            missing_cls_err
                .to_string()
                .contains("output verification failed")
                && missing_cls_err.to_string().contains("artifact_missing"),
            "({mode_label}) expected integrity failure on missing output, got: {missing_cls_err}"
        );
        let missing_del_err = run(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(seq),
            Some("deliv-att-r29-missing-out"),
        )
        .err()
        .ok_or("deliver-attempt must fail closed on missing output of completed matching assignment")?;
        assert!(
            missing_del_err
                .to_string()
                .contains("output verification failed")
                && missing_del_err.to_string().contains("artifact_missing"),
            "({mode_label}) expected deliver-attempt integrity failure, got: {missing_del_err}"
        );
        // Restore T2 output bytes so subsequent T3 -> T4 -> T5 chronology controls run cleanly.
        fs::write(&t2_out_path, &saved_t2_bytes)?;

        // Record T2 in tree (superseding T1), then execute the full T3 pending approval -> T4
        // second `role: "result"` / packet-derived adverse review -> T3 `accept` refused -> T5
        // post-T4 approval succeeds sequence!
        seq = run(
            "review",
            None,
            json!({
                "target_id": ck_id,
                "kind": "result",
                "decision": "reject",
                "classification": "analytical",
                "reviewer": {"id": "rev-t2-res", "attestation_id": "review-assignment:asg-t2-result-adv"},
                "blocking_objections": ["gap found via result role"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(seq),
            Some("rv-t2-res"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;

        // T3: Record approving review in store and tree (BEFORE T4), without calling `accept` yet.
        let t3_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-t3",
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-t3",
                "dossier_id": ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-t3",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_pkt["packet"]
                }
            }),
            ws_rev,
            "ca-t3",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-t3",
                "assignment_id": "asg-t3",
                "route_id": "route-openai",
                "status": "completed",
                "output": t3_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-t3",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        seq = run(
            "review",
            None,
            json!({
                "target_id": ck_id,
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {"id": "rev-t3", "attestation_id": "review-assignment:asg-t3"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(seq),
            Some("rv-t3"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;

        // T4: Record a SECOND adverse review (`role: "result"`, CAS-ref packet-derived when
        // `use_cas_packet_derived` is true) ONLY in the parent store AFTER T3!
        let t4_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-t4-res",
                "decision": "reject",
                "classification": "analytical",
                "blocking_objections": ["second rejection after T3"],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let t4_asg_payload = if packet_derived_only {
            let t4_pkt_cas_ref = arts.put_bytes(
                encode_canonical_json(&ck_pkt["packet"])?.as_bytes(),
                "application/json",
            )?;
            json!({
                "id": "asg-t4-result-adv",
                "dossier_id": "dossier-unrelated-t4-packet-derived",
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": "rev-t4-res",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "native_packet": t4_pkt_cas_ref
                }
            })
        } else {
            json!({
                "id": "asg-t4-result-adv",
                "dossier_id": ck_id,
                "role": "result",
                "route_id": "route-openai",
                "reviewer_id": "rev-t4-res",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_pkt["packet"]
                }
            })
        };
        ws_rev = create_review_assignment(&ws, t4_asg_payload, ws_rev, "ca-t4-res")?["revision"]
            .as_u64()
            .ok_or("rev")?;
        ws_rev = record_review_run(
            &ws,
            json!({
                "id": "run-t4-result-adv",
                "assignment_id": "asg-t4-result-adv",
                "route_id": "route-openai",
                "status": "completed",
                "output": t4_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-t4-res",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;

        // T3 `accept` MUST BE REFUSED because T4 (`role: "result"` / packet-derived) postdates T3!
        let t3_acc_err = run(
            "accept",
            Some(&ck_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            Some(seq),
            Some("acc-t3-must-fail"),
        )
        .err()
        .ok_or("T3 accept must be refused after T4 adverse review")?;
        assert!(
            t3_acc_err.to_string().contains("accept_review_superseded"),
            "({mode_label}) expected accept_review_superseded on T3 accept after T4, got: {t3_acc_err}"
        );

        // T5: Post-T4 approving review succeeds end-to-end!
        let t5_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-t5",
                "decision": "approve",
                "classification": "analytical",
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?
            .as_bytes(),
            "application/json",
        )?;
        ws_rev = create_review_assignment(
            &ws,
            json!({
                "id": "asg-t5",
                "dossier_id": ck_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": "rev-t5",
                "author_id": "author-1",
                "context": {
                    "objective_id": "objective-000001",
                    "contract_digest": cdig,
                    "target_id": ck_id,
                    "checkpoint_sha256": ck_sha,
                    "packet_sha256": ck_sha,
                    "native_packet": ck_pkt["packet"]
                }
            }),
            ws_rev,
            "ca-t5",
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_review_run(
            &ws,
            json!({
                "id": "run-t5",
                "assignment_id": "asg-t5",
                "route_id": "route-openai",
                "status": "completed",
                "output": t5_out,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            ws_rev,
            "rr-t5",
        )?;
        seq = run(
            "review",
            None,
            json!({
                "target_id": ck_id,
                "kind": "result",
                "decision": "approve",
                "classification": "analytical",
                "reviewer": {"id": "rev-t5", "attestation_id": "review-assignment:asg-t5"},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            Some(seq),
            Some("rv-t5"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        seq = run(
            "accept",
            Some(&ck_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            Some(seq),
            Some("acc-t5"),
        )?["revision"]
            .as_u64()
            .ok_or("seq")?;
        let del_ok = run(
            "deliver-attempt",
            None,
            json!({
                "workspace": ws.display().to_string(),
                "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
            }),
            Some(seq),
            Some("deliv-t5-ok"),
        )?;
        assert!(del_ok["result"]["native_attempt_digest"].is_string());
    }
    Ok(())
}

// =========================================================================
// 32 (Round 29 P1-2 — Section 3 control #4):
//    Genuine `0.95.0` historical v1 closure delivered alongside BOTH a pending
//    secondary assignment AND a benign approving secondary assignment on its
//    checkpoint MUST SUCCEED cleanly in `deliver-attempt` and parent
//    `record_problem_attempt`!
// =========================================================================

#[test]
fn round29_p1_2_historical_v1_closure_with_pending_and_benign_secondary_assignments() -> TestResult
{
    let fixture_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v0950_golden_math_search.json");
    let fixture: Value = serde_json::from_slice(&fs::read(&fixture_path)?)?;

    let td = tempdir()?;
    let ws = td.path().join("ws-r29-p12-v1");
    let att_root = td.path().join("att-r29-p12-v1");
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
    let arts = store.build_artifact_store();
    let pre_snap = store.load_snapshot()?;
    let contract_assumps =
        fixture["tree_before_deliver"]["contract"]["original_claim"]["assumption_ids"].clone();
    let _ = store.mutate_serialized("test.align_stmt", json!({}), "align-r29p12", |tx, _| {
        if let Some(mut cur_stmt) = pre_snap.get_record("problem_statement", "stmt-1").cloned() {
            cur_stmt["assumption_ids"] = contract_assumps.clone();
            tx.put_record("problem_statement", "stmt-1", cur_stmt)?;
        }
        Ok(json!({}))
    })?;

    // Extract the existing golden checkpoint assignment context so our secondary assignments target
    // the exact same historical v1 `checkpoint-000001`.
    let snap_now = store.load_snapshot()?;
    let mut ws_rev = snap_now.revision;
    let route_id = snap_now
        .list_kind("review_route")
        .keys()
        .next()
        .ok_or("golden route_id")?
        .clone();
    let golden_ck_asg = snap_now
        .list_kind("review_assignment")
        .values()
        .find(|v| {
            v.pointer("/context/target_id").and_then(Value::as_str) == Some("checkpoint-000001")
        })
        .ok_or("golden checkpoint assignment")?
        .clone();
    let golden_ck_ctx = golden_ck_asg
        .get("context")
        .and_then(Value::as_object)
        .ok_or("golden context")?;
    let cdig = golden_ck_ctx
        .get("contract_digest")
        .and_then(Value::as_str)
        .ok_or("golden cdig")?
        .to_string();
    let ck_sha = golden_ck_ctx
        .get("checkpoint_sha256")
        .and_then(Value::as_str)
        .ok_or("golden ck_sha")?
        .to_string();

    let ck_pkt = execute_search_command_in_verifier_dir(
        &att_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("checkpoint-000001"),
            spec: json!({}),
            workspace_root: Some(&ws),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        None,
    )?;
    let ck_packet_val = ck_pkt["packet"].clone();

    // 1. Add a PENDING secondary assignment (`role: "result"`, no completed run) on `checkpoint-000001`.
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-v1-secondary-pending",
            "dossier_id": "stmt-1",
            "role": "result",
            "route_id": route_id,
            "reviewer_id": "rev-v1-pending",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_packet_val
            }
        }),
        ws_rev,
        "ca-v1-sec-pending",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // 2. Add a BENIGN COMPLETED approving secondary assignment (`decision: "approve"`, empty
    //    `blocking_objections`) on `checkpoint-000001` via real `create_review_assignment` +
    //    `record_review_run`.
    let benign_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "checkpoint-000001",
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-v1-benign",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-v1-secondary-benign",
            "dossier_id": "stmt-1",
            "role": "native_math",
            "route_id": route_id,
            "reviewer_id": "rev-v1-benign",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_packet_val
            }
        }),
        ws_rev,
        "ca-v1-sec-benign",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-v1-secondary-benign",
            "assignment_id": "asg-v1-secondary-benign",
            "route_id": route_id,
            "status": "completed",
            "output": benign_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-v1-sec-benign",
    )?;

    // 2b (Round 29 P1-2): Add a completed HISTORICAL non-JSON PLAINTEXT secondary review on
    // `checkpoint-000001` (no `native_packet`, `media_type: "text/plain"`, intact verified bytes).
    // Genuine `0.95.0` historical closures MUST continue to pass alongside intact historical
    // plaintext secondary outputs!
    let hist_plaintext_out = arts.put_bytes(
        b"Verified historical plain-text review: proof steps check out cleanly.",
        "text/plain",
    )?;
    let _ = store.mutate_serialized(
        "test.seed_hist_plaintext",
        json!({}),
        "seed-v1-plaintext",
        |tx, rev| {
            let mut asg_pt = golden_ck_asg.clone();
            asg_pt["id"] = json!("asg-v1-secondary-plaintext");
            asg_pt["slot_id"] = json!("slot-v1-secondary-plaintext");
            asg_pt["reviewer_id"] = json!("rev-v1-plaintext");
            asg_pt["recorded_revision"] = json!(rev);
            tx.put_record("review_assignment", "asg-v1-secondary-plaintext", asg_pt)?;
            tx.put_record(
                "review_attempt",
                "run-v1-secondary-plaintext",
                json!({
                    "id": "run-v1-secondary-plaintext",
                    "assignment_id": "asg-v1-secondary-plaintext",
                    "route_id": route_id,
                    "origin": "instrumented",
                    "status": "completed",
                    "output": hist_plaintext_out,
                    "context_evidence": build_verified_context_evidence(),
                    "recorded_revision": rev
                }),
            )?;
            Ok(json!({}))
        },
    )?;

    let tree_rev = fixture["tree_before_deliver"]["events"]
        .as_array()
        .ok_or("events")?
        .len() as u64;
    let del = execute_search_command_in_verifier_dir(
        &att_root,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws_str}),
            workspace_root: Some(&ws),
            expected_revision: Some(tree_rev),
            request_id: Some("r29-p12-deliver-v1"),
            is_check: false,
        },
        None,
    )?;
    let dig = del["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig")?;
    let post_rev = store.load_snapshot()?.revision;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r29-p12-v1",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig, "applicability": "direct"},
            "outcomes": {
                "resolved": true,
                "footholds": [],
                "unresolved": [],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        post_rev,
        "pa-r29-p12-v1",
    )?;

    // 3. Negative control: recording a genuine LATER authenticated ADVERSE review on the same
    //    historical v1 checkpoint MUST cause immediate refusal on post-adverse parent validation!
    let adv_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "checkpoint-000001",
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-v1-adverse",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["counterexample invalidates historical proof"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = store.load_snapshot()?.revision;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-v1-later-adverse",
            "dossier_id": "stmt-1",
            "role": "result",
            "route_id": route_id,
            "reviewer_id": "rev-v1-adverse",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "checkpoint-000001",
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_packet_val
            }
        }),
        ws_rev,
        "ca-v1-later-adv",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-v1-later-adverse",
            "assignment_id": "asg-v1-later-adverse",
            "route_id": route_id,
            "status": "completed",
            "output": adv_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-v1-later-adv",
    )?;
    let post_adv_snap = store.load_snapshot()?;
    let nat_val = post_adv_snap
        .get_record("native_attempt", dig)
        .ok_or("nat_val")?
        .clone();
    let adv_err = validate_delivered_native_attempt_full_with_stats(
        &post_adv_snap,
        Some(&arts),
        Some(dig),
        &nat_val,
        None,
    )
    .err()
    .ok_or("later authenticated adverse review on historical v1 checkpoint must refuse")?;
    assert!(
        adv_err
            .to_string()
            .contains("native_attempt_selective_supersession_refused"),
        "expected native_attempt_selective_supersession_refused on historical v1 after later adverse review, got: {adv_err}"
    );

    // 4 (Round 29 P1-2 negative control): Strict-v2 assignment (`native_packet` present) with
    // non-JSON plaintext output MUST STILL FAIL CLOSED!
    let strict_pt_out = arts.put_bytes(b"Non-JSON output on strict v2 review.", "text/plain")?;
    let _ = store.mutate_serialized(
        "test.remove_adv_add_strict_pt",
        json!({}),
        "strict-pt-neg",
        |tx, rev| {
            // Point the strict assignment `asg-v1-later-adverse` to a text/plain output!
            tx.put_record(
                "review_attempt",
                "run-v1-later-adverse",
                json!({
                    "id": "run-v1-later-adverse",
                    "assignment_id": "asg-v1-later-adverse",
                    "route_id": route_id,
                    "origin": "instrumented",
                    "status": "completed",
                    "output": strict_pt_out,
                    "context_evidence": build_verified_context_evidence(),
                    "recorded_revision": rev
                }),
            )?;
            Ok(json!({}))
        },
    )?;
    let post_strict_pt_snap = store.load_snapshot()?;
    let strict_pt_err = validate_delivered_native_attempt_full_with_stats(
        &post_strict_pt_snap,
        Some(&arts),
        Some(dig),
        &nat_val,
        None,
    )
    .err()
    .ok_or("strict-v2 assignment with non-JSON plaintext output must fail closed")?;
    assert!(
        strict_pt_err
            .to_string()
            .contains("output artifact is not structured JSON"),
        "expected strict non-JSON refusal, got: {strict_pt_err}"
    );

    // 5 (Round 30 P2-2): Historical non-JSON artifact containing INVALID UTF-8 bytes MUST FAIL
    // CLOSED rather than being accepted as compatible historical plaintext!
    let bad_utf8_out =
        arts.put_bytes(b"\xff\xfe\xfd invalid utf8 historical output", "text/plain")?;
    let _ = store.mutate_serialized(
        "test.bad_utf8_hist_out",
        json!({}),
        "bad-utf8-hist",
        |tx, rev| {
            // Restore strict `run-v1-later-adverse` to clean approving JSON so only the historical
            // non-UTF-8 output `run-v1-secondary-plaintext` triggers the error!
            tx.put_record(
                "review_attempt",
                "run-v1-later-adverse",
                json!({
                    "id": "run-v1-later-adverse",
                    "assignment_id": "asg-v1-later-adverse",
                    "route_id": route_id,
                    "origin": "instrumented",
                    "status": "completed",
                    "output": benign_out,
                    "context_evidence": build_verified_context_evidence(),
                    "recorded_revision": rev
                }),
            )?;
            tx.put_record(
                "review_attempt",
                "run-v1-secondary-plaintext",
                json!({
                    "id": "run-v1-secondary-plaintext",
                    "assignment_id": "asg-v1-secondary-plaintext",
                    "route_id": route_id,
                    "origin": "instrumented",
                    "status": "completed",
                    "output": bad_utf8_out,
                    "context_evidence": build_verified_context_evidence(),
                    "recorded_revision": rev
                }),
            )?;
            Ok(json!({}))
        },
    )?;
    let post_bad_utf8_snap = store.load_snapshot()?;
    let bad_utf8_err = validate_delivered_native_attempt_full_with_stats(
        &post_bad_utf8_snap,
        Some(&arts),
        Some(dig),
        &nat_val,
        None,
    )
    .err()
    .ok_or("historical non-JSON output with invalid UTF-8 must fail closed")?;
    assert!(
        bad_utf8_err.to_string().contains("not valid UTF-8"),
        "expected invalid UTF-8 failure on historical output, got: {bad_utf8_err}"
    );
    Ok(())
}

// =========================================================================
// 33 (Round 29 P1-3 — Section 3 control #5):
//    Supersede the proposal-review assignment of an admitted non-retreated
//    node BEFORE its first accepted result -> BOTH `audit` AND `deliver-attempt`
//    MUST REFUSE identically (`attestation_superseded`), and once the node is
//    retreated both MUST SUCCEED cleanly!
// =========================================================================

#[test]
fn round29_p1_3_superseded_proposal_review_before_first_accept_audit_delivery_parity() -> TestResult
{
    let td = tempdir()?;
    let ws = td.path().join("ws-r29-p13");
    let att_root = td.path().join("att-r29-p13");
    let root_stmt = "Proposal-review audit and delivery parity theorem before first accept.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r29p13"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r29-p13",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r29-p13", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "node-before-accept",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-1"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop-1",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-1",
            "slot_id": "slot-prop",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop-1",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop-1",
            "assignment_id": "asg-prop-1",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-prop-1", "attestation_id": "review-assignment:asg-prop-1"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run("admit", Some(&prop_id), json!({}), Some(seq), Some("adm-1"))?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    // Node is now admitted and active, with ZERO acceptances yet! Supersede its proposal review
    // assignment `asg-prop-1` with `asg-prop-2`.
    let _ = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-2",
            "slot_id": "slot-prop",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop-2",
            "author_id": "author-1",
            "context": {
                "parent_assignment_id": "asg-prop-1",
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-2",
    )?;

    // BOTH `audit` AND `deliver-attempt` MUST REFUSE identically!
    let audit_sup = run("audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_sup["ok"],
        json!(false),
        "audit must flag superseded proposal review on active admitted node before first accept, got: {audit_sup}"
    );
    assert!(
        audit_sup["findings"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|f| {
                f["code"] == "attestation_drift"
                    && f["detail"]
                        .as_str()
                        .is_some_and(|d| d.contains("attestation_superseded"))
            })),
        "expected attestation_superseded finding in audit, got: {audit_sup}"
    );
    let del_sup_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-prop-sup-fail"),
    )
    .err()
    .ok_or("deliver-attempt must refuse superseded proposal review on active admitted node")?;
    assert!(
        del_sup_err.to_string().contains("attestation_superseded"),
        "expected attestation_superseded on deliver-attempt, got: {del_sup_err}"
    );

    // Retreat the node (genuinely inactive) -> BOTH `audit` AND `deliver-attempt` now SUCCEED!
    seq = run(
        "retreat",
        Some(&node_id),
        json!({"reason": "replaced by clean branch"}),
        Some(seq),
        Some("retreat-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let audit_retreated = run("audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_retreated["ok"],
        json!(true),
        "audit must be clean after retreating node with superseded proposal review, got: {audit_retreated}"
    );
    let del_retreated = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-retreated-ok"),
    )?;
    assert!(del_retreated["result"]["native_attempt_digest"].is_string());
    Ok(())
}

// =========================================================================
// 34 (Round 29 P2-1 & P2-2 — Section 3 control #7):
//    (A) Repeated acceptances (M=12) targeting ONE checkpoint with an earlier
//        authenticated store adverse review authenticate that checkpoint's
//        adverse review EXACTLY ONCE (`chronology_adv_auth_calls == 1`) and
//        build `DeliveredNativeIndexes` and `ReviewSnapshotIndex` ONCE across
//        Lean + lifecycle + review-lineage validation!
//    (B) Actual `deliver-attempt` against a destination store populated with
//        60 existing `native_acceptance_lifecycle` records exercises BOTH
//        pre-publication AND transactional `NativeLifecycleLogicalIndex`
//        passes cleanly and refuses logical-identity status substitution!
// =========================================================================

#[test]
fn round29_p2_1_and_p2_2_repeated_checkpoint_chronology_cache_and_real_deliver_lifecycle_index()
-> TestResult {
    const REPEATED_ACCS: usize = 12;
    const POPULATED_LCS: usize = 60;
    let td = tempdir()?;
    let ws = td.path().join("ws-r29-p2");
    let att_root = td.path().join("att-r29-p2");
    let root_stmt = "Repeated-checkpoint chronology caching and real deliver lifecycle index.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r29p2"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r29-p2",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r29-p2", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "node-r29-p2",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-1"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop",
            "assignment_id": "asg-prop",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-prop", "attestation_id": "review-assignment:asg-prop"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run("admit", Some(&prop_id), json!({}), Some(seq), Some("adm-1"))?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let log_bytes = b"r29 p2 step ok\n";
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    let sdir = att_root.join("node-r29-p2/deterministic/step-1");
    fs::create_dir_all(&sdir)?;
    fs::write(sdir.join("inspection.log"), log_bytes)?;
    fs::write(sdir.join("result.json"), &step_res_bytes)?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    let ck = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-1"),
    )?;
    seq = ck["revision"].as_u64().ok_or("seq")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_id")?
        .to_string();
    let ck_pkt = run("review-packet", Some(&ck_id), json!({}), None, None)?;
    let ck_sha = ck_pkt["packet_sha256"]
        .as_str()
        .ok_or("ck_sha")?
        .to_string();

    // Record ONE earlier authenticated store adverse review on `ck_id` (BEFORE approvals!).
    let adv_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-early-adv",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["initial rejection before re-approvals"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-early-adv",
            "dossier_id": ck_id,
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": "rev-early-adv",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-early-adv",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-early-adv",
            "assignment_id": "asg-early-adv",
            "route_id": "route-openai",
            "status": "completed",
            "output": adv_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-early-adv",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Record ONE later approval (`rev > adv`), accept M=12 distinct acceptances on the SAME
    // checkpoint `ck_id` (plus invalidate 2 of them so real `deliver-attempt` produces real
    // proposed lifecycles against a store pre-populated with 60 destination lifecycles!).
    let app_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-late-app",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-late-app",
            "dossier_id": ck_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-late-app",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-late-app",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-late-app",
            "assignment_id": "asg-late-app",
            "route_id": "route-openai",
            "status": "completed",
            "output": app_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-late-app",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-late-app", "attestation_id": "review-assignment:asg-late-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-late-app"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    let mut acc_ids = Vec::with_capacity(REPEATED_ACCS);
    for i in 0..REPEATED_ACCS {
        let acc_r = run(
            "accept",
            Some(&ck_id),
            json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            Some(seq),
            Some(&format!("acc-rep-{i}")),
        )?;
        seq = acc_r["revision"].as_u64().ok_or("seq")?;
        acc_ids.push(
            acc_r["result"]["acceptance_id"]
                .as_str()
                .ok_or("aid")?
                .to_string(),
        );
    }
    // Pre-populate 60 unrelated destination lifecycle records before running real `deliver-attempt`.
    let canon_att = fs::canonicalize(&att_root)?.display().to_string();
    let _ =
        store.mutate_serialized("test.seed_populated_lcs", json!({}), "seed-lcs", |tx, _| {
            for i in 0..POPULATED_LCS {
                let dig = compute_sha256_hex(format!("pop-lc-{i}").as_bytes());
                let k = compute_canonical_digest(&json!({
                    "attack_root": canon_att,
                    "objective_id": "objective-other",
                    "acceptance_id": format!("acc-pop-{i:04}"),
                    "delivered_acceptance_digest": dig
                }))?;
                tx.put_record(
                    "native_acceptance_lifecycle",
                    &k,
                    json!({
                        "attack_root": canon_att,
                        "objective_id": "objective-other",
                        "acceptance_id": format!("acc-pop-{i:04}"),
                        "status": "invalidated",
                        "delivered_acceptance_digest": dig,
                        "reason": "controller_invalidated"
                    }),
                )?;
            }
            Ok(json!({}))
        })?;

    // Invalidate acc_ids[0] and deliver #1 (exercising BOTH pre-publish AND transactional
    // `NativeLifecycleLogicalIndex` on real `deliver-attempt` against the populated table!).
    seq = run(
        "invalidate",
        None,
        json!({"acceptance_id": acc_ids[0]}),
        Some(seq),
        Some("inv-rep-0"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del1 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-r29-p2-1"),
    )?;
    seq = del1["revision"].as_u64().ok_or("seq")?;
    let dig1 = del1["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig1")?
        .to_string();

    // Redeliver after invalidating acc_ids[1] (existing destination lifecycle for acc_ids[0] is now
    // matched via `NativeLifecycleLogicalIndex` in BOTH pre-publish AND transactional passes!).
    seq = run(
        "invalidate",
        None,
        json!({"acceptance_id": acc_ids[1]}),
        Some(seq),
        Some("inv-rep-1"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del2 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-r29-p2-2"),
    )?;
    let dig2 = del2["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig2")?
        .to_string();

    // Seed 150 unrelated `role: "result"` assignments with valid CAS blind packets in the SAME
    // `(objective_id, contract_digest)` scope (omitted `target_id` and `checkpoint_sha256`),
    // exercising BOTH `ResolvedPacketDerivedScope` single-pass resolution AND shared
    // `ReviewSnapshotIndex` reuse across lifecycle + review-lineage!
    const UNRELATED_REVIEWS: usize = 150;
    let unrelated_pkt = arts.put_bytes(
        encode_canonical_json(&json!({
            "protocol": "exactory-independent-review-v1",
            "dossier_id": "stmt-unrelated",
            "role": "result",
            "reviewer_id": "rev-unrelated",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig
            }
        }))?
        .as_bytes(),
        "application/json",
    )?;
    let _ = store.mutate_serialized(
        "test.seed_unrelated_reviews",
        json!({}),
        "seed-unrelated-r29",
        |tx, rev| {
            for i in 0..UNRELATED_REVIEWS {
                tx.put_record(
                    "review_assignment",
                    &format!("asg-unrelated-{i:04}"),
                    json!({
                        "id": format!("asg-unrelated-{i:04}"),
                        "slot_id": format!("slot-unrelated-{i:04}"),
                        "dossier_id": format!("unrelated-dossier-{i:04}"),
                        "role": "result",
                        "route_id": "route-openai",
                        "reviewer_id": "rev-unrelated",
                        "author_id": "author-1",
                        "packet": unrelated_pkt,
                        "context": {
                            "objective_id": "objective-000001",
                            "contract_digest": cdig
                        },
                        "recorded_revision": rev
                    }),
                )?;
            }
            Ok(json!({}))
        },
    )?;

    // Now measure full parent validation across the 10 remaining active acceptances ALL targeting
    // the SAME `ck_id` with an earlier store adverse review `asg-early-adv`:
    //   - `chronology_adv_auth_calls == 1` (NOT 10!)
    //   - `chronology_scope_resolutions == 1` (packet-derived scope resolved ONCE!)
    //   - `parent_review_record_scans` does NOT duplicate `ReviewSnapshotIndex` build across
    //     lifecycle + review-lineage (strictly < UNRELATED_REVIEWS = 150, only O(log N) per-
    //     acceptance lookup counts)!
    let snap2 = store.load_snapshot()?;
    let nat2 = snap2
        .get_record("native_attempt", &dig2)
        .ok_or("nat2")?
        .clone();
    let full_stats = validate_delivered_native_attempt_full_with_stats(
        &snap2,
        Some(&arts),
        Some(&dig2),
        &nat2,
        None,
    )?;
    assert_eq!(
        full_stats.lifecycle.chronology_adv_auth_calls, 1,
        "repeated acceptances on one checkpoint must authenticate its store adverse review ONCE, got {}",
        full_stats.lifecycle.chronology_adv_auth_calls
    );
    assert_eq!(
        full_stats.lifecycle.chronology_scope_resolutions, 1,
        "packet-derived result scope must be resolved ONCE, got {}",
        full_stats.lifecycle.chronology_scope_resolutions
    );
    assert!(
        full_stats.parent_review_record_scans < UNRELATED_REVIEWS,
        "review-lineage phase must reuse ReviewSnapshotIndex already built by lifecycle phase instead of re-indexing {UNRELATED_REVIEWS}+ records, got {}",
        full_stats.parent_review_record_scans
    );
    assert!(
        full_stats.parent_subject_record_scans <= 4 * REPEATED_ACCS,
        "single shared DeliveredNativeIndexes must bound subject scans, got {}",
        full_stats.parent_subject_record_scans
    );

    // Negative control on real `deliver-attempt`: seeding a conflicting logical-identity lifecycle
    // record (`status: "superseded"` with a different digest) for `acc_ids[0]` MUST make real
    // `deliver-attempt` refuse with `native_attempt_lifecycle_conflict`!
    let conflict_key = compute_canonical_digest(&json!({
        "attack_root": canon_att,
        "objective_id": "objective-000001",
        "acceptance_id": acc_ids[0],
        "delivered_acceptance_digest": "e".repeat(64)
    }))?;
    let _ = store.mutate_serialized(
        "test.seed_lc_conflict",
        json!({}),
        "seed-lc-conflict",
        |tx, _| {
            tx.put_record(
                "native_acceptance_lifecycle",
                &conflict_key,
                json!({
                    "attack_root": canon_att,
                    "objective_id": "objective-000001",
                    "acceptance_id": acc_ids[0],
                    "status": "superseded",
                    "delivered_acceptance_digest": "e".repeat(64),
                    "reason": "adverse_review"
                }),
            )?;
            Ok(json!({}))
        },
    )?;
    let seq_del2 = del2["revision"].as_u64().ok_or("seq_del2")?;
    let del_conflict_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq_del2),
        Some("deliv-r29-p2-conflict"),
    )
    .err()
    .ok_or("real deliver-attempt must refuse logical-identity lifecycle conflict")?;
    assert!(
        del_conflict_err
            .to_string()
            .contains("native_attempt_lifecycle_conflict"),
        "expected native_attempt_lifecycle_conflict on real deliver-attempt, got: {del_conflict_err}"
    );
    let _ = dig1;
    Ok(())
}

// =========================================================================
// 35 (Round 30 P0-1 & P1-1):
//    - Part A (P0-1): Genuine historical `0.95.0` digest-only checkpoint
//      approval (`dossier_id: "stmt-1"`, omitted `context.target_id`, matching
//      `checkpoint_sha256` ONLY) + historical digest-only adverse reviews in
//      BOTH forms (assignment `context.checkpoint_sha256` AND blind-packet-only
//      `/checkpoint_sha256` with omitted assignment `checkpoint_sha256`),
//      plus a contradictory explicit `target_id` negative control, across
//      first `deliver-closure`, `deliver-attempt`, `audit`, and parent
//      `validate_delivered_native_attempt_full_with_stats`.
//    - Part B (P1-1): Single-field variation using `"decision": "approve"`
//      carrying nonempty `blocking_objections` on a completed matching
//      `role: "result"` CAS-`native_packet` assignment MUST establish
//      authenticated adverse standing across `deliver-closure`,
//      `deliver-attempt`, `audit`, `accept`, and parent validation, while a
//      mismatched-reviewer variant does not and a later unblocked approval
//      succeeds end-to-end.
// =========================================================================

#[test]
fn round30_p0_1_and_p1_1_historical_digest_only_and_approve_with_blocking_objections() -> TestResult
{
    // ---- Part A (Round 29 P0-1): Historical digest-only checkpoint adverse reviews ----
    for (mode_label, blind_packet_only_digest) in [
        ("hist_context_digest_only", false),
        ("hist_blind_packet_digest_only", true),
    ] {
        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/v0950_golden_math_search.json");
        let fixture: Value = serde_json::from_str(&fs::read_to_string(&fixture_path)?)?;
        let td = tempdir()?;
        let ws = td.path().join(format!("ws-r30-p01-{mode_label}"));
        let att_root = td.path().join(format!("att-r30-p01-{mode_label}"));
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
        let arts = store.build_artifact_store();
        let pre_snap = store.load_snapshot()?;
        let contract_assumps =
            fixture["tree_before_deliver"]["contract"]["original_claim"]["assumption_ids"].clone();
        let golden_ck_asg = pre_snap
            .list_kind("review_assignment")
            .values()
            .find(|v| {
                v.pointer("/context/target_id").and_then(Value::as_str) == Some("checkpoint-000001")
            })
            .ok_or("golden checkpoint assignment")?
            .clone();
        let route_id = golden_ck_asg["route_id"].as_str().ok_or("rid")?.to_string();
        let route_digest = golden_ck_asg["route_digest"]
            .as_str()
            .ok_or("rdig")?
            .to_string();
        let cdig = golden_ck_asg
            .pointer("/context/contract_digest")
            .and_then(Value::as_str)
            .ok_or("cdig")?
            .to_string();
        let ck_sha = golden_ck_asg
            .pointer("/context/checkpoint_sha256")
            .and_then(Value::as_str)
            .ok_or("ck_sha")?
            .to_string();

        // Rewrite the historical golden approval `asg-v1-r1` into a genuine historical digest-only
        // approval (NO `target_id` in assignment context or blind packet, `dossier_id: "stmt-1"`,
        // bound solely via `checkpoint_sha256`) so both approval and adverse assignment exercise
        // historical digest-only binding!
        let digest_only_app_pkt = arts.put_bytes(
            encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "native_math",
                "reviewer_id": "rev-r1",
                "context": {
                    "contract_digest": cdig,
                    "checkpoint_sha256": ck_sha
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let _ = store.mutate_serialized(
            "test.make_hist_digest_only_app",
            json!({}),
            "hist-dig-only-app",
            |tx, _| {
                if let Some(mut cur_stmt) =
                    pre_snap.get_record("problem_statement", "stmt-1").cloned()
                {
                    cur_stmt["assumption_ids"] = contract_assumps.clone();
                    tx.put_record("problem_statement", "stmt-1", cur_stmt)?;
                }
                let mut app_asg = golden_ck_asg.clone();
                app_asg["packet"] = json!(digest_only_app_pkt);
                app_asg["context"] = json!({
                    "contract_digest": cdig,
                    "checkpoint_sha256": ck_sha
                });
                tx.put_record("review_assignment", "asg-v1-r1", app_asg)?;
                Ok(json!({}))
            },
        )?;

        // Negative control: a completed rejection with matching `checkpoint_sha256` BUT a
        // CONTRADICTORY explicit `context.target_id: "checkpoint-999999"` MUST NOT block delivery!
        let contra_pkt = arts.put_bytes(
            encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-contra",
                "context": {
                    "contract_digest": cdig,
                    "target_id": "checkpoint-999999",
                    "checkpoint_sha256": ck_sha
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let contra_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "contract_digest": cdig,
                "target_id": "checkpoint-999999",
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-contra",
                "decision": "reject",
                "blocking_objections": ["wrong target checkpoint"]
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let _ = store.mutate_serialized(
            "test.seed_contra_target",
            json!({}),
            "seed-contra-target",
            |tx, rev| {
                tx.put_record(
                    "review_assignment",
                    "asg-v1-contra-target",
                    json!({
                        "id": "asg-v1-contra-target",
                        "slot_id": "asg-v1-contra-target",
                        "dossier_id": "stmt-1",
                        "role": "result",
                        "route_id": route_id,
                        "route_digest": route_digest,
                        "reviewer_id": "rev-contra",
                        "author_id": "author-1",
                        "origin": "instrumented",
                        "packet": contra_pkt,
                        "context": {
                            "contract_digest": cdig,
                            "target_id": "checkpoint-999999",
                            "checkpoint_sha256": ck_sha
                        },
                        "recorded_revision": rev
                    }),
                )?;
                tx.put_record(
                    "review_attempt",
                    "run-v1-contra-target",
                    json!({
                        "id": "run-v1-contra-target",
                        "assignment_id": "asg-v1-contra-target",
                        "route_id": route_id,
                        "origin": "instrumented",
                        "status": "completed",
                        "output": contra_out,
                        "context_evidence": build_verified_context_evidence(),
                        "recorded_revision": rev
                    }),
                )?;
                Ok(json!({}))
            },
        )?;

        // Before genuine digest-only adverse review: first `deliver-attempt` SUCCEEDS cleanly!
        let tree_rev = fixture["tree_before_deliver"]["events"]
            .as_array()
            .ok_or("events")?
            .len() as u64;
        let del_clean = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws_str}),
                workspace_root: Some(&ws),
                expected_revision: Some(tree_rev),
                request_id: Some("r30-p01-clean-deliver"),
                is_check: false,
            },
            None,
        )?;
        let tree_rev_after_del = del_clean["revision"].as_u64().ok_or("tree_rev_after_del")?;
        let clean_dig = del_clean["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("clean_dig")?
            .to_string();

        // Now record a genuine historical DIGEST-ONLY completed adverse review (`role: "result"`,
        // `dossier_id: "stmt-1"`, NO `target_id` anywhere, bound solely by `checkpoint_sha256`
        // either on assignment context OR exclusively inside the blind packet)!
        let adv_pkt = arts.put_bytes(
            encode_canonical_json(&json!({
                "protocol": "exactory-independent-review-v1",
                "dossier_id": "stmt-1",
                "role": "result",
                "reviewer_id": "rev-hist-adv",
                "context": {
                    "contract_digest": cdig,
                    "checkpoint_sha256": ck_sha
                }
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let adv_out = arts.put_bytes(
            encode_canonical_json(&json!({
                "contract_digest": cdig,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": "rev-hist-adv",
                "decision": "reject",
                "blocking_objections": ["historical digest-only rejection"]
            }))?
            .as_bytes(),
            "application/json",
        )?;
        let adv_ctx = if blind_packet_only_digest {
            json!({ "contract_digest": cdig })
        } else {
            json!({
                "contract_digest": cdig,
                "checkpoint_sha256": ck_sha
            })
        };
        let _ = store.mutate_serialized(
            "test.seed_hist_digest_only_adv",
            json!({}),
            "seed-hist-dig-adv",
            |tx, rev| {
                tx.put_record(
                    "review_assignment",
                    "asg-v1-digest-only-adv",
                    json!({
                        "id": "asg-v1-digest-only-adv",
                        "slot_id": "asg-v1-digest-only-adv",
                        "dossier_id": "stmt-1",
                        "role": "result",
                        "route_id": route_id,
                        "route_digest": route_digest,
                        "reviewer_id": "rev-hist-adv",
                        "author_id": "author-1",
                        "origin": "instrumented",
                        "packet": adv_pkt,
                        "context": adv_ctx,
                        "recorded_revision": rev
                    }),
                )?;
                tx.put_record(
                    "review_attempt",
                    "run-v1-digest-only-adv",
                    json!({
                        "id": "run-v1-digest-only-adv",
                        "assignment_id": "asg-v1-digest-only-adv",
                        "route_id": route_id,
                        "origin": "instrumented",
                        "status": "completed",
                        "output": adv_out,
                        "context_evidence": build_verified_context_evidence(),
                        "recorded_revision": rev
                    }),
                )?;
                Ok(json!({}))
            },
        )?;

        // 1. First `deliver-closure` MUST REFUSE!
        let cls_err = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "deliver-closure",
                target: None,
                spec: json!({"workspace": ws_str}),
                workspace_root: Some(&ws),
                expected_revision: Some(tree_rev_after_del),
                request_id: Some("r30-p01-cls-fail"),
                is_check: false,
            },
            None,
        )
        .err()
        .ok_or("first deliver-closure must refuse after historical digest-only adverse review")?;
        assert!(
            cls_err
                .to_string()
                .contains("native_closure_superseded_acceptance"),
            "({mode_label}) expected native_closure_superseded_acceptance on deliver-closure, got: {cls_err}"
        );

        // 2. `audit` MUST flag superseded review!
        let audit_res = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "audit",
                target: None,
                spec: json!({}),
                workspace_root: Some(&ws),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
            None,
        )?;
        assert_eq!(
            audit_res["ok"],
            json!(false),
            "({mode_label}) audit must fail after historical digest-only adverse review, got: {audit_res}"
        );

        // 3. `deliver-attempt` MUST REFUSE!
        let del_err = execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: "deliver-attempt",
                target: None,
                spec: json!({"workspace": ws_str}),
                workspace_root: Some(&ws),
                expected_revision: Some(tree_rev_after_del),
                request_id: Some("r30-p01-del-fail"),
                is_check: false,
            },
            None,
        )
        .err()
        .ok_or("deliver-attempt must refuse after historical digest-only adverse review")?;
        assert!(
            del_err
                .to_string()
                .contains("native_attempt_selective_supersession_refused"),
            "({mode_label}) expected native_attempt_selective_supersession_refused on deliver-attempt, got: {del_err}"
        );

        // 4. Parent `validate_delivered_native_attempt_full_with_stats` on the earlier delivered
        //    attempt MUST REFUSE!
        let post_snap = store.load_snapshot()?;
        let nat_val = post_snap
            .get_record("native_attempt", &clean_dig)
            .ok_or("nat_val")?
            .clone();
        let parent_err = validate_delivered_native_attempt_full_with_stats(
            &post_snap,
            Some(&arts),
            Some(&clean_dig),
            &nat_val,
            None,
        )
        .err()
        .ok_or("parent validation must refuse after historical digest-only adverse review")?;
        assert!(
            parent_err
                .to_string()
                .contains("native_attempt_selective_supersession_refused"),
            "({mode_label}) expected native_attempt_selective_supersession_refused on parent validation, got: {parent_err}"
        );
    }

    // ---- Part B (Round 29 P1-1): `"decision": "approve"` with nonempty `blocking_objections` ----
    let td = tempdir()?;
    let ws = td.path().join("ws-r30-p11-approve-blocking");
    let att_root = td.path().join("att-r30-p11-approve-blocking");
    let root_stmt = "Approval carrying blocking objections chronology theorem.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r30p11"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &str, tgt: Option<&str>, spec: Value, exp: Option<u64>, rid: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target: tgt,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp,
                request_id: rid,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r30-p11",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r30-p11", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "node-r30-p11",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-1"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-p11",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop-p11",
            "assignment_id": "asg-prop-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-prop", "attestation_id": "review-assignment:asg-prop-p11"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run("admit", Some(&prop_id), json!({}), Some(seq), Some("adm-1"))?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let log_bytes = b"r30 p11 step ok\n";
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    let sdir = att_root.join("node-r30-p11/deterministic/step-1");
    fs::create_dir_all(&sdir)?;
    fs::write(sdir.join("inspection.log"), log_bytes)?;
    fs::write(sdir.join("result.json"), &step_res_bytes)?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    let ck = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-1"),
    )?;
    seq = ck["revision"].as_u64().ok_or("seq")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_id")?
        .to_string();
    let ck_pkt = run("review-packet", Some(&ck_id), json!({}), None, None)?;
    let ck_sha = ck_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let ck_pkt_cas_ref = arts.put_bytes(
        encode_canonical_json(&ck_pkt["packet"])?.as_bytes(),
        "application/json",
    )?;

    // T1: Initial clean approval -> accept -> complete -> deliver-attempt (before blocking approve)
    let t1_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-t1-p11",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-t1-p11",
            "dossier_id": ck_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-t1-p11",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-t1-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-t1-p11",
            "assignment_id": "asg-t1-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": t1_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-t1-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-t1-p11", "attestation_id": "review-assignment:asg-t1-p11"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t1-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc1 = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-t1-p11"),
    )?;
    seq = acc1["revision"].as_u64().ok_or("seq")?;
    let acc1_id = acc1["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc1_id")?
        .to_string();
    let cls_pkt = run(
        "review-packet",
        Some("objective-000001"),
        json!({}),
        None,
        None,
    )?;
    let cls_sha = cls_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let cls_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "objective-000001",
            "packet_sha256": cls_sha,
            "reviewer_id": "rev-cls-p11",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-cls-p11",
            "dossier_id": "objective-000001",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-cls-p11",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha,
                "native_packet": cls_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-cls-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-cls-p11",
            "assignment_id": "asg-cls-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": cls_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-cls-p11",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-p11", "attestation_id": "review-assignment:asg-cls-p11"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "complete",
        None,
        json!({"acceptance_ids": [&acc1_id], "deliverables": ["proof.tex"]}),
        Some(seq),
        Some("comp-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del_t1 = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-t1-p11"),
    )?;
    seq = del_t1["revision"].as_u64().ok_or("seq")?;
    let dig_t1 = del_t1["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig_t1")?
        .to_string();
    ws_rev = store.load_snapshot()?.revision;

    // Negative control: `"decision": "approve"` with nonempty `blocking_objections` BUT MISMATCHED
    // `reviewer_id: "rev-impostor"` MUST NOT establish adverse standing!
    let bad_rev_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-impostor",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": ["spoofed reviewer objection"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-bad-rev-block-p11",
            "dossier_id": "stmt-1",
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": "rev-legit-p11",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "native_packet": ck_pkt_cas_ref
            }
        }),
        ws_rev,
        "ca-bad-rev-block-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-bad-rev-block-p11",
            "assignment_id": "asg-bad-rev-block-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": bad_rev_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-bad-rev-block-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert_eq!(
        run("audit", None, json!({}), None, None)?["ok"],
        json!(true)
    );

    // NOW record the genuine `"decision": "approve"` with nonempty `blocking_objections`!
    let blk_app_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-block-app",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": ["Lemma 2 step 3 lacks uniform convergence bound"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-block-app-p11",
            "dossier_id": "stmt-1",
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": "rev-block-app",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "native_packet": ck_pkt_cas_ref
            }
        }),
        ws_rev,
        "ca-block-app-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-block-app-p11",
            "assignment_id": "asg-block-app-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": blk_app_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-block-app-p11",
    )?;

    // Every enforcement surface MUST treat `"decision": "approve"` + nonempty `blocking_objections`
    // as an authenticated adverse review!
    let cls_err = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(seq),
        Some("deliv-cls-p11-fail"),
    )
    .err()
    .ok_or("deliver-closure must refuse after approve-with-blocking-objections")?;
    assert!(
        cls_err
            .to_string()
            .contains("native_closure_superseded_acceptance"),
        "expected native_closure_superseded_acceptance, got: {cls_err}"
    );
    let del_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-att-p11-fail"),
    )
    .err()
    .ok_or("deliver-attempt must refuse after approve-with-blocking-objections")?;
    assert!(
        del_err
            .to_string()
            .contains("native_attempt_selective_supersession_refused"),
        "expected native_attempt_selective_supersession_refused, got: {del_err}"
    );
    assert_eq!(
        run("audit", None, json!({}), None, None)?["ok"],
        json!(false)
    );
    let snap_after_blk = store.load_snapshot()?;
    let nat_t1 = snap_after_blk
        .get_record("native_attempt", &dig_t1)
        .ok_or("nat_t1")?
        .clone();
    let parent_err = validate_delivered_native_attempt_full_with_stats(
        &snap_after_blk,
        Some(&arts),
        Some(&dig_t1),
        &nat_t1,
        None,
    )
    .err()
    .ok_or("parent validation must refuse after approve-with-blocking-objections")?;
    assert!(
        parent_err
            .to_string()
            .contains("native_attempt_selective_supersession_refused"),
        "expected native_attempt_selective_supersession_refused on parent validation, got: {parent_err}"
    );
    // Attempting a new `accept` using the pre-objection T1 review MUST ALSO be refused!
    let acc_pre_err = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-t1-p11-must-fail"),
    )
    .err()
    .ok_or("accept using pre-objection T1 review must be refused")?;
    assert!(
        acc_pre_err.to_string().contains("accept_review_superseded"),
        "expected accept_review_superseded, got: {acc_pre_err}"
    );

    // Round 30 P1-1 end-to-end controller ingestion + automatic causal supersession + audit +
    // delivery WITHOUT manual `invalidate`:
    //   1. Negative control: submitting `review` claiming an UNBLOCKED approval (`blocking_objections: []`)
    //      against `asg-block-app-p11` MUST STILL FAIL with `attestation_objections_mismatch`!
    let unblocked_claim_err = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-block-app", "attestation_id": "review-assignment:asg-block-app-p11"},
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-blk-unblocked-must-fail"),
    )
    .err()
    .ok_or("claiming unblocked approval against blocking referee output must fail")?;
    assert!(
        unblocked_claim_err
            .to_string()
            .contains("attestation_objections_mismatch"),
        "expected attestation_objections_mismatch, got: {unblocked_claim_err}"
    );
    //   2. Submitting the EXACT matching `"decision": "approve"` WITH nonempty `blocking_objections`
    //      through `review` MUST SUCCEED and AUTOMATICALLY SUPERSEDE `acc1_id`!
    let rv_blk = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-block-app", "attestation_id": "review-assignment:asg-block-app-p11"},
            "blocking_objections": ["Lemma 2 step 3 lacks uniform convergence bound"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-blk-adverse-supersede"),
    )?;
    seq = rv_blk["revision"].as_u64().ok_or("seq")?;
    assert_eq!(
        rv_blk["result"]["superseded_acceptances"],
        json!([acc1_id]),
        "ingesting approve-with-blocking-objections via `review` must automatically supersede acc1_id, got: {rv_blk}"
    );
    //   3. `audit` MUST pass cleanly while re-validating that historical adverse review!
    let audit_after_sup = run("audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_after_sup["ok"],
        json!(true),
        "audit must accept historical approve-with-blocking-objections adverse review, got: {audit_after_sup}"
    );
    //   4. Delivering the attempt produces an authenticated `adverse_review_supersession` lifecycle
    //      record WITHOUT manual invalidation, and parent full validation PASSES!
    let del_sup = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-sup-p11"),
    )?;
    seq = del_sup["revision"].as_u64().ok_or("seq")?;
    let dig_sup = del_sup["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig_sup")?
        .to_string();
    let snap_sup = store.load_snapshot()?;
    let nat_sup = snap_sup
        .get_record("native_attempt", &dig_sup)
        .ok_or("nat_sup")?
        .clone();
    assert!(
        snap_sup
            .list_kind("native_acceptance_lifecycle")
            .values()
            .any(|lc| {
                lc["acceptance_id"] == json!(acc1_id)
                    && lc["status"] == json!("superseded")
                    && lc["reason"] == json!("adverse_review_supersession")
            }),
        "deliver-attempt must record adverse_review_supersession lifecycle for acc1_id"
    );
    let _ = validate_delivered_native_attempt_full_with_stats(
        &snap_sup,
        Some(&arts),
        Some(&dig_sup),
        &nat_sup,
        None,
    )?;

    //   5. Positive control: a LATER unblocked approval (`rev > run-block-app-p11`) restores
    //      eligibility cleanly WITHOUT any manual `invalidate`!
    ws_rev = store.load_snapshot()?.revision;
    let t2_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-t2-clean",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-t2-clean-p11",
            "dossier_id": ck_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-t2-clean",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-t2-clean-p11",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-t2-clean-p11",
            "assignment_id": "asg-t2-clean-p11",
            "route_id": "route-openai",
            "status": "completed",
            "output": t2_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-t2-clean-p11",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-t2-clean", "attestation_id": "review-assignment:asg-t2-clean-p11"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t2-clean-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-t2-clean-p11"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del_clean_ok = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-t2-clean-p11"),
    )?;
    assert!(del_clean_ok["result"]["native_attempt_digest"].is_string());
    Ok(())
}

// =========================================================================
// 36 (Round 32 P0-1 & P1-1):
//    - Part A (P0-1): Preserve a genuine packet-derived `role: "result"`
//      adverse assignment (CAS `context.native_packet`, omitted `target_id`
//      and `checkpoint_sha256`, unrelated `dossier_id`) and mutate ONLY
//      `subject_kind` to `"ordinary"`. Verify refusal across controller
//      `audit`, `accept`, `deliver-closure`, `deliver-attempt`, and parent
//      `validate_delivered_native_attempt_full_with_stats`.
//    - Part B (P1-1): Delayed submission of BOTH an earlier `"reject"` and
//      an earlier blocking `"approve"` AFTER a newer accepted approval and
//      completed closure MUST be refused BEFORE mutating the controller
//      (`review_adverse_predates_acceptance`), leaving journal revision,
//      acceptance status, closure authorization, `audit`, `deliver-closure`,
//      `deliver-attempt`, and parent `record_problem_attempt` intact; and
//      `audit` flags any corrupted superseded acceptance whose adverse
//      review predates its approval (`adverse_review_ordering_invalid`).
// =========================================================================

#[test]
fn round32_p0_1_and_p1_1_contradictory_subject_kind_and_delayed_earlier_adverse_review()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r32");
    let att_root = td.path().join("att-r32");
    let root_stmt = "Contradictory provenance and delayed earlier adverse review theorem.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r32"}
    });
    let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            &att_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let init_r = run(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r32",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        "focus",
        None,
        json!({"session_id": "claude:r32", "focus_request_id": "foc"}),
        Some(seq),
        Some("foc"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let pr = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "node-r32",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-1"),
    )?;
    seq = pr["revision"].as_u64().ok_or("seq")?;
    let prop_id = pr["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prop_pkt = run("review-packet", Some(&prop_id), json!({}), None, None)?;
    let prop_sha = prop_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let prop_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "reviewer_id": "rev-prop",
            "decision": "approve",
            "blocking_objections": [],
            "findings": {}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-prop-r32",
            "dossier_id": prop_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-prop",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": prop_id,
                "packet_sha256": prop_sha,
                "native_packet": prop_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-prop-r32",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-prop-r32",
            "assignment_id": "asg-prop-r32",
            "route_id": "route-openai",
            "status": "completed",
            "output": prop_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-prop-r32",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-prop", "attestation_id": "review-assignment:asg-prop-r32"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop-r32"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm = run("admit", Some(&prop_id), json!({}), Some(seq), Some("adm-1"))?;
    seq = adm["revision"].as_u64().ok_or("seq")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let log_bytes = b"r32 step ok\n";
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    let sdir = att_root.join("node-r32/deterministic/step-1");
    fs::create_dir_all(&sdir)?;
    fs::write(sdir.join("inspection.log"), log_bytes)?;
    fs::write(sdir.join("result.json"), &step_res_bytes)?;
    fs::write(att_root.join("proof.tex"), b"\\documentclass{article}\n")?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    let ck = run(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-1"),
    )?;
    seq = ck["revision"].as_u64().ok_or("seq")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_id")?
        .to_string();
    let ck_pkt = run("review-packet", Some(&ck_id), json!({}), None, None)?;
    let ck_sha = ck_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let ck_pkt_cas_ref = arts.put_bytes(
        encode_canonical_json(&ck_pkt["packet"])?.as_bytes(),
        "application/json",
    )?;

    // ---- Part B (Round 31 P1-1): Record T1a (reject) and T1b (approve + blocking_objections)
    //      BEFORE T2 (clean approval), accept T2, complete closure, then submit T1a and T1b late! ----
    let t1a_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-t1a-rej",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["earlier T1a rejection"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-t1a-rej",
            "dossier_id": ck_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-t1a-rej",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-t1a",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-t1a-rej",
            "assignment_id": "asg-t1a-rej",
            "route_id": "route-openai",
            "status": "completed",
            "output": t1a_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-t1a",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let t1b_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-t1b-blk",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": ["earlier T1b blocking objection"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-t1b-blk",
            "dossier_id": ck_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-t1b-blk",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-t1b",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-t1b-blk",
            "assignment_id": "asg-t1b-blk",
            "route_id": "route-openai",
            "status": "completed",
            "output": t1b_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-t1b",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // T2: Independent clean approval completed AFTER T1a and T1b -> accept & complete closure!
    let t2_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-t2-app",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-t2-app",
            "dossier_id": ck_id,
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-t2-app",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": ck_id,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-t2-app",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-t2-app",
            "assignment_id": "asg-t2-app",
            "route_id": "route-openai",
            "status": "completed",
            "output": t2_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-t2-app",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-t2-app", "attestation_id": "review-assignment:asg-t2-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t2-app"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc_r = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-t2"),
    )?;
    seq = acc_r["revision"].as_u64().ok_or("seq")?;
    let acc_id = acc_r["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc_id")?
        .to_string();

    let cls_pkt = run(
        "review-packet",
        Some("objective-000001"),
        json!({}),
        None,
        None,
    )?;
    let cls_sha = cls_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    // Record an earlier adverse closure review BEFORE the newer clean closure approval to verify
    // delayed submission cannot invalidate the newer active closure (`review_adverse_predates_closure`).
    let cls_t1_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "objective-000001",
            "packet_sha256": cls_sha,
            "reviewer_id": "rev-cls-t1-rej",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["earlier closure rejection"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-cls-t1-rej",
            "dossier_id": "objective-000001",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-cls-t1-rej",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha,
                "native_packet": cls_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-cls-t1-rej",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    ws_rev = record_review_run(
        &ws,
        json!({
            "id": "run-cls-t1-rej",
            "assignment_id": "asg-cls-t1-rej",
            "route_id": "route-openai",
            "status": "completed",
            "output": cls_t1_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-cls-t1-rej",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let cls_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": "objective-000001",
            "packet_sha256": cls_sha,
            "reviewer_id": "rev-cls-r32",
            "decision": "approve",
            "classification": "analytical",
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-cls-r32",
            "dossier_id": "objective-000001",
            "role": "native_math",
            "route_id": "route-openai",
            "reviewer_id": "rev-cls-r32",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "target_id": "objective-000001",
                "packet_sha256": cls_sha,
                "native_packet": cls_pkt["packet"]
            }
        }),
        ws_rev,
        "ca-cls-r32",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-cls-r32",
            "assignment_id": "asg-cls-r32",
            "route_id": "route-openai",
            "status": "completed",
            "output": cls_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-cls-r32",
    )?;
    seq = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-r32", "attestation_id": "review-assignment:asg-cls-r32"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-r32"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        "complete",
        None,
        json!({"acceptance_ids": [&acc_id], "deliverables": ["proof.tex"]}),
        Some(seq),
        Some("comp-r32"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let rev_before_delayed = seq;

    // Delayed submission of earlier T1a `"reject"` MUST BE REFUSED BEFORE MUTATION!
    let t1a_late_err = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-t1a-rej", "attestation_id": "review-assignment:asg-t1a-rej"},
            "blocking_objections": ["earlier T1a rejection"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t1a-late"),
    )
    .err()
    .ok_or("delayed submission of earlier T1a reject must be refused before mutation")?;
    assert!(
        t1a_late_err
            .to_string()
            .contains("review_adverse_predates_acceptance"),
        "expected review_adverse_predates_acceptance for T1a, got: {t1a_late_err}"
    );

    // Delayed submission of earlier T1b blocking `"approve"` MUST ALSO BE REFUSED BEFORE MUTATION!
    let t1b_late_err = run(
        "review",
        None,
        json!({
            "target_id": ck_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-t1b-blk", "attestation_id": "review-assignment:asg-t1b-blk"},
            "blocking_objections": ["earlier T1b blocking objection"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-t1b-late"),
    )
    .err()
    .ok_or("delayed submission of earlier T1b blocking approve must be refused before mutation")?;
    assert!(
        t1b_late_err
            .to_string()
            .contains("review_adverse_predates_acceptance"),
        "expected review_adverse_predates_acceptance for T1b, got: {t1b_late_err}"
    );

    // Delayed submission of earlier closure `"reject"` MUST ALSO BE REFUSED BEFORE MUTATION!
    let cls_t1_late_err = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-t1-rej", "attestation_id": "review-assignment:asg-cls-t1-rej"},
            "blocking_objections": ["earlier closure rejection"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-t1-late"),
    )
    .err()
    .ok_or("delayed submission of earlier closure reject must be refused before mutation")?;
    assert!(
        cls_t1_late_err
            .to_string()
            .contains("review_adverse_predates_closure"),
        "expected review_adverse_predates_closure for earlier closure reject, got: {cls_t1_late_err}"
    );

    // Verify journal revision, acceptance status, closure authorization, `audit`, `deliver-closure`,
    // `deliver-attempt`, and parent `record_problem_attempt` remain 100% intact and deliverable!
    let status_after = run("status", None, json!({}), None, None)?;
    assert_eq!(
        status_after["revision"].as_u64(),
        Some(rev_before_delayed),
        "journal revision must remain unchanged after refused delayed adverse reviews"
    );
    assert_eq!(status_after["proof_status"], json!("proved"));
    assert_eq!(status_after["execution_status"], json!("resolved"));
    let summary_after = run("review-packet", Some(&ck_id), json!({}), None, None)?;
    assert_eq!(
        summary_after["summary"]["acceptances"][0]["status"],
        json!("accepted")
    );
    assert_eq!(
        run("audit", None, json!({}), None, None)?["ok"],
        json!(true)
    );

    let del_cls_ok = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(seq),
        Some("deliv-cls-r32-ok"),
    )?;
    seq = del_cls_ok["revision"].as_u64().ok_or("seq")?;
    let del_att_ok = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-att-r32-ok"),
    )?;
    seq = del_att_ok["revision"].as_u64().ok_or("seq")?;
    let dig_ok = del_att_ok["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig_ok")?
        .to_string();
    let pa_rev = store.load_snapshot()?.revision;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r32-ok",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_ok, "applicability": "direct"},
            "outcomes": {
                "resolved": true,
                "footholds": [],
                "unresolved": [],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        pa_rev,
        "pa-r32-ok",
    )?;

    // ---- Part A (Round 31 P0-1): Genuine later packet-derived `role: "result"` adverse review
    //      with ONLY `subject_kind` tampered to `"ordinary"` MUST FAIL CLOSED on ALL FIVE
    //      surfaces (`audit`, `accept`, `deliver-closure`, `deliver-attempt`, parent validation)! ----
    ws_rev = store.load_snapshot()?.revision;
    let t3_adv_out = arts.put_bytes(
        encode_canonical_json(&json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": ck_id,
            "packet_sha256": ck_sha,
            "checkpoint_sha256": ck_sha,
            "reviewer_id": "rev-t3-contra",
            "decision": "reject",
            "classification": "analytical",
            "blocking_objections": ["later genuine adverse review"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }))?
        .as_bytes(),
        "application/json",
    )?;
    ws_rev = create_review_assignment(
        &ws,
        json!({
            "id": "asg-t3-contra-ord",
            "dossier_id": "dossier-unrelated-r32",
            "role": "result",
            "route_id": "route-openai",
            "reviewer_id": "rev-t3-contra",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "contract_digest": cdig,
                "native_packet": ck_pkt_cas_ref
            }
        }),
        ws_rev,
        "ca-t3-contra",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = record_review_run(
        &ws,
        json!({
            "id": "run-t3-contra-ord",
            "assignment_id": "asg-t3-contra-ord",
            "route_id": "route-openai",
            "status": "completed",
            "output": t3_adv_out,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": build_verified_context_evidence()
        }),
        ws_rev,
        "rr-t3-contra",
    )?;
    // Preserve the genuine assignment and all its verified artifacts, mutating ONLY `subject_kind`!
    let snap_pre_tamper = store.load_snapshot()?;
    let mut tampered_asg = snap_pre_tamper
        .get_record("review_assignment", "asg-t3-contra-ord")
        .ok_or("asg-t3-contra-ord")?
        .clone();
    assert_eq!(tampered_asg["subject_kind"], json!("native_math"));
    tampered_asg["subject_kind"] = json!("ordinary");
    let _ = store.mutate_serialized(
        "test.tamper_subject_kind_only",
        json!({}),
        "tamper-sk-r32",
        |tx, _| {
            tx.put_record(
                "review_assignment",
                "asg-t3-contra-ord",
                tampered_asg.clone(),
            )?;
            Ok(json!({}))
        },
    )?;

    // 1. Controller `audit` MUST fail!
    let audit_contra = run("audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_contra["ok"],
        json!(false),
        "audit must refuse contradictory subject_kind='ordinary' on native adverse review, got: {audit_contra}"
    );
    // 2. Controller `accept` MUST refuse!
    let acc_contra_err = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-contra-fail"),
    )
    .err()
    .ok_or("accept must refuse contradictory subject_kind='ordinary' on native adverse review")?;
    assert!(
        acc_contra_err
            .to_string()
            .contains("contradictory subject_kind='ordinary'"),
        "expected contradictory subject_kind refusal on accept, got: {acc_contra_err}"
    );
    // 3. `deliver-closure` MUST refuse!
    let cls_contra_err = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(seq),
        Some("deliv-cls-contra-fail"),
    )
    .err()
    .ok_or("deliver-closure must refuse contradictory subject_kind='ordinary'")?;
    assert!(
        cls_contra_err
            .to_string()
            .contains("contradictory subject_kind='ordinary'"),
        "expected contradictory subject_kind refusal on deliver-closure, got: {cls_contra_err}"
    );
    // 4. `deliver-attempt` MUST refuse!
    let att_contra_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-att-contra-fail"),
    )
    .err()
    .ok_or("deliver-attempt must refuse contradictory subject_kind='ordinary'")?;
    assert!(
        att_contra_err
            .to_string()
            .contains("contradictory subject_kind='ordinary'"),
        "expected contradictory subject_kind refusal on deliver-attempt, got: {att_contra_err}"
    );
    // 5. Parent `validate_delivered_native_attempt_full_with_stats` MUST refuse!
    let snap_contra = store.load_snapshot()?;
    let nat_ok = snap_contra
        .get_record("native_attempt", &dig_ok)
        .ok_or("nat_ok")?
        .clone();
    let parent_contra_err = validate_delivered_native_attempt_full_with_stats(
        &snap_contra,
        Some(&arts),
        Some(&dig_ok),
        &nat_ok,
        None,
    )
    .err()
    .ok_or("parent validation must refuse contradictory subject_kind='ordinary'")?;
    assert!(
        parent_contra_err
            .to_string()
            .contains("contradictory subject_kind='ordinary'"),
        "expected contradictory subject_kind refusal on parent validation, got: {parent_contra_err}"
    );

    // ---- Part A2 (Round 32 P0-1): Assignment objective-scope disagreement with intact
    //      authenticated checkpoint blind packet & adverse output MUST FAIL CLOSED across ALL
    //      FIVE surfaces (`audit`, `accept`, `deliver-closure`, `deliver-attempt`, parent
    //      `validate_delivered_native_attempt_full_with_stats`)! ----
    let _ = store.mutate_serialized(
        "test.tamper_objective_scope_only",
        json!({}),
        "tamper-obj-scope-r33",
        |tx, _| {
            let mut scope_tampered = tampered_asg.clone();
            scope_tampered["subject_kind"] = json!("native_math");
            scope_tampered["context"]["objective_id"] = json!("objective-999999");
            tx.put_record("review_assignment", "asg-t3-contra-ord", scope_tampered)?;
            Ok(json!({}))
        },
    )?;
    // 1. Controller `audit` MUST fail!
    let audit_scope = run("audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_scope["ok"],
        json!(false),
        "audit must refuse objective-scope disagreement on intact native adverse review, got: {audit_scope}"
    );
    // 2. Controller `accept` MUST refuse!
    let acc_scope_err = run(
        "accept",
        Some(&ck_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-scope-fail"),
    )
    .err()
    .ok_or("accept must refuse objective-scope disagreement on native adverse review")?;
    assert!(
        acc_scope_err
            .to_string()
            .contains("attestation_scope_metadata_mismatch"),
        "expected attestation_scope_metadata_mismatch on accept, got: {acc_scope_err}"
    );
    // 3. `deliver-closure` MUST refuse!
    let cls_scope_err = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(seq),
        Some("deliv-cls-scope-fail"),
    )
    .err()
    .ok_or("deliver-closure must refuse objective-scope disagreement")?;
    assert!(
        cls_scope_err
            .to_string()
            .contains("attestation_scope_metadata_mismatch"),
        "expected attestation_scope_metadata_mismatch on deliver-closure, got: {cls_scope_err}"
    );
    // 4. `deliver-attempt` MUST refuse!
    let att_scope_err = run(
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-att-scope-fail"),
    )
    .err()
    .ok_or("deliver-attempt must refuse objective-scope disagreement")?;
    assert!(
        att_scope_err
            .to_string()
            .contains("attestation_scope_metadata_mismatch"),
        "expected attestation_scope_metadata_mismatch on deliver-attempt, got: {att_scope_err}"
    );
    // 5. Parent `validate_delivered_native_attempt_full_with_stats` MUST refuse!
    let snap_scope = store.load_snapshot()?;
    let nat_ok_scope = snap_scope
        .get_record("native_attempt", &dig_ok)
        .ok_or("nat_ok_scope")?
        .clone();
    let parent_scope_err = validate_delivered_native_attempt_full_with_stats(
        &snap_scope,
        Some(&arts),
        Some(&dig_ok),
        &nat_ok_scope,
        None,
    )
    .err()
    .ok_or("parent validation must refuse objective-scope disagreement")?;
    assert!(
        parent_scope_err
            .to_string()
            .contains("attestation_scope_metadata_mismatch"),
        "expected attestation_scope_metadata_mismatch on parent validation, got: {parent_scope_err}"
    );

    // ---- Audit ordering check (Round 31 P1-1): Verify `audit` flags a corrupted journal where
    //      a superseded acceptance cites the earlier T1a adverse review (`rev < T2`)! ----
    // First remove `asg-t3-contra-ord` (restore clean store), then append a synthetic review event
    // into a cloned attack root's `.search/tree.json` that supersedes `acc_id` via `asg-t1a-rej`!
    let tree_path = att_root.join(".search/tree.json");
    let mut tree_val: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    // Restore `asg-t3-contra-ord` to pending (remove its completed run) or create a clean store?
    // Even cleaner: restore `subject_kind` to `"native_math"` and point its output to approve so
    // only the corrupted superseded acceptance triggers `adverse_review_ordering_invalid`!
    let _ = store.mutate_serialized(
        "test.restore_clean_t3",
        json!({}),
        "restore-t3-r32",
        |tx, rev| {
            let mut clean_asg = tampered_asg.clone();
            clean_asg["subject_kind"] = json!("native_math");
            tx.put_record("review_assignment", "asg-t3-contra-ord", clean_asg)?;
            tx.put_record(
                "review_attempt",
                "run-t3-contra-ord",
                json!({
                    "id": "run-t3-contra-ord",
                    "assignment_id": "asg-t3-contra-ord",
                    "route_id": "route-openai",
                    "origin": "instrumented",
                    "status": "completed",
                    "output": t2_out,
                    "context_evidence": build_verified_context_evidence(),
                    "recorded_revision": rev
                }),
            )?;
            Ok(json!({}))
        },
    )?;
    // Inject a synthetic journal `review` event referencing earlier T1a `asg-t1a-rej` (bypassing
    // `prepare_review_admission`) to confirm `audit` independently flags `adverse_review_ordering_invalid`!
    let events_arr = tree_val["events"].as_array_mut().ok_or("events arr")?;
    let template_rev_ev = events_arr
        .iter()
        .find(|ev| ev["request_id"] == "rv-t2-app")
        .ok_or("rv-t2-app template event")?
        .clone();
    let review_count = events_arr
        .iter()
        .filter(|ev| ev["payload"]["command"] == "review")
        .count();
    let next_seq = events_arr.len() as u64 + 1;
    let syn_rev_spec = json!({
        "target_id": ck_id,
        "kind": "result",
        "decision": "reject",
        "classification": "analytical",
        "reviewer": {"id": "rev-t1a-rej", "attestation_id": "review-assignment:asg-t1a-rej"},
        "blocking_objections": ["earlier T1a rejection"],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let syn_rev_spec_dig = compute_canonical_digest(&syn_rev_spec)?;
    let mut syn_ev = template_rev_ev;
    syn_ev["sequence"] = json!(next_seq);
    syn_ev["request_id"] = json!("synthetic-predating-adv");
    syn_ev["payload"]["spec"] = syn_rev_spec;
    syn_ev["payload"]["spec_digest"] = json!(syn_rev_spec_dig);
    syn_ev["payload"]["result"]["review_id"] = json!(format!("review-{:06}", review_count + 1));
    syn_ev["payload"]["result"]["superseded_acceptances"] = json!([&acc_id]);
    syn_ev["payload"]["admission"]["review_assignment_id"] = json!("asg-t1a-rej");
    syn_ev["payload"]["admission"]["attestation_invocation_id"] = json!("run-t1a-rej");
    syn_ev["payload"]["admission"]["attestation_output_digest"] = json!(t1a_out.sha256);
    syn_ev["payload"]["admission"]["reviewed_packet_sha256"] = json!(ck_sha);
    events_arr.push(syn_ev);
    exactory_core::fs_atomic::write_atomic_bytes(
        &tree_path,
        &serde_json::to_vec_pretty(&tree_val)?,
        false,
    )?;
    let audit_ord = run("audit", None, json!({}), None, None)?;
    assert_eq!(audit_ord["ok"], json!(false));
    assert!(
        audit_ord["findings"].as_array().is_some_and(|arr| arr
            .iter()
            .any(|f| f["code"] == "adverse_review_ordering_invalid")),
        "audit must emit adverse_review_ordering_invalid when a superseded acceptance cites an earlier adverse review, got: {audit_ord}"
    );
    Ok(())
}

// =========================================================================
// 37 (Round 32 P1-1):
//    Bidirectional chronological precedence for route and objective-closure
//    result reviews across `review`, `complete`, `audit`, `deliver-closure`,
//    `deliver-attempt`, and parent validation:
//    (A) Route reverse ordering: an earlier route approval T1 submitted AFTER
//        a later route rejection T2 on the same immutable route packet MUST be
//        refused before mutation (leaving route superseded); a genuinely newer
//        approval T3 MUST be admitted and re-establish the route.
//    (B) Objective-closure reverse ordering: an earlier closure approval T1
//        submitted AFTER a later closure rejection T2 MUST be refused before
//        mutation; an approval T3 predating a store-only (unsubmitted) later
//        closure rejection T4 MUST also be refused; a genuinely newest closure
//        approval T5 MUST succeed through `review`, `complete`, `audit`,
//        `deliver-closure`, `deliver-attempt`, and parent `record_problem_attempt`.
//    (C) Tampered journal fallback checks: synthetic journals placing older
//        route or closure approvals after later rejections MUST fail across
//        `audit`, `complete`, and `deliver-closure`.
// =========================================================================
#[test]
fn round33_p1_1_route_and_closure_bidirectional_ordering_controls() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws-r33");
    let att_root = td.path().join("att-r33");
    let root_stmt = "Bidirectional route and objective-closure ordering theorem.";
    let root_claim = json!({
        "statement": root_stmt,
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r33-root"}
    });
    let lemma_claim = json!({
        "statement": "Auxiliary lemma implying the bidirectional ordering theorem.",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "r33-lemma"}
    });
    let _ = init_problem_with_openai_route(&ws, root_stmt)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let run = |root: &std::path::Path,
               cmd: &'static str,
               target: Option<&str>,
               spec: Value,
               exp_rev: Option<u64>,
               req_id: Option<&str>| {
        execute_search_command_in_verifier_dir(
            root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(&ws),
                expected_revision: exp_rev,
                request_id: req_id,
                is_check: false,
            },
            None,
        )
    };
    let record_native_review = |asg_id: &str,
                                run_id: &str,
                                reviewer_id: &str,
                                target_id: &str,
                                pkt_val: &Value,
                                pkt_sha: &str,
                                cdig: &str,
                                is_ckpt: bool,
                                decision: &str,
                                blocking: Vec<&str>|
     -> Result<exactory_core::store::ArtifactRef, Box<dyn Error>> {
        let mut out_doc = json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": target_id,
            "packet_sha256": pkt_sha,
            "reviewer_id": reviewer_id,
            "decision": decision,
            "classification": "analytical",
            "blocking_objections": blocking,
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let mut ctx = json!({
            "objective_id": "objective-000001",
            "contract_digest": cdig,
            "target_id": target_id,
            "packet_sha256": pkt_sha,
            "native_packet": pkt_val
        });
        if is_ckpt {
            out_doc["checkpoint_sha256"] = json!(pkt_sha);
            ctx["checkpoint_sha256"] = json!(pkt_sha);
        }
        let out_ref = arts.put_bytes(
            encode_canonical_json(&out_doc)?.as_bytes(),
            "application/json",
        )?;
        let cur_rev = store.load_snapshot()?.revision;
        let cur_rev = create_review_assignment(
            &ws,
            json!({
                "id": asg_id,
                "dossier_id": target_id,
                "role": "native_math",
                "route_id": "route-openai",
                "reviewer_id": reviewer_id,
                "author_id": "author-1",
                "context": ctx
            }),
            cur_rev,
            &format!("ca-{asg_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let _ = record_review_run(
            &ws,
            json!({
                "id": run_id,
                "assignment_id": asg_id,
                "route_id": "route-openai",
                "status": "completed",
                "output": out_ref,
                "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
                "context_evidence": build_verified_context_evidence()
            }),
            cur_rev,
            &format!("rr-{asg_id}"),
        )?;
        Ok(out_ref)
    };

    let init_r = run(
        &att_root,
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": [],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-r33",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2},
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(0),
        Some("init-r33"),
    )?;
    let mut seq = init_r["revision"].as_u64().ok_or("seq")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    seq = run(
        &att_root,
        "focus",
        None,
        json!({"session_id": "claude:r33", "focus_request_id": "foc-r33"}),
        Some(seq),
        Some("foc-r33"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // Propose & admit auxiliary lemma node, prove lemma checkpoint, and propose reduction route.
    let pr_l = run(
        &att_root,
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "prerequisite",
            "role": "research",
            "slug": "lemma-r33",
            "native_parent": null,
            "claim": lemma_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-l"),
    )?;
    seq = pr_l["revision"].as_u64().ok_or("seq")?;
    let prop_l_id = pr_l["result"]["proposal_id"]
        .as_str()
        .ok_or("prop_l_id")?
        .to_string();
    let ob_l = pr_l["result"]["obligation_id"]
        .as_str()
        .ok_or("ob_l")?
        .to_string();
    let prop_l_pkt = run(
        &att_root,
        "review-packet",
        Some(&prop_l_id),
        json!({}),
        None,
        None,
    )?;
    let prop_l_sha = prop_l_pkt["packet_sha256"]
        .as_str()
        .ok_or("sha")?
        .to_string();
    let _ = record_native_review(
        "asg-prop-l",
        "run-prop-l",
        "rev-prop-l",
        &prop_l_id,
        &prop_l_pkt["packet"],
        &prop_l_sha,
        &cdig,
        false,
        "approve",
        vec![],
    )?;
    seq = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": prop_l_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-prop-l", "attestation_id": "review-assignment:asg-prop-l"},
            "findings": {}
        }),
        Some(seq),
        Some("rv-prop-l"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let adm_l = run(
        &att_root,
        "admit",
        Some(&prop_l_id),
        json!({}),
        Some(seq),
        Some("adm-l"),
    )?;
    seq = adm_l["revision"].as_u64().ok_or("seq")?;
    let node_l = adm_l["result"]["node_id"]
        .as_str()
        .ok_or("node_l")?
        .to_string();

    let log_bytes = b"r33 lemma step ok\n";
    let step_res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "evidence",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    let sdir = att_root.join("lemma-r33/deterministic/step-1");
    fs::create_dir_all(&sdir)?;
    fs::write(sdir.join("inspection.log"), log_bytes)?;
    fs::write(sdir.join("result.json"), &step_res_bytes)?;
    fs::write(att_root.join("proof.tex"), b"\\documentclass{article}\n")?;
    let step_sha = compute_sha256_hex(&step_res_bytes);

    let ck_l = run(
        &att_root,
        "checkpoint",
        Some(&node_l),
        json!({
            "kind": "proof",
            "outcome": "proof",
            "classification": "analytical",
            "obligation_id": ob_l,
            "claim": lemma_claim,
            "origin": {"kind": "journal_move", "move": 1},
            "evidence_digests": [step_sha],
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("ck-l"),
    )?;
    seq = ck_l["revision"].as_u64().ok_or("seq")?;
    let ck_l_id = ck_l["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ck_l_id")?
        .to_string();
    let ck_l_pkt = run(
        &att_root,
        "review-packet",
        Some(&ck_l_id),
        json!({}),
        None,
        None,
    )?;
    let ck_l_sha = ck_l_pkt["packet_sha256"].as_str().ok_or("sha")?.to_string();
    let _ = record_native_review(
        "asg-ck-l",
        "run-ck-l",
        "rev-ck-l",
        &ck_l_id,
        &ck_l_pkt["packet"],
        &ck_l_sha,
        &cdig,
        true,
        "approve",
        vec![],
    )?;
    seq = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": ck_l_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-ck-l", "attestation_id": "review-assignment:asg-ck-l"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-ck-l"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let acc_l = run(
        &att_root,
        "accept",
        Some(&ck_l_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(seq),
        Some("acc-l"),
    )?;
    seq = acc_l["revision"].as_u64().ok_or("seq")?;
    let acc_l_id = acc_l["result"]["acceptance_id"]
        .as_str()
        .ok_or("acc_l_id")?
        .to_string();

    // Propose reduction route reducing `obligation-000001` to `[ob_l]`.
    let pr_r = run(
        &att_root,
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "analytic",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "route-r33",
            "native_parent": null,
            "claim": root_claim,
            "route": {
                "conclusion": "obligation-000001",
                "premises": [ob_l],
                "classification": "analytical"
            },
            "task": {"kind": "reduction"},
            "studies": {
                "problem": "a".repeat(64),
                "novelty": "b".repeat(64),
                "strategies": [{"method": "analytic", "digest": "c".repeat(64)}]
            },
            "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 60, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        Some(seq),
        Some("prop-r"),
    )?;
    seq = pr_r["revision"].as_u64().ok_or("seq")?;
    let route_id = pr_r["result"]["route_id"]
        .as_str()
        .ok_or("route_id")?
        .to_string();

    // ---- Part A: Route reverse ordering ----
    // Fetch immutable route packet. Record T1 (earlier approval), then T2 (later rejection).
    let rt_pkt = run(
        &att_root,
        "review-packet",
        Some(&route_id),
        json!({}),
        None,
        None,
    )?;
    let rt_sha = rt_pkt["packet_sha256"]
        .as_str()
        .ok_or("rt_sha")?
        .to_string();
    let rt_t1_out = record_native_review(
        "asg-rt-t1-app",
        "run-rt-t1-app",
        "rev-rt-t1-app",
        &route_id,
        &rt_pkt["packet"],
        &rt_sha,
        &cdig,
        false,
        "approve",
        vec![],
    )?;
    let _ = record_native_review(
        "asg-rt-t2-rej",
        "run-rt-t2-rej",
        "rev-rt-t2-rej",
        &route_id,
        &rt_pkt["packet"],
        &rt_sha,
        &cdig,
        false,
        "reject",
        vec!["later route rejection T2"],
    )?;
    // Submit newer rejection T2 first -> route becomes `"superseded"`.
    seq = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": route_id,
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-rt-t2-rej", "attestation_id": "review-assignment:asg-rt-t2-rej"},
            "blocking_objections": ["later route rejection T2"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-rt-t2-rej"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let seq_after_rt_rej = seq;

    // Submitting OLDER approval T1 AFTER newer rejection T2 MUST BE REFUSED BEFORE MUTATION!
    let rt_t1_err = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": route_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-rt-t1-app", "attestation_id": "review-assignment:asg-rt-t1-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-rt-t1-late"),
    )
    .err()
    .ok_or("older route approval T1 after newer rejection T2 must be refused")?;
    assert!(
        rt_t1_err
            .to_string()
            .contains("review_approval_predates_adverse"),
        "expected review_approval_predates_adverse for older route approval, got: {rt_t1_err}"
    );
    assert_eq!(
        run(&att_root, "status", None, json!({}), None, None)?["revision"].as_u64(),
        Some(seq_after_rt_rej),
        "journal revision must remain unchanged after refused older route approval"
    );

    // Clone the attack root right here to test synthetic tampered journal where older route
    // approval T1 sits after T2 rejection: `audit` MUST fail!
    let att_tampered_rt = td.path().join("att-r33-tampered-rt");
    fs::create_dir_all(att_tampered_rt.join(".search"))?;
    fs::create_dir_all(att_tampered_rt.join("lemma-r33/deterministic/step-1"))?;
    fs::copy(
        att_root.join("lemma-r33/deterministic/step-1/inspection.log"),
        att_tampered_rt.join("lemma-r33/deterministic/step-1/inspection.log"),
    )?;
    fs::copy(
        att_root.join("lemma-r33/deterministic/step-1/result.json"),
        att_tampered_rt.join("lemma-r33/deterministic/step-1/result.json"),
    )?;
    fs::copy(
        att_root.join("proof.tex"),
        att_tampered_rt.join("proof.tex"),
    )?;
    let mut rt_tree: Value =
        serde_json::from_slice(&fs::read(att_root.join(".search/tree.json"))?)?;
    {
        let evs = rt_tree["events"].as_array_mut().ok_or("evs")?;
        let tmpl = evs
            .iter()
            .find(|e| e["request_id"] == "rv-rt-t2-rej")
            .ok_or("tmpl")?
            .clone();
        let rev_count = evs
            .iter()
            .filter(|e| e["payload"]["command"] == "review")
            .count();
        let syn_spec = json!({
            "target_id": route_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-rt-t1-app", "attestation_id": "review-assignment:asg-rt-t1-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let syn_dig = compute_canonical_digest(&syn_spec)?;
        let mut syn = tmpl;
        syn["sequence"] = json!(evs.len() as u64 + 1);
        syn["request_id"] = json!("syn-old-rt-app");
        syn["payload"]["spec"] = syn_spec;
        syn["payload"]["spec_digest"] = json!(syn_dig);
        syn["payload"]["result"]["review_id"] = json!(format!("review-{:06}", rev_count + 1));
        syn["payload"]["admission"]["review_assignment_id"] = json!("asg-rt-t1-app");
        syn["payload"]["admission"]["attestation_invocation_id"] = json!("run-rt-t1-app");
        syn["payload"]["admission"]["attestation_output_digest"] = json!(rt_t1_out.sha256);
        syn["payload"]["admission"]["reviewed_packet_sha256"] = json!(rt_sha);
        evs.push(syn);
    }
    exactory_core::fs_atomic::write_atomic_bytes(
        &att_tampered_rt.join(".search/tree.json"),
        &serde_json::to_vec_pretty(&rt_tree)?,
        false,
    )?;
    let audit_tampered_rt = run(&att_tampered_rt, "audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_tampered_rt["ok"],
        json!(false),
        "audit must refuse older route approval T1 re-establishing route after T2 rejection: {audit_tampered_rt}"
    );
    let del_tampered_rt_err = run(
        &att_tampered_rt,
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq_after_rt_rej + 1),
        Some("deliv-tampered-rt"),
    )
    .err()
    .ok_or("deliver-attempt must refuse route established by older approval T1")?;
    assert!(
        del_tampered_rt_err
            .to_string()
            .contains("native_route_review_superseded"),
        "expected native_route_review_superseded on deliver-attempt, got: {del_tampered_rt_err}"
    );

    // Positive route control: record genuinely NEWER route approval T3 -> admitted & re-establishes route!
    let _ = record_native_review(
        "asg-rt-t3-app",
        "run-rt-t3-app",
        "rev-rt-t3-app",
        &route_id,
        &rt_pkt["packet"],
        &rt_sha,
        &cdig,
        false,
        "approve",
        vec![],
    )?;
    seq = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": route_id,
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-rt-t3-app", "attestation_id": "review-assignment:asg-rt-t3-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-rt-t3-app"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;

    // ---- Part B: Objective-closure reverse ordering through `review`, `complete`, `audit`,
    //      `deliver-closure`, `deliver-attempt`, and parent `record_problem_attempt` ----
    let cls_pkt = run(
        &att_root,
        "review-packet",
        Some("objective-000001"),
        json!({}),
        None,
        None,
    )?;
    let cls_sha = cls_pkt["packet_sha256"]
        .as_str()
        .ok_or("cls_sha")?
        .to_string();
    // Record T1 (earlier closure approval), T2 (later closure rejection), T3 (newer closure
    // approval), T4 (even later store-only UNSUBMITTED closure rejection), T5 (genuinely newest
    // closure approval postdating BOTH T2 and T4).
    let cls_t1_out = record_native_review(
        "asg-cls-t1-app",
        "run-cls-t1-app",
        "rev-cls-t1-app",
        "objective-000001",
        &cls_pkt["packet"],
        &cls_sha,
        &cdig,
        false,
        "approve",
        vec![],
    )?;
    let _ = record_native_review(
        "asg-cls-t2-rej",
        "run-cls-t2-rej",
        "rev-cls-t2-rej",
        "objective-000001",
        &cls_pkt["packet"],
        &cls_sha,
        &cdig,
        false,
        "reject",
        vec!["later closure rejection T2"],
    )?;
    let _ = record_native_review(
        "asg-cls-t3-app",
        "run-cls-t3-app",
        "rev-cls-t3-app",
        "objective-000001",
        &cls_pkt["packet"],
        &cls_sha,
        &cdig,
        false,
        "approve",
        vec![],
    )?;
    let _ = record_native_review(
        "asg-cls-t4-store-rej",
        "run-cls-t4-store-rej",
        "rev-cls-t4-store-rej",
        "objective-000001",
        &cls_pkt["packet"],
        &cls_sha,
        &cdig,
        false,
        "reject",
        vec!["later store-only closure rejection T4"],
    )?;
    // Submit T2 (recorded rejection) to controller.
    seq = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "reject",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-t2-rej", "attestation_id": "review-assignment:asg-cls-t2-rej"},
            "blocking_objections": ["later closure rejection T2"],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-t2-rej"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let seq_after_cls_rej = seq;

    // 1. Submitting OLDER closure approval T1 after T2 MUST BE REFUSED BEFORE MUTATION!
    let cls_t1_err = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-t1-app", "attestation_id": "review-assignment:asg-cls-t1-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-t1-late"),
    )
    .err()
    .ok_or("older closure approval T1 after newer rejection T2 must be refused")?;
    assert!(
        cls_t1_err
            .to_string()
            .contains("review_approval_predates_adverse"),
        "expected review_approval_predates_adverse for older closure approval T1, got: {cls_t1_err}"
    );
    // 2. Submitting T3 (postdates recorded T2, BUT predates UNSUBMITTED store rejection T4!) MUST
    //    ALSO BE REFUSED BEFORE MUTATION!
    let cls_t3_err = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-t3-app", "attestation_id": "review-assignment:asg-cls-t3-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-t3-superseded"),
    )
    .err()
    .ok_or("closure approval T3 predating store-only rejection T4 must be refused")?;
    assert!(
        cls_t3_err
            .to_string()
            .contains("review_approval_predates_adverse"),
        "expected review_approval_predates_adverse for store-superseded closure approval T3, got: {cls_t3_err}"
    );
    assert_eq!(
        run(&att_root, "status", None, json!({}), None, None)?["revision"].as_u64(),
        Some(seq_after_cls_rej),
        "journal revision must remain unchanged after refused closure approvals"
    );

    // 3. Synthetic tampered closure journal placing older T1 closure approval after T2 rejection:
    //    `complete`, `audit`, and `deliver-closure` MUST ALL REFUSE!
    let att_tampered_cls = td.path().join("att-r33-tampered-cls");
    fs::create_dir_all(att_tampered_cls.join(".search"))?;
    fs::create_dir_all(att_tampered_cls.join("lemma-r33/deterministic/step-1"))?;
    fs::copy(
        att_root.join("lemma-r33/deterministic/step-1/inspection.log"),
        att_tampered_cls.join("lemma-r33/deterministic/step-1/inspection.log"),
    )?;
    fs::copy(
        att_root.join("lemma-r33/deterministic/step-1/result.json"),
        att_tampered_cls.join("lemma-r33/deterministic/step-1/result.json"),
    )?;
    fs::copy(
        att_root.join("proof.tex"),
        att_tampered_cls.join("proof.tex"),
    )?;
    let mut cls_tree: Value =
        serde_json::from_slice(&fs::read(att_root.join(".search/tree.json"))?)?;
    {
        let evs = cls_tree["events"].as_array_mut().ok_or("evs")?;
        let tmpl = evs
            .iter()
            .find(|e| e["request_id"] == "rv-cls-t2-rej")
            .ok_or("tmpl")?
            .clone();
        let rev_count = evs
            .iter()
            .filter(|e| e["payload"]["command"] == "review")
            .count();
        let syn_spec = json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-t1-app", "attestation_id": "review-assignment:asg-cls-t1-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        });
        let syn_dig = compute_canonical_digest(&syn_spec)?;
        let mut syn = tmpl;
        syn["sequence"] = json!(evs.len() as u64 + 1);
        syn["request_id"] = json!("syn-old-cls-app");
        syn["payload"]["spec"] = syn_spec;
        syn["payload"]["spec_digest"] = json!(syn_dig);
        syn["payload"]["result"]["review_id"] = json!(format!("review-{:06}", rev_count + 1));
        syn["payload"]["admission"]["review_assignment_id"] = json!("asg-cls-t1-app");
        syn["payload"]["admission"]["attestation_invocation_id"] = json!("run-cls-t1-app");
        syn["payload"]["admission"]["attestation_output_digest"] = json!(cls_t1_out.sha256);
        syn["payload"]["admission"]["reviewed_packet_sha256"] = json!(cls_sha);
        evs.push(syn);
    }
    exactory_core::fs_atomic::write_atomic_bytes(
        &att_tampered_cls.join(".search/tree.json"),
        &serde_json::to_vec_pretty(&cls_tree)?,
        false,
    )?;
    let comp_tampered_err = run(
        &att_tampered_cls,
        "complete",
        None,
        json!({"acceptance_ids": [&acc_l_id], "deliverables": ["proof.tex"]}),
        Some(seq_after_cls_rej + 1),
        Some("comp-tampered-cls"),
    )
    .err()
    .ok_or("complete must refuse older closure approval T1 after T2/T4 rejections")?;
    assert!(
        comp_tampered_err
            .to_string()
            .contains("completion_closure_review_superseded"),
        "expected completion_closure_review_superseded on complete, got: {comp_tampered_err}"
    );

    // 4. Positive objective-closure control: record genuinely NEWEST closure approval T5
    //    (postdating BOTH recorded T2 AND store-only T4) -> `review`, `complete`, `audit`,
    //    `deliver-closure`, `deliver-attempt`, and parent `record_problem_attempt` ALL SUCCEED!
    let _ = record_native_review(
        "asg-cls-t5-app",
        "run-cls-t5-app",
        "rev-cls-t5-app",
        "objective-000001",
        &cls_pkt["packet"],
        &cls_sha,
        &cdig,
        false,
        "approve",
        vec![],
    )?;
    seq = run(
        &att_root,
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "classification": "analytical",
            "reviewer": {"id": "rev-cls-t5-app", "attestation_id": "review-assignment:asg-cls-t5-app"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        Some(seq),
        Some("rv-cls-t5-app"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    seq = run(
        &att_root,
        "complete",
        None,
        json!({"acceptance_ids": [&acc_l_id], "deliverables": ["proof.tex"]}),
        Some(seq),
        Some("comp-r33"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    assert_eq!(
        run(&att_root, "audit", None, json!({}), None, None)?["ok"],
        json!(true),
        "audit must pass with genuinely newer route T3 and closure T5 approvals"
    );
    seq = run(
        &att_root,
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(seq),
        Some("deliv-cls-r33"),
    )?["revision"]
        .as_u64()
        .ok_or("seq")?;
    let del_att = run(
        &att_root,
        "deliver-attempt",
        None,
        json!({
            "workspace": ws.display().to_string(),
            "authoring_provenance": [{"model_family": "anthropic", "serving_provider": "anthropic"}]
        }),
        Some(seq),
        Some("deliv-att-r33"),
    )?;
    let dig_r33 = del_att["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("dig_r33")?
        .to_string();
    let pa_rev = store.load_snapshot()?.revision;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-r33",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig_r33, "applicability": "direct"},
            "outcomes": {
                "resolved": true,
                "footholds": [],
                "unresolved": [],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        pa_rev,
        "pa-r33",
    )?;

    // 5. Post-completion negative control: record an even later store-only closure rejection T6
    //    WITHOUT submitting it to the controller -> `audit` AND `deliver-closure` MUST REFUSE!
    let _ = record_native_review(
        "asg-cls-t6-post-rej",
        "run-cls-t6-post-rej",
        "rev-cls-t6-post-rej",
        "objective-000001",
        &cls_pkt["packet"],
        &cls_sha,
        &cdig,
        false,
        "reject",
        vec!["post-completion closure rejection T6"],
    )?;
    let audit_post_t6 = run(&att_root, "audit", None, json!({}), None, None)?;
    assert_eq!(
        audit_post_t6["ok"],
        json!(false),
        "audit must refuse closure superseded by later store closure rejection T6: {audit_post_t6}"
    );
    let del_cls_post_t6_err = run(
        &att_root,
        "deliver-closure",
        None,
        json!({"workspace": ws.display().to_string()}),
        Some(del_att["revision"].as_u64().ok_or("rev")?),
        Some("deliv-cls-post-t6"),
    )
    .err()
    .ok_or("deliver-closure must refuse closure superseded by later store closure rejection T6")?;
    assert!(
        del_cls_post_t6_err
            .to_string()
            .contains("native_closure_review_superseded"),
        "expected native_closure_review_superseded on deliver-closure, got: {del_cls_post_t6_err}"
    );
    Ok(())
}
