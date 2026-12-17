#![forbid(unsafe_code)]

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
    LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest, StepVerifyKind, compute_claim_identity,
    execute_search_command_in_verifier_dir, verify_attack_step_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness, init_problem_workspace, record_problem_attempt,
    record_problem_statement,
};
use exactory_core::problem_v7::validate_auxiliary_claims_in_verifier_dir;
use exactory_core::research::{
    record_checkpoint, record_cycle, record_cycle_assessment, record_reading,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{
    ArtifactRef, ResearchStore, compute_canonical_digest, encode_canonical_json,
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
            obj.insert("blocking_objections".into(), json!([]));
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
        "native_review_output_mismatch",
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
    let rec_rev = st_rec.mutate_serialized("test.seed_rec", json!({}), "srec", |tx, _| {
        tx.put_record("cycle", "cyc-1", cyc_rec.clone())?;
        tx.put_record("cycle_plan", "plan-orig", p1_rec.clone())?;
        tx.put_record("cycle_plan", "plan-alt-cycle", p2_rec.clone())?;
        tx.put_record("execution_admission", "adm-1", adm_rec.clone())?;
        tx.put_record("execution_binding", "adm-1", bind_rec.clone())?;
        tx.put_record("execution_prelaunch", "adm-1", sealed_sub_pre.clone())?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rec_rev")?;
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
        let make_pre = || {
            let mut p = json!({
                "id": "adm-1",
                "admission_id": "adm-1",
                "cycle_id": "cyc-1",
                "binding_digest": bind_dig,
                "run_id": run_id,
                "generation_id": "gen-1",
                "request_id": "req-own-1",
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
            "admission_id": "adm-1",
            "generation_id": "gen-1",
            "status": "claimed"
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
                        claim: Value,
                        expected_err: Option<&str>|
         -> TestResult {
            let rev =
                st.mutate_serialized("test.seed", json!({}), &format!("s-{label}"), |tx, _| {
                    tx.put_record("execution_admission", "adm-1", adm.clone())?;
                    tx.put_record("execution_binding", "adm-1", bind.clone())?;
                    tx.put_record("execution_prelaunch", "adm-1", pre.clone())?;
                    tx.put_record("execution_request_claim", "req-own-1", claim.clone())?;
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
            own_claim.clone(),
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
            own_claim.clone(),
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
            own_claim.clone(),
            Some("prelaunch_protocol_invalid"),
        )?;

        // Negative 4: execution_request_claim owned by a different admission!
        let foreign_claim = json!({
            "id": "req-own-1",
            "admission_id": "adm-FOREIGN",
            "generation_id": "gen-foreign",
            "status": "claimed"
        });
        run_case(
            "foreign-claim",
            adm_ok.clone(),
            bind_ok.clone(),
            make_pre(),
            foreign_claim.clone(),
            Some("execution_request_claim_mismatch"),
        )?;
        // Foreign claim MUST remain untouched after refused reconciliation!
        let still_foreign = st
            .load_snapshot()?
            .get_record("execution_request_claim", "req-own-1")
            .ok_or("foreign claim")?
            .clone();
        assert_eq!(still_foreign["status"], json!("claimed"));
        assert_eq!(still_foreign["admission_id"], json!("adm-FOREIGN"));

        // Positive control: intact admission, binding, prelaunch, and own claim reconcile cleanly!
        run_case("ok", adm_ok, bind_ok, make_pre(), own_claim, None)?;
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

    // Part A (P1-3): work record keyed at v2 (`arxiv:2402.55555v2`) with explicit `version_id: v1`
    // MUST NOT authorize a v2 source (`src-v2-via-key`) inside a v1 reading inspection!
    let mut rev = store.mutate_serialized("test.seed_p13", json!({}), "sp13", |tx, _| {
        tx.put_record(
            "work",
            "arxiv:2402.55555v2",
            json!({
                "id": "arxiv:2402.55555v2",
                "version_id": "arxiv:2402.55555v1"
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
            "src-v2-via-key",
            json!({
                "id": "src-v2-via-key",
                "work_id": "arxiv:2402.55555v2",
                "version_id": "arxiv:2402.55555v2",
                "text": txt_art
            }),
        )?;
        // Also seed OpenAlex work for Part B (P1-4 real DOI-bridged import_fulltext_file).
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
            obj.insert("blocking_objections".into(), json!([]));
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
    let _ = run(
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

    // Baseline audit passes while all tracked Lean and ancillary files remain untouched.
    let run_audit = || read_cmd("audit", None);
    let audit_ok = run_audit()?;
    assert_eq!(
        audit_ok["ok"],
        json!(true),
        "clean Lean step with ancillary file and nested package must pass audit: {audit_ok}"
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
