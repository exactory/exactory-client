#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, DeclaredOutputSpec, RunBindingRequest, RunExperimentOptions,
    RunOutputEntry, bind_experiment_run_request, record_cycle_plan, record_execution_admission,
    run_admitted_experiment, serve_colab_once,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, SearchCommandRequest, StepVerifyKind, compute_claim_identity,
    execute_search_command, is_native_acceptance_eligible_for_credit, is_native_attempt_resolved,
    verify_attack_step_in_verifier_dir,
};
use exactory_core::problem::{
    assess_problem_post_readiness, init_problem_workspace, record_problem_attempt,
    record_problem_statement,
};
use exactory_core::research::{
    evaluate_research_gate, record_cycle, record_cycle_assessment, record_reading,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::store::{ResearchStore, compute_canonical_digest, encode_canonical_json};
use serde_json::{Value, json};
use tempfile::tempdir;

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
            "slug": "round18-ws",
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
            "title": "Round 18 target",
            "area": "math.CO",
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
    rev = set_review_budget(ws, Some(256), "round18 budget", rev, "p-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        ws,
        json!({
            "id": "probe-openai",
            "route_id": "route-openai",
            "status": "completed",
            "allowed_control": "allow-r18",
            "evidence_control": "evid-r18",
            "observed_text": "allow-r18 evid-r18",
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
            "scope": {"kind": "named", "name": "round18_regression"}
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

struct AttestedReviewArgs<'a> {
    review_role: &'a str,
    target_id: &'a str,
    contract_digest: &'a str,
    tag: &'a str,
}

fn record_attested_review(
    attack_root: &Path,
    ws: &Path,
    ws_rev: &mut u64,
    tree_rev: &mut u64,
    args: &AttestedReviewArgs<'_>,
) -> Result<String, Box<dyn Error>> {
    let review_role = args.review_role;
    let target_id = args.target_id;
    let contract_digest = args.contract_digest;
    let tag = args.tag;
    let pkt = execute_search_command(
        attack_root,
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
    let pkt_sha = pkt["checkpoint_sha256"]
        .as_str()
        .or_else(|| pkt["packet_sha256"].as_str())
        .ok_or("missing packet digest")?
        .to_string();
    let objective_id = pkt["objective_id"]
        .as_str()
        .ok_or("missing objective_id")?
        .to_string();
    let asg_id = format!("asg-{tag}");
    let run_id = format!("run-{tag}");
    let reviewer_id = format!("rev-{tag}");
    let is_ckpt = target_id.starts_with("checkpoint-");
    let mut out_doc = json!({
        "decision": "approve",
        "objective_id": objective_id,
        "contract_digest": contract_digest,
        "target_id": target_id,
        "packet_sha256": pkt_sha,
        "reviewer_id": reviewer_id,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    if is_ckpt {
        out_doc["checkpoint_sha256"] = json!(pkt_sha);
    }
    if review_role == "route" {
        out_doc["classification"] = json!("analytical");
    }
    let store = ResearchStore::open(ws, false)?;
    let out_ref = store.build_artifact_store().put_bytes(
        encode_canonical_json(&out_doc)?.as_bytes(),
        "application/json",
    )?;
    let mut ctx = json!({
        "objective_id": objective_id,
        "contract_digest": contract_digest,
        "target_id": target_id,
        "packet_sha256": pkt_sha,
        "native_packet": pkt["packet"]
    });
    if is_ckpt {
        ctx["checkpoint_sha256"] = json!(pkt_sha);
    }
    let assignment_role = if review_role == "proposal" {
        "native_math"
    } else {
        "result"
    };
    let review_kind = if review_role == "proposal" {
        "proposal"
    } else {
        "result"
    };
    *ws_rev = create_review_assignment(
        ws,
        json!({
            "id": asg_id,
            "dossier_id": target_id,
            "role": assignment_role,
            "route_id": "route-openai",
            "reviewer_id": reviewer_id,
            "author_id": "author-1",
            "context": ctx
        }),
        *ws_rev,
        &format!("ca-{tag}"),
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
        &format!("rr-{tag}"),
    )?["revision"]
        .as_u64()
        .ok_or("ws_rev")?;
    let rev_res = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": target_id,
                "kind": review_kind,
                "decision": "approve",
                "reviewer": {"id": reviewer_id, "attestation_id": format!("review-assignment:{asg_id}")},
                "findings": {"openness": {"outcome": "supported_open"}}
            }),
            workspace_root: Some(ws),
            expected_revision: Some(*tree_rev),
            request_id: Some(&format!("tr-{tag}")),
            is_check: false,
        },
    )?;
    *tree_rev = rev_res["revision"].as_u64().ok_or("tree_rev")?;
    Ok(asg_id)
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

// =========================================================================
// 1 (P0-1): Well-founded 3-valued semantics on Astra's exact 4-obligation
// non-monotone counterexample system, invariant under obligation count and
// allocation order, consistent across controller and parent delivery.
// =========================================================================
#[test]
fn round18_p0_1_well_founded_order_invariance_and_four_obligation_example() -> TestResult {
    struct FourObOutcome {
        summary: Value,
        oa: String,
        ob: String,
        oc: String,
        od: String,
    }
    fn run_four_ob_scenario(
        include_extra_e: bool,
        reverse_sub_order: bool,
    ) -> Result<FourObOutcome, Box<dyn Error>> {
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let att = td.path().join("att");
        seed_study_blobs(&att)?;
        let stmt_a = "For every positive integer n >= 1, well-founded target obligation A(n) holds uniformly.";
        let stmt_b = "For every positive integer n >= 1, well-founded helper obligation B(n) holds uniformly.";
        let stmt_c = "For every positive integer n >= 1, well-founded helper obligation C(n) holds uniformly.";
        let stmt_d = "For every positive integer n >= 1, well-founded helper obligation D(n) holds uniformly.";
        let stmt_e =
            "For every positive integer n >= 1, unrelated extra obligation E(n) holds uniformly.";
        let mut ws_rev = init_problem_with_openai_route(&ws, stmt_a)?;
        let run_t = |cmd: &str, tgt: Option<&str>, spec: Value, rev: Option<u64>, req: &str| {
            execute_search_command(
                &att,
                &SearchCommandRequest {
                    command: cmd,
                    target: tgt,
                    spec,
                    workspace_root: Some(&ws),
                    expected_revision: rev,
                    request_id: Some(req),
                    is_check: false,
                },
            )
        };
        let init_r = run_t(
            "init",
            None,
            build_contract("n-a", stmt_a, "reviewed"),
            None,
            "init",
        )?;
        let mut trev = init_r["revision"].as_u64().ok_or("trev")?;
        let cdig = init_r["result"]["contract_digest"]
            .as_str()
            .ok_or("cdig")?
            .to_string();

        let claim_a = build_claim(stmt_a, "round18_regression", "reviewed");
        let claim_b = build_claim(stmt_b, "ob_b", "reviewed");
        let claim_c = build_claim(stmt_c, "ob_c", "reviewed");
        let claim_d = build_claim(stmt_d, "ob_d", "reviewed");
        let claim_e = build_claim(stmt_e, "ob_e", "reviewed");

        let mut propose_ob = |slug: &str,
                              claim: Value,
                              parent: Option<&str>,
                              tag: &str|
         -> Result<(String, String), Box<dyn Error>> {
            let pr = run_t(
                "propose",
                None,
                build_proposal("direct", slug, claim, parent, None),
                Some(trev),
                &format!("p-{tag}"),
            )?;
            trev = pr["revision"].as_u64().ok_or("trev")?;
            let pid = pr["result"]["proposal_id"]
                .as_str()
                .ok_or("pid")?
                .to_string();
            let oid = pr["result"]["obligation_id"]
                .as_str()
                .ok_or("oid")?
                .to_string();
            let _ = record_attested_review(
                &att,
                &ws,
                &mut ws_rev,
                &mut trev,
                &AttestedReviewArgs {
                    review_role: "proposal",
                    target_id: &pid,
                    contract_digest: &cdig,
                    tag: &format!("rp-{tag}"),
                },
            )?;
            let adm = run_t(
                "admit",
                Some(&pid),
                json!({}),
                Some(trev),
                &format!("adm-{tag}"),
            )?;
            trev = adm["revision"].as_u64().ok_or("trev")?;
            let nid = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
            Ok((nid, oid))
        };

        let (nid_a, oid_a) = propose_ob("n-a", claim_a.clone(), None, "a")?;
        let (nid_b, oid_b, nid_c, oid_c, nid_d, oid_d) = if reverse_sub_order {
            let (nd, od) = propose_ob("n-d", claim_d.clone(), Some(&nid_a), "d")?;
            let (nc, oc) = propose_ob("n-c", claim_c.clone(), Some(&nid_a), "c")?;
            let (nb, ob) = propose_ob("n-b", claim_b.clone(), Some(&nid_a), "b")?;
            (nb, ob, nc, oc, nd, od)
        } else {
            let (nb, ob) = propose_ob("n-b", claim_b.clone(), Some(&nid_a), "b")?;
            let (nc, oc) = propose_ob("n-c", claim_c.clone(), Some(&nid_a), "c")?;
            let (nd, od) = propose_ob("n-d", claim_d.clone(), Some(&nid_a), "d")?;
            (nb, ob, nc, oc, nd, od)
        };
        let extra_e = if include_extra_e {
            Some(propose_ob("n-e", claim_e.clone(), Some(&nid_a), "e")?)
        } else {
            None
        };
        let (nid_a2, _) = propose_ob("n-a2", claim_a.clone(), Some(&nid_a), "a2")?;
        let (nid_c2, _) = propose_ob("n-c2", claim_c.clone(), Some(&nid_a), "c2")?;
        let (nid_d2, _) = propose_ob("n-d2", claim_d.clone(), Some(&nid_a), "d2")?;

        let mut accept_on_node = |trev: &mut u64,
                                  nid: &str,
                                  slug: &str,
                                  oid: &str,
                                  claim: &Value,
                                  outcome: &str,
                                  deps: &[&str],
                                  tag: &str|
         -> Result<String, Box<dyn Error>> {
            let ev_sha = write_reviewed_step_evidence(&att, slug, &format!("step-{tag}"))?;
            let ck = run_t(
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
                Some(*trev),
                &format!("ck-{tag}"),
            )?;
            *trev = ck["revision"].as_u64().ok_or("trev")?;
            let cid = ck["result"]["checkpoint_id"]
                .as_str()
                .ok_or("cid")?
                .to_string();
            ws_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
            let _ = record_attested_review(
                &att,
                &ws,
                &mut ws_rev,
                trev,
                &AttestedReviewArgs {
                    review_role: "result",
                    target_id: &cid,
                    contract_digest: &cdig,
                    tag: &format!("rc-{tag}"),
                },
            )?;
            let acc = run_t(
                "accept",
                Some(&cid),
                json!({
                    "outcome": outcome,
                    "classification": "analytical",
                    "standard": "reviewed",
                    "dependency_ids": deps
                }),
                Some(*trev),
                &format!("acc-{tag}"),
            )?;
            *trev = acc["revision"].as_u64().ok_or("trev")?;
            Ok(acc["result"]["acceptance_id"]
                .as_str()
                .ok_or("aid")?
                .to_string())
        };
        let begin_and_retreat =
            |trev: &mut u64, nid: &str, do_begin: bool, tag: &str| -> Result<(), Box<dyn Error>> {
                if do_begin {
                    *trev = run_t(
                        "begin",
                        Some(nid),
                        json!({"move": 1, "author_id": "author-1"}),
                        Some(*trev),
                        &format!("beg-{tag}"),
                    )?["revision"]
                        .as_u64()
                        .ok_or("trev")?;
                } else {
                    *trev = run_t(
                        "retreat",
                        Some(nid),
                        json!({"criterion_id":"switch methods","reason": "switch node"}),
                        Some(*trev),
                        &format!("ret-{tag}"),
                    )?["revision"]
                        .as_u64()
                        .ok_or("trev")?;
                }
                Ok(())
            };

        // Real sequential math_search commands exercising the alternating 3-step cascade:
        // pf(A), pf(C), pf(D) -> cex(A) <- [pf(C)] -> cex(C) <- [pf(D)] -> cex(D) <- [].
        // Each step flips downstream obligations deterministically under WFS:
        // After cex(A): A conflicted, C proved, D proved.
        // After cex(C): D proved, C conflicted, cex(A) defeated -> A proved!
        // After cex(D): D conflicted -> cex(C) defeated -> C proved -> cex(A) reactivated -> A conflicted!
        // Plus pf(B) independent control!
        begin_and_retreat(&mut trev, &nid_d, true, "d")?;
        let pf_d = accept_on_node(
            &mut trev,
            &nid_d,
            "n-d",
            &oid_d,
            &claim_d,
            "proof",
            &[],
            "pf-d",
        )?;
        begin_and_retreat(&mut trev, &nid_d, false, "d")?;

        begin_and_retreat(&mut trev, &nid_c, true, "c")?;
        let pf_c = accept_on_node(
            &mut trev,
            &nid_c,
            "n-c",
            &oid_c,
            &claim_c,
            "proof",
            &[],
            "pf-c",
        )?;
        begin_and_retreat(&mut trev, &nid_c, false, "c")?;

        begin_and_retreat(&mut trev, &nid_a, true, "a")?;
        let pf_a = accept_on_node(
            &mut trev,
            &nid_a,
            "n-a",
            &oid_a,
            &claim_a,
            "proof",
            &[],
            "pf-a",
        )?;
        begin_and_retreat(&mut trev, &nid_a, false, "a")?;

        begin_and_retreat(&mut trev, &nid_b, true, "b")?;
        let pf_b = accept_on_node(
            &mut trev,
            &nid_b,
            "n-b",
            &oid_b,
            &claim_b,
            "proof",
            &[],
            "pf-b",
        )?;
        begin_and_retreat(&mut trev, &nid_b, false, "b")?;

        if let Some((ref ne, ref oe)) = extra_e {
            begin_and_retreat(&mut trev, ne, true, "e")?;
            let _ = accept_on_node(&mut trev, ne, "n-e", oe, &claim_e, "proof", &[], "pf-e")?;
            begin_and_retreat(&mut trev, ne, false, "e")?;
        }

        begin_and_retreat(&mut trev, &nid_a2, true, "a2")?;
        let _cex_a = accept_on_node(
            &mut trev,
            &nid_a2,
            "n-a2",
            &oid_a,
            &claim_a,
            "counterexample",
            &[&pf_b, &pf_c],
            "cex-a",
        )?;
        begin_and_retreat(&mut trev, &nid_a2, false, "a2")?;

        begin_and_retreat(&mut trev, &nid_c2, true, "c2")?;
        let _cex_c = accept_on_node(
            &mut trev,
            &nid_c2,
            "n-c2",
            &oid_c,
            &claim_c,
            "counterexample",
            &[&pf_d],
            "cex-c",
        )?;
        begin_and_retreat(&mut trev, &nid_c2, false, "c2")?;

        // Mid-cascade check: D proved -> C conflicted -> cex(A) defeated -> A is currently PROVED!
        let mid_del = run_t(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            Some(trev),
            "del-mid",
        )?;
        trev = mid_del["revision"].as_u64().ok_or("trev")?;
        assert_eq!(
            mid_del["result"]["summary"]["state"]["root_resolution_eligible"],
            json!(true),
            "mid-cascade: once C is conflicted, cex(A) is defeated so A must resolve"
        );

        // Final step: accept cex(D) <- [] -> D conflicted -> cex(C) defeated -> C proved -> cex(A) active -> A conflicted!
        begin_and_retreat(&mut trev, &nid_d2, true, "d2")?;
        let _cex_d = accept_on_node(
            &mut trev,
            &nid_d2,
            "n-d2",
            &oid_d,
            &claim_d,
            "counterexample",
            &[],
            "cex-d",
        )?;
        begin_and_retreat(&mut trev, &nid_d2, false, "d2")?;
        let _ = pf_a;

        let del = run_t(
            "deliver-attempt",
            None,
            json!({"workspace": ws.to_string_lossy()}),
            Some(trev),
            "del",
        )?;
        let summary = del["result"]["summary"].clone();
        let dig = del["result"]["native_attempt_digest"]
            .as_str()
            .ok_or("dig")?
            .to_string();

        // Check parent attempt validation matches WFS!
        let cur_rev = ResearchStore::open(&ws, false)?.load_snapshot()?.revision;
        let res_err = record_problem_attempt(
            &ws,
            json!({
                "id": "pa-res-fail",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            cur_rev,
            "pa-res-fail",
        )
        .err()
        .ok_or("conflicted root A must refuse resolved: true")?;
        assert!(
            res_err
                .to_string()
                .contains("problem_attempt_outcome_mismatch"),
            "expected problem_attempt_outcome_mismatch, got: {res_err}"
        );

        // Foothold citing C (proved under WFS!) succeeds; foothold citing conflicted D fails!
        let bad_fh = record_problem_attempt(
            &ws,
            json!({
                "id": "pa-fh-d-bad",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                "outcomes": {
                    "resolved": false,
                    "footholds": [{"claim": stmt_d, "evidence": {"kind": "acceptance", "acceptance_id": pf_d}}],
                    "unresolved": [{"description": "A conflicted"}],
                    "obstructions": []
                },
                "proportion": {"extension_reason": null}
            }),
            cur_rev,
            "pa-fh-d-bad",
        )
        .err()
        .ok_or("conflicted D proof must not earn foothold credit")?;
        assert!(
            bad_fh
                .to_string()
                .contains("problem_attempt_evidence_missing"),
            "expected foothold refusal for D, got: {bad_fh}"
        );
        let _ = record_problem_attempt(
            &ws,
            json!({
                "id": "pa-fh-c-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                "outcomes": {
                    "resolved": false,
                    "footholds": [{"claim": stmt_c, "evidence": {"kind": "acceptance", "acceptance_id": pf_c}}],
                    "unresolved": [{"description": "A conflicted"}],
                    "obstructions": []
                },
                "proportion": {"extension_reason": null}
            }),
            cur_rev,
            "pa-fh-c-ok",
        )?;

        Ok(FourObOutcome {
            summary,
            oa: oid_a,
            ob: oid_b,
            oc: oid_c,
            od: oid_d,
        })
    }

    let r1 = run_four_ob_scenario(false, false)?;
    let r2 = run_four_ob_scenario(true, true)?;

    for (label, sum, oa, ob, oc, od) in [
        ("4-ob-standard", &r1.summary, &r1.oa, &r1.ob, &r1.oc, &r1.od),
        ("5-ob-reversed", &r2.summary, &r2.oa, &r2.ob, &r2.oc, &r2.od),
    ] {
        assert_eq!(sum["summary_policy_version"], json!(2), "{label}");
        assert_eq!(sum["state"]["witness_mode"], json!("strict_v2"), "{label}");
        assert_eq!(
            sum["state"]["root_resolution_eligible"],
            json!(false),
            "{label}"
        );
        assert!(!is_native_attempt_resolved(sum), "{label}");
        let ob_status = |oid: &str| -> String {
            sum["obligations"]
                .as_array()
                .and_then(|arr| arr.iter().find(|o| o["id"].as_str() == Some(oid)))
                .and_then(|o| o["status"].as_str())
                .unwrap_or("")
                .to_string()
        };
        assert_eq!(ob_status(oa), "conflicted", "{label}: A must be conflicted");
        assert_eq!(
            ob_status(ob),
            "accepted",
            "{label}: B must be proved/accepted"
        );
        assert_eq!(
            ob_status(oc),
            "accepted",
            "{label}: C must be proved/accepted"
        );
        assert_eq!(ob_status(od), "conflicted", "{label}: D must be conflicted");

        let accs = sum["acceptances"].as_array().ok_or("accs")?;
        for acc in accs {
            let oid = acc["obligation_id"].as_str().unwrap_or("");
            let out = acc["outcome"].as_str().unwrap_or("");
            let elig = is_native_acceptance_eligible_for_credit(sum, acc);
            if (oid == oc || oid == ob) && out == "proof" {
                assert!(elig, "{label}: proof({oid}) must be eligible under WFS");
            } else if oid == oa || oid == od {
                assert!(!elig, "{label}: {out}({oid}) must be ineligible under WFS");
            }
        }
    }

    // Also verify Astra's exact 4-obligation unstratified negative-cycle (A <-> B, C <- D, D <- [])
    // directly on delivered v2 summaries in both 4-obligation and 5-obligation reversed-order layouts!
    for (label, extra_e, rev_order) in [("cycle-4ob", false, false), ("cycle-5ob-rev", true, true)]
    {
        let claim_a = build_claim(
            "For every n >= 1, unstratified cycle obligation A(n) holds uniformly.",
            "cyc_a",
            "reviewed",
        );
        let claim_b = build_claim(
            "For every n >= 1, unstratified cycle obligation B(n) holds uniformly.",
            "cyc_b",
            "reviewed",
        );
        let claim_c = build_claim(
            "For every n >= 1, unstratified cycle obligation C(n) holds uniformly.",
            "cyc_c",
            "reviewed",
        );
        let claim_d = build_claim(
            "For every n >= 1, unstratified cycle obligation D(n) holds uniformly.",
            "cyc_d",
            "reviewed",
        );
        let claim_e = build_claim(
            "For every n >= 1, unstratified cycle extra obligation E(n) holds.",
            "cyc_e",
            "reviewed",
        );
        let (oa, ob, oc, od) = if rev_order {
            (
                "obligation-000001",
                "obligation-000004",
                "obligation-000003",
                "obligation-000002",
            )
        } else {
            (
                "obligation-000001",
                "obligation-000002",
                "obligation-000003",
                "obligation-000004",
            )
        };
        let mut obs = vec![
            json!({"id": oa, "status": "conflicted", "proof_policy": "reviewed", "claim": claim_a}),
            json!({"id": ob, "status": "conflicted", "proof_policy": "reviewed", "claim": claim_b}),
            json!({"id": oc, "status": "accepted", "proof_policy": "reviewed", "claim": claim_c}),
            json!({"id": od, "status": "conflicted", "proof_policy": "reviewed", "claim": claim_d}),
        ];
        if extra_e {
            obs.push(json!({"id": "obligation-000005", "status": "accepted", "proof_policy": "reviewed", "claim": claim_e}));
        }
        let mk_pair = |idx: usize,
                       oid: &str,
                       cl: &Value,
                       outcome: &str,
                       deps: &[&str]|
         -> Result<(Value, Value), Box<dyn Error>> {
            let cid = format!("checkpoint-{idx:06}");
            let aid = format!("acceptance-{idx:06}");
            let cl_id = compute_claim_identity(cl)?;
            let cand = json!({
                "outcome": outcome,
                "claim_identity": cl_id,
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": deps
            });
            let cdig = compute_canonical_digest(&cand)?;
            let ck_sha = compute_canonical_digest(&json!({"cid": cid, "cdig": cdig}))?;
            Ok((
                json!({
                    "id": cid,
                    "obligation_id": oid,
                    "kind": "proof",
                    "claim": cl,
                    "claim_identity": cl_id,
                    "checkpoint_sha256": ck_sha,
                    "result_candidate": cand,
                    "result_candidate_digest": cdig
                }),
                json!({
                    "id": aid,
                    "obligation_id": oid,
                    "checkpoint_id": cid,
                    "status": "accepted",
                    "outcome": outcome,
                    "classification": "analytical",
                    "standard": "reviewed",
                    "witness_eligible": true,
                    "dependency_ids": deps,
                    "claim": cl,
                    "claim_identity": cl_id,
                    "checkpoint_sha256": ck_sha,
                    "result_candidate_digest": cdig
                }),
            ))
        };
        let mut cks = Vec::new();
        let mut accs = Vec::new();
        for (idx, oid, cl, out, deps) in [
            (1usize, oa, &claim_a, "proof", vec![]),
            (2, ob, &claim_b, "proof", vec![]),
            (3, oc, &claim_c, "proof", vec![]),
            (4, od, &claim_d, "proof", vec![]),
            (
                5,
                oa,
                &claim_a,
                "counterexample",
                vec!["acceptance-000002", "acceptance-000003"],
            ),
            (6, oc, &claim_c, "counterexample", vec!["acceptance-000004"]),
            (7, ob, &claim_b, "counterexample", vec!["acceptance-000001"]),
            (8, od, &claim_d, "counterexample", vec![]),
        ] {
            let (ck, acc) = mk_pair(idx, oid, cl, out, &deps)?;
            cks.push(ck);
            accs.push(acc);
        }
        if extra_e {
            let (ck, acc) = mk_pair(9, "obligation-000005", &claim_e, "proof", &[])?;
            cks.push(ck);
            accs.push(acc);
        }
        let native = json!({
            "schema_version": 1,
            "summary_policy_version": 2,
            "objective_id": "objective-000001",
            "attack_root": "/tmp/r18-wfs-cycle",
            "contract": build_contract("n-a", claim_a["statement"].as_str().unwrap_or(""), "reviewed"),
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
            "obligations": obs,
            "routes": [],
            "checkpoints": cks,
            "acceptances": accs
        });
        assert!(!is_native_attempt_resolved(&native), "{label}");
        assert!(
            !is_native_acceptance_eligible_for_credit(&native, &native["acceptances"][0]),
            "{label}: A must be conflicted"
        );
        assert!(
            !is_native_acceptance_eligible_for_credit(&native, &native["acceptances"][1]),
            "{label}: B must be conflicted"
        );
        assert!(
            is_native_acceptance_eligible_for_credit(&native, &native["acceptances"][2]),
            "{label}: C must be proved under WFS"
        );
        assert!(
            !is_native_acceptance_eligible_for_credit(&native, &native["acceptances"][3]),
            "{label}: D must be conflicted"
        );
    }
    Ok(())
}

// =========================================================================
// 2 (P0-2): Reviewed-only witness mutations, route_review lineage auth,
// historical v1 downgrade refusal, and authentic 0.95.0 positive control.
// =========================================================================
#[test]
fn round18_p0_2_reviewed_witness_tampering_route_review_auth_and_v1_downgrade_refused() -> TestResult
{
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let att = td.path().join("att");
    seed_study_blobs(&att)?;
    let stmt_root = "For every positive integer n >= 1, root theorem R18(n) holds uniformly over all instances.";
    let stmt_lem = "For every positive integer n >= 1, helper lemma L18(n) holds uniformly over all instances.";
    let mut ws_rev = init_problem_with_openai_route(&ws, stmt_root)?;
    let run_t = |cmd: &str, tgt: Option<&str>, spec: Value, rev: Option<u64>, req: &str| {
        execute_search_command(
            &att,
            &SearchCommandRequest {
                command: cmd,
                target: tgt,
                spec,
                workspace_root: Some(&ws),
                expected_revision: rev,
                request_id: Some(req),
                is_check: false,
            },
        )
    };
    let init_r = run_t(
        "init",
        None,
        build_contract("n-root", stmt_root, "reviewed"),
        None,
        "init",
    )?;
    let mut trev = init_r["revision"].as_u64().ok_or("trev")?;
    let cdig = init_r["result"]["contract_digest"]
        .as_str()
        .ok_or("cdig")?
        .to_string();
    let claim_root = build_claim(stmt_root, "round18_regression", "reviewed");
    let claim_lem = build_claim(stmt_lem, "helper_l18", "reviewed");

    let prop_root = run_t(
        "propose",
        None,
        build_proposal("direct", "n-root", claim_root.clone(), None, None),
        Some(trev),
        "p-root",
    )?;
    trev = prop_root["revision"].as_u64().ok_or("trev")?;
    let pid_root = prop_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid_root")?
        .to_string();
    let _ = record_attested_review(
        &att,
        &ws,
        &mut ws_rev,
        &mut trev,
        &AttestedReviewArgs {
            review_role: "proposal",
            target_id: &pid_root,
            contract_digest: &cdig,
            tag: "rp-root",
        },
    )?;
    let adm_root = run_t("admit", Some(&pid_root), json!({}), Some(trev), "adm-root")?;
    trev = adm_root["revision"].as_u64().ok_or("trev")?;
    let nid_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    // Propose a child obligation + route_review reduction route (L18 -> R18).
    let prop_lem = run_t(
        "propose",
        None,
        build_proposal(
            "reduction",
            "n-lem",
            claim_lem.clone(),
            Some(&nid_root),
            Some(json!({
                "conclusion": "obligation-000001",
                "premises": ["obligation-000002"]
            })),
        ),
        Some(trev),
        "p-lem",
    )?;
    trev = prop_lem["revision"].as_u64().ok_or("trev")?;
    let pid_lem = prop_lem["result"]["proposal_id"]
        .as_str()
        .ok_or("pid_lem")?
        .to_string();
    let oid_lem = prop_lem["result"]["obligation_id"]
        .as_str()
        .ok_or("oid_lem")?
        .to_string();
    let rid = prop_lem["result"]["route_id"]
        .as_str()
        .unwrap_or("route-000001")
        .to_string();
    let _ = record_attested_review(
        &att,
        &ws,
        &mut ws_rev,
        &mut trev,
        &AttestedReviewArgs {
            review_role: "proposal",
            target_id: &pid_lem,
            contract_digest: &cdig,
            tag: "rp-lem",
        },
    )?;
    let adm_lem = run_t("admit", Some(&pid_lem), json!({}), Some(trev), "adm-lem")?;
    trev = adm_lem["revision"].as_u64().ok_or("trev")?;
    let nid_lem = adm_lem["result"]["node_id"]
        .as_str()
        .ok_or("nid_lem")?
        .to_string();
    let _ = record_attested_review(
        &att,
        &ws,
        &mut ws_rev,
        &mut trev,
        &AttestedReviewArgs {
            review_role: "route",
            target_id: &rid,
            contract_digest: &cdig,
            tag: "rr-route",
        },
    )?;
    trev = run_t(
        "begin",
        Some(&nid_lem),
        json!({"move": 1, "author_id": "author-1"}),
        Some(trev),
        "beg-lem",
    )?["revision"]
        .as_u64()
        .ok_or("trev")?;

    // Prove helper lemma L18.
    let ev_lem = write_reviewed_step_evidence(&att, "n-lem", "step-lem")?;
    let ck_lem = run_t(
        "checkpoint",
        Some(&nid_lem),
        json!({
            "kind": "proof",
            "standard": "reviewed",
            "obligation_id": oid_lem,
            "claim": claim_lem,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_lem]
        }),
        Some(trev),
        "ck-lem",
    )?;
    trev = ck_lem["revision"].as_u64().ok_or("trev")?;
    let cid_lem = ck_lem["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let _ = record_attested_review(
        &att,
        &ws,
        &mut ws_rev,
        &mut trev,
        &AttestedReviewArgs {
            review_role: "result",
            target_id: &cid_lem,
            contract_digest: &cdig,
            tag: "rc-lem",
        },
    )?;
    trev = run_t(
        "accept",
        Some(&cid_lem),
        json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        Some(trev),
        "acc-lem",
    )?["revision"]
        .as_u64()
        .ok_or("trev")?;

    // Deliver genuine v2 summary resolved via route_review route!
    let del = run_t(
        "deliver-attempt",
        None,
        json!({"workspace": ws.to_string_lossy()}),
        Some(trev),
        "del",
    )?;
    let good_summary = del["result"]["summary"].clone();
    let good_dig = del["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("good_dig")?
        .to_string();
    assert_eq!(good_summary["summary_policy_version"], json!(2));
    assert_eq!(
        good_summary["state"]["root_witness_route_ids"],
        json!([rid])
    );

    // Positive control 1: real delivered route_review witness resolves cleanly!
    let store = ResearchStore::open(&ws, false)?;
    let snap_ok = store.load_snapshot()?;
    let _ = record_problem_attempt(
        &ws,
        json!({
            "id": "pa-ok",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": good_dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        snap_ok.revision,
        "pa-ok",
    )?;
    let readiness_ok = assess_problem_post_readiness(&ws)?;
    assert!(
        readiness_ok["obligations"].as_array().is_some_and(|a| a
            .iter()
            .any(|o| o["code"] == json!("problem_attempt_resolved"))),
        "genuine route_review witness must emit problem_attempt_resolved: {readiness_ok}"
    );

    // Helper: hydrate a complete, unmodified isolated clone of `ws` (including ALL review lineage
    // records: review_assignment, review_invocation, review_attempt, review_run, review_route,
    // review_route_probe, native_acceptance_review, native_route_review, and CAS blobs).
    let orig_snap = store.load_snapshot()?;
    let orig_ptr_key = compute_canonical_digest(&json!({
        "attack_root": good_summary["attack_root"],
        "objective_id": good_summary["objective_id"],
    }))?;
    let seed_cloned_ws =
        |mutated: &Value,
         drop_route_review: bool,
         drop_acc_review: bool|
         -> Result<(tempfile::TempDir, std::path::PathBuf, String, u64), Box<dyn Error>> {
            let m_dig = compute_canonical_digest(mutated)?;
            let m_td = tempdir()?;
            let m_ws = m_td.path().join("ws");
            let _ = init_problem_with_openai_route(&m_ws, stmt_root)?;
            let src_cas = ws.join("research/sources/objects");
            let dst_cas = m_ws.join("research/sources/objects");
            fs::create_dir_all(&dst_cas)?;
            for entry in fs::read_dir(&src_cas)? {
                let entry = entry?;
                if entry.path().is_file() {
                    fs::copy(entry.path(), dst_cas.join(entry.file_name()))?;
                }
            }
            let m_store = ResearchStore::open(&m_ws, false)?;
            let m_rev =
                m_store.mutate_serialized("test.seed_clone", json!({}), "s-clone", |tx, _| {
                    for kind in [
                        "review_route",
                        "review_route_probe",
                        "review_assignment",
                        "review_invocation",
                        "review_attempt",
                        "review_run",
                    ] {
                        for (k, v) in orig_snap.list_kind(kind) {
                            tx.put_record(kind, &k, v)?;
                        }
                    }
                    if !drop_acc_review {
                        for (k, v) in orig_snap.list_kind("native_acceptance_review") {
                            tx.put_record("native_acceptance_review", &k, v)?;
                        }
                    }
                    if !drop_route_review {
                        for (k, v) in orig_snap.list_kind("native_route_review") {
                            tx.put_record("native_route_review", &k, v)?;
                        }
                    }
                    tx.put_record("native_attempt", &m_dig, mutated.clone())?;
                    tx.put_record(
                        "native_attempt_current",
                        &orig_ptr_key,
                        json!({
                            "attack_root": mutated["attack_root"],
                            "objective_id": mutated["objective_id"],
                            "native_attempt_digest": m_dig,
                            "summary_policy_version": 2,
                            "recorded_revision": 10
                        }),
                    )?;
                    Ok(json!({}))
                })?["revision"]
                    .as_u64()
                    .ok_or("m_rev")?;
            Ok((m_td, m_ws, m_dig, m_rev))
        };

    // P2-1 positive control: the UNMODIFIED cloned fixture MUST pass BOTH record_problem_attempt
    // AND live assess_problem_post_readiness before we run any individual mutation!
    {
        let (_ok_td, ok_ws, ok_dig, ok_rev) = seed_cloned_ws(&good_summary, false, false)?;
        let _ = record_problem_attempt(
            &ok_ws,
            json!({
                "id": "pa-clone-ok",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": ok_dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            ok_rev,
            "pa-clone-ok",
        )?;
        let clone_readiness = assess_problem_post_readiness(&ok_ws)?;
        assert!(
            clone_readiness["obligations"].as_array().is_some_and(|a| a
                .iter()
                .any(|o| o["code"] == json!("problem_attempt_resolved"))),
            "unmodified clone must resolve cleanly in live readiness: {clone_readiness}"
        );
        assert!(
            !clone_readiness["obligations"].as_array().is_some_and(|a| a
                .iter()
                .any(|o| o["code"] == json!("problem_attempt_current_binding_invalid"))),
            "unmodified clone must not fail binding validity: {clone_readiness}"
        );
    }

    let test_mutation = |label: &str,
                         expected_err_substr: &str,
                         mutate_summary: &dyn Fn(&mut Value),
                         drop_route_review: bool,
                         drop_acc_review: bool|
     -> Result<(), Box<dyn Error>> {
        let mut mutated = good_summary.clone();
        mutate_summary(&mut mutated);
        let (_m_td, m_ws, m_dig, m_rev) =
            seed_cloned_ws(&mutated, drop_route_review, drop_acc_review)?;
        let err = record_problem_attempt(
            &m_ws,
            json!({
                "id": "pa-mut",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            m_rev,
            "pa-mut",
        )
        .err()
        .ok_or_else(|| format!("mutation '{label}' MUST fail"))?;
        assert!(
            err.to_string().contains(expected_err_substr),
            "mutation '{label}' expected '{expected_err_substr}', got: {err}"
        );
        // Also verify live readiness detects the mutated binding when a problem_attempt points to it.
        let m_store = ResearchStore::open(&m_ws, false)?;
        let _ = m_store.mutate_serialized("test.seed_pa_mut", json!({}), "s-pa-mut", |tx, _| {
            tx.put_record(
                "problem_attempt",
                "pa-mut",
                json!({
                    "id": "pa-mut",
                    "statement_id": "stmt-1",
                    "kind": "solver",
                    "solver": {"native_attempt_digest": m_dig, "applicability": "direct"},
                    "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []}
                }),
            )?;
            Ok(json!({}))
        })?;
        let mut_readiness = assess_problem_post_readiness(&m_ws)?;
        assert!(
            mut_readiness["obligations"].as_array().is_some_and(|a| a
                .iter()
                .any(|o| o["code"] == json!("problem_attempt_current_binding_invalid"))),
            "mutation '{label}' must emit problem_attempt_current_binding_invalid in live readiness: {mut_readiness}"
        );
        Ok(())
    };

    test_mutation(
        "empty_checkpoints",
        "native_attempt_witness_invalid",
        &|s| s["checkpoints"] = json!([]),
        false,
        false,
    )?;
    test_mutation(
        "nonexistent_checkpoint_id",
        "native_attempt_witness_invalid",
        &|s| s["acceptances"][0]["checkpoint_id"] = json!("checkpoint-999999"),
        false,
        false,
    )?;
    test_mutation(
        "mismatched_checkpoint_claim_identity",
        "native_attempt_witness_invalid",
        &|s| s["checkpoints"][0]["claim_identity"] = json!("0".repeat(64)),
        false,
        false,
    )?;
    test_mutation(
        "contradictory_obligation_policy",
        "native_attempt_witness_invalid",
        &|s| s["obligations"][0]["proof_policy"] = json!("certificate"),
        false,
        false,
    )?;
    test_mutation(
        "missing_native_route_review",
        "native_route_review_link_missing",
        &|_| {},
        true,
        false,
    )?;
    test_mutation(
        "missing_native_acceptance_review",
        "native_review_link_missing",
        &|_| {},
        false,
        true,
    )?;
    // Downgrade attack A: strip summary_policy_version + ALL v2 fields without v1 provenance -> refused as invalid!
    let strip_all_v2_fields = |s: &mut Value| {
        if let Some(obj) = s.as_object_mut() {
            obj.remove("summary_policy_version");
            obj.remove("routes");
        }
        if let Some(st) = s["state"].as_object_mut() {
            st.remove("witness_mode");
            st.remove("root_resolution_eligible");
            st.remove("root_resolution_outcome");
            st.remove("root_witness_kind");
            st.remove("root_witness_acceptance_ids");
            st.remove("root_witness_route_ids");
        }
        if let Some(obs) = s["obligations"].as_array_mut() {
            for ob in obs {
                if let Some(m) = ob.as_object_mut() {
                    m.remove("proof_policy");
                }
            }
        }
        if let Some(cks) = s["checkpoints"].as_array_mut() {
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
        if let Some(accs) = s["acceptances"].as_array_mut() {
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
    };
    test_mutation(
        "strip_v2_without_v1_provenance",
        "native_attempt_witness_invalid",
        &strip_all_v2_fields,
        false,
        false,
    )?;
    // Downgrade attack B: strip ALL v2 fields AND forge historical v1 provenance -> refused by store downgrade guard!
    test_mutation(
        "strip_v2_forging_v1_provenance",
        "native_attempt_historical_downgrade_refused",
        &|s| {
            strip_all_v2_fields(s);
            s["provenance"] = json!({
                "actor_id": "search-controller",
                "delivery_integrity_id": "filesystem-audit:deliver-attempt"
            });
        },
        false,
        false,
    )?;

    // Positive control 2: authentic v0950_golden_math_search.json historical v1 native_attempt STILL resolves!
    let fixture: Value = serde_json::from_str(GOLDEN_V0950_MATH_FIXTURE)?;
    let orig_att = fixture["original_attack_root_path"]
        .as_str()
        .ok_or("orig_att")?;
    let orig_ws = fixture["original_ws_path"].as_str().ok_or("orig_ws")?;
    let v1_store_str = serde_json::to_string(&fixture["problem_store_v2"])?
        .replace("__ATTACK_ROOT__", orig_att)
        .replace("__WS_ROOT__", orig_ws);
    let v1_store_val: Value = serde_json::from_str(&v1_store_str)?;
    let v1_td = tempdir()?;
    let v1_ws = v1_td.path().join("ws-v1");
    let v1_records = v1_store_val["records"].as_object().ok_or("v1 records")?;
    let v1_nat_entry = v1_records["native_attempt"]
        .as_object()
        .and_then(|m| m.iter().next())
        .ok_or("v1 native_attempt")?;
    let v1_dig = v1_nat_entry.0.clone();
    let v1_nat_val = v1_nat_entry.1["value"].clone();
    let v1_stmt = v1_nat_val["contract"]["original_claim"]["statement"]
        .as_str()
        .ok_or("v1 stmt")?;
    let _ = init_problem_with_openai_route(&v1_ws, v1_stmt)?;
    let v1_store = ResearchStore::open(&v1_ws, false)?;
    if let Some(cas_map) = fixture["problem_cas_artifacts"].as_object() {
        for (rel_path, content) in cas_map {
            let full = v1_ws.join(rel_path);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&full, content.as_str().ok_or("cas str")?.as_bytes())?;
        }
    }
    let v1_rev = v1_store.mutate_serialized("test.hydrate_v1", json!({}), "h-v1", |tx, _| {
        for kind in [
            "problem_statement",
            "review_route",
            "review_route_probe",
            "review_assignment",
            "review_invocation",
            "review_attempt",
            "native_acceptance_review",
            "native_attempt",
            "native_attempt_current",
        ] {
            if let Some(map) = v1_records.get(kind).and_then(Value::as_object) {
                for (k, wrapped) in map {
                    let mut val = wrapped["value"].clone();
                    if kind == "problem_statement"
                        && let Some(assumps) = v1_nat_val.pointer("/contract/assumption_ids")
                        && let Some(obj) = val.as_object_mut()
                    {
                        obj.insert("assumption_ids".into(), assumps.clone());
                    }
                    tx.put_record(kind, k, val)?;
                }
            }
        }
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("v1_rev")?;
    let _ = record_problem_attempt(
        &v1_ws,
        json!({
            "id": "pa-v1-ok",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": v1_dig, "applicability": "direct"},
            "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        v1_rev,
        "pa-v1-ok",
    )?;
    Ok(())
}

// =========================================================================
// 3 (P1-1 & P1-2): Clean verifier-owned Lean build strips stale `.lake/build`
// and explicitly builds target module even when omitted from `defaultTargets`,
// and emits `sysroot_environment_digest` + companion digests.
// =========================================================================
#[tokio::test]
async fn round18_p1_1_clean_lean_build_rejects_stale_olean_outside_default_targets() -> TestResult {
    let td = tempdir()?;
    let verifier_dir = td.path().join("verifier");
    let att_root = td.path().join("att");
    let step_dir = att_root.join("n-root/deterministic/step-stale");
    fs::create_dir_all(&step_dir)?;

    let prop = "∀ n : Nat, n ≥ 1 → n + 0 = n";
    // defaultTargets ONLY builds `Other`, NOT `Main`!
    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"stale_test\"\ndefaultTargets = [\"Other\"]\n\n[[lean_lib]]\nname = \"Other\"\n\n[[lean_lib]]\nname = \"Main\"\n",
    )?;
    fs::write(
        step_dir.join("Other.lean"),
        "theorem other_ok : True := trivial\n",
    )?;
    let valid_main =
        format!("theorem verified_prop : {prop} := by\n  intro n _\n  exact Nat.add_zero n\n");
    fs::write(step_dir.join("Main.lean"), &valid_main)?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main\n#print axioms verified_prop\n",
    )?;
    let ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": prop,
        "claim_statement": prop,
        "assumption_ids": []
    });
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&ft)?,
    )?;

    // Plant a genuine pre-compiled `.lake/build/lib/lean/Main.olean` for the valid theorem!
    let lake_pre = Command::new("lake")
        .arg("build")
        .arg("Main")
        .current_dir(&step_dir)
        .output()?;
    assert!(
        lake_pre.status.success(),
        "pre-build of Main.olean must succeed: {}",
        String::from_utf8_lossy(&lake_pre.stderr)
    );
    assert!(step_dir.join(".lake/build/lib/lean/Main.olean").is_file());

    // Now replace Main.lean with a BROKEN/sorry proof while keeping stale Main.olean intact!
    fs::write(
        step_dir.join("Main.lean"),
        format!("theorem verified_prop : {prop} := by\n  sorry\n"),
    )?;
    let stale_res = verify_attack_step_in_verifier_dir(
        &att_root,
        "n-root",
        "step-stale",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(
        stale_res["status"],
        json!("fail"),
        "clean verifier rebuild must fail when Main.lean uses sorry despite stale Main.olean: {stale_res}"
    );
    assert_eq!(
        stale_res["axiom_check_status"],
        json!("disallowed_axiom"),
        "clean verifier rebuild must detect sorryAx from rebuilt Main.lean: {stale_res}"
    );
    assert_eq!(stale_res["axioms"], json!(["sorryAx"]));

    // Positive control: restore valid Main.lean (STILL omitted from defaultTargets!) -> passes!
    fs::write(step_dir.join("Main.lean"), &valid_main)?;
    let ok_res = verify_attack_step_in_verifier_dir(
        &att_root,
        "n-root",
        "step-stale",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(
        ok_res["status"],
        json!("pass"),
        "valid Main.lean outside defaultTargets must pass clean verifier build: {ok_res}"
    );
    let sem = &ok_res["formal_semantics"];
    assert!(
        sem["sysroot_environment_digest"]
            .as_str()
            .is_some_and(|s| s.len() == 64),
        "formal_semantics must emit 64-hex sysroot_environment_digest: {sem}"
    );
    let mods = sem["project_modules"].as_array().ok_or("project_modules")?;
    let main_entry = mods
        .iter()
        .find(|m| m["module"].as_str() == Some("Main"))
        .ok_or("Main entry")?;
    assert!(
        main_entry
            .get("companion_digests")
            .is_some_and(Value::is_array),
        "project_modules[Main] must carry companion_digests array: {main_entry}"
    );
    Ok(())
}

// =========================================================================
// 4 (P1-3): Spoofing origin.kind='imported' and provenance='imported_result'
// on a managed v2 execution record NEVER downgrades it to imported or permits
// retrospective cycle_plan validation credit.
// =========================================================================
#[tokio::test]
async fn round18_p1_3_managed_imported_origin_spoof_cannot_enable_retrospective_plan() -> TestResult
{
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r18-p13", None)?;
    fs::create_dir_all(ws.join("experiment/code"))?;
    let script = ws.join("experiment/code/run.py");
    fs::write(
        &script,
        b"import json, pathlib\npathlib.Path('val.json').write_text(json.dumps({'ok': True}))\nprint(json.dumps({'metric': 1.0}))\n",
    )?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H1"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_admission(
        &ws,
        json!({
            "id": "adm-a",
            "cycle_id": "cyc-1",
            "command": {"argv": ["python3", "code/run.py"], "seed": 7}
        }),
        rev,
        "adm",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = bind_experiment_run_request(
        &ws,
        &RunBindingRequest {
            admission_id: "adm-a".into(),
            cycle_id: Some("cyc-1".into()),
            script: "code/run.py".into(),
            interpreter: Some("python3".into()),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(7),
            inputs: vec![],
            declared_outputs: None,
            outputs: Some(vec![RunOutputEntry::Spec(DeclaredOutputSpec {
                id: Some("out_a".into()),
                path: "val.json".into(),
                media_type: Some("application/json".into()),
                requirement_id: Some("req-a".into()),
                optional: false,
            })]),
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
            script: "code/run.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(7),
            admission_id: "adm-a".into(),
            expected_revision: Some(rev),
            request_id: "run-a".into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;

    let snap = store.load_snapshot()?;
    rev = snap.revision;
    let (exec_id, mut exec_rec) = snap
        .list_kind("execution")
        .into_iter()
        .next()
        .ok_or("exec")?;
    // Record retrospective cycle_plan AFTER managed execution completes!
    rev = record_cycle_plan(
        &ws,
        json!({
            "id": "plan-retro",
            "cycle_id": "cyc-1",
            "admissions": ["adm-a"],
            "requirements": [{"id": "req-a", "kind": "validation"}]
        }),
        rev,
        "plan-retro",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    // Spoof origin & provenance on the managed execution record while keeping EVERY terminal/receipt field intact!
    if let Some(obj) = exec_rec.as_object_mut() {
        obj.insert("origin".into(), json!({"kind": "imported"}));
        obj.insert("provenance".into(), json!("imported_result"));
    }
    rev = store.mutate("test.spoof_origin", json!({}), rev, "spoof", |tx| {
        tx.put_record("execution", &exec_id, exec_rec.clone())?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let err = record_cycle_assessment(
        &ws,
        json!({
            "id": "asmt-spoof",
            "cycle_id": "cyc-1",
            "disposition": "supported",
            "execution_ids": [exec_id.clone()],
            "validity_checks": [{
                "name": "chk-spoof",
                "passed": true,
                "execution_id": exec_id,
                "output_id": "out_a",
                "requirement_id": "req-a"
            }]
        }),
        rev,
        "asmt-spoof",
    )
    .err()
    .ok_or(
        "origin/provenance spoof on managed execution must not enable retrospective plan credit",
    )?;
    assert!(
        err.to_string().contains("validity_evidence") || err.to_string().contains("requirement_id"),
        "expected retrospective plan refusal, got: {err}"
    );
    Ok(())
}

// =========================================================================
// 5 (P1-4): Independently mutating ANY managed identity field across
// admission, binding, prelaunch, execution, or observation fails readiness
// even when CAS bytes and binding_digest remain intact.
// =========================================================================
#[tokio::test]
async fn round18_p1_4_managed_identity_mutations_refused_preserving_cas_and_binding_digest()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r18-p14", None)?;
    fs::create_dir_all(ws.join("experiment/code"))?;
    fs::write(
        ws.join("experiment/code/exp.py"),
        b"import json\nprint(json.dumps({'metric': 3.25}))\n",
    )?;
    let store = ResearchStore::open(&ws, false)?;
    let mut rev = store.load_snapshot()?.revision;
    rev = record_cycle(&ws, json!({"id": "cyc-1", "hypothesis": "H"}), rev, "c1")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_execution_admission(
        &ws,
        json!({
            "id": "adm-14",
            "cycle_id": "cyc-1",
            "command": {"argv": ["python3", "code/exp.py"], "seed": 5}
        }),
        rev,
        "adm",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = bind_experiment_run_request(
        &ws,
        &RunBindingRequest {
            admission_id: "adm-14".into(),
            cycle_id: Some("cyc-1".into()),
            script: "code/exp.py".into(),
            interpreter: Some("python3".into()),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(5),
            inputs: vec![],
            declared_outputs: Some(vec![]),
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
    let _ = run_admitted_experiment(
        &ws,
        &RunExperimentOptions {
            script: "code/exp.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(5),
            admission_id: "adm-14".into(),
            expected_revision: Some(rev),
            request_id: "run-14".into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;

    let snap0 = store.load_snapshot()?;
    let orig_adm = snap0
        .get_record("execution_admission", "adm-14")
        .ok_or("adm")?
        .clone();
    let orig_bind = snap0
        .get_record("execution_binding", "adm-14")
        .ok_or("bind")?
        .clone();
    let orig_pre = snap0
        .get_record("execution_prelaunch", "adm-14")
        .ok_or("pre")?
        .clone();
    let orig_obs = snap0
        .get_record("execution_observation", "adm-14")
        .ok_or("obs")?
        .clone();
    let exec_key = orig_obs["execution_id"]
        .as_str()
        .ok_or("exec_key")?
        .to_string();
    let orig_exec = snap0
        .get_record("execution", &exec_key)
        .ok_or("exec")?
        .clone();

    let gate0 = evaluate_research_gate(&ws, "verification")?;
    assert_eq!(gate0["ready"], json!(true), "baseline must pass: {gate0}");

    let mutations: Vec<(&str, &str, &str, Value)> = vec![
        ("adm_id", "execution_admission", "adm-14", {
            let mut v = orig_adm.clone();
            v["id"] = json!("adm-other");
            v
        }),
        ("adm_admission_id", "execution_admission", "adm-14", {
            let mut v = orig_adm.clone();
            v["admission_id"] = json!("adm-other");
            v
        }),
        ("binding_id", "execution_binding", "adm-14", {
            let mut v = orig_bind.clone();
            v["id"] = json!("adm-other");
            v
        }),
        ("prelaunch_id", "execution_prelaunch", "adm-14", {
            let mut v = orig_pre.clone();
            v["id"] = json!("adm-other");
            v
        }),
        ("prelaunch_admission_id", "execution_prelaunch", "adm-14", {
            let mut v = orig_pre.clone();
            v["admission_id"] = json!("adm-other");
            v
        }),
        (
            "prelaunch_status_spawned",
            "execution_prelaunch",
            "adm-14",
            {
                let mut v = orig_pre.clone();
                v["status"] = json!("spawned");
                v
            },
        ),
        ("prelaunch_execution_id", "execution_prelaunch", "adm-14", {
            let mut v = orig_pre.clone();
            v["execution_id"] = json!("launched-wrong");
            v
        }),
        ("exec_id", "execution", &exec_key, {
            let mut v = orig_exec.clone();
            v["id"] = json!("launched-wrong");
            v
        }),
        ("obs_id", "execution_observation", "adm-14", {
            let mut v = orig_obs.clone();
            v["id"] = json!("adm-other");
            v
        }),
        ("obs_execution_id", "execution_observation", "adm-14", {
            let mut v = orig_obs.clone();
            v["execution_id"] = json!("launched-wrong");
            v
        }),
    ];

    for (idx, (label, kind, key, mutated)) in mutations.into_iter().enumerate() {
        let cur_rev = store.load_snapshot()?.revision;
        let _ = store.mutate(
            "test.mut_id",
            json!({}),
            cur_rev,
            &format!("m-{idx}"),
            |tx| {
                tx.put_record(kind, key, mutated)?;
                Ok(json!({}))
            },
        )?;
        let gate = evaluate_research_gate(&ws, "verification")?;
        assert_eq!(
            gate["ready"],
            json!(false),
            "P1-4 mutation '{label}' MUST fail verification gate: {gate}"
        );
        // Restore clean state before next mutation.
        let r_back = store.load_snapshot()?.revision;
        let _ = store.mutate(
            "test.restore",
            json!({}),
            r_back,
            &format!("r-{idx}"),
            |tx| {
                tx.put_record("execution_admission", "adm-14", orig_adm.clone())?;
                tx.put_record("execution_binding", "adm-14", orig_bind.clone())?;
                tx.put_record("execution_prelaunch", "adm-14", orig_pre.clone())?;
                tx.put_record("execution", &exec_key, orig_exec.clone())?;
                tx.put_record("execution_observation", "adm-14", orig_obs.clone())?;
                Ok(json!({}))
            },
        )?;
    }
    Ok(())
}

// =========================================================================
// 6 (P1-5): Exact revision matching refuses contradictory requested_identifier
// on versionless fulltext_capture AND work-linked sources with contradicting
// revision across research.rs and problem_v7.rs, while preserving DOI bridges.
// =========================================================================
#[test]
fn round18_p1_5_contradictory_requested_identifier_and_work_linked_source_revision_refused()
-> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let _ = init_study_workspace(&ws, "r18-p15", None)?;
    let store = ResearchStore::open(&ws, false)?;
    let arts = store.build_artifact_store();
    let txt_art = arts.put_bytes(b"Verified fulltext excerpt.\n", "text/plain")?;
    let mut rev = store.mutate_serialized("test.seed_p15", json!({}), "s-p15", |tx, _| {
        // Case A: versionless fulltext_capture keyed by v1 carrying contradictory requested_identifier v2!
        tx.put_record(
            "fulltext_capture",
            "arxiv:2402.14112v1",
            json!({
                "id": "arxiv:2402.14112v1",
                "status": "captured",
                "requested_identifier": "arxiv:2402.14112v2",
                "text": txt_art,
                "original": txt_art
            }),
        )?;
        // Case B: valid v1 fulltext_capture + bidirectional work/source sharing identical artifact
        // bytes where source carries an explicit contradicting v2 revision!
        tx.put_record(
            "work",
            "arxiv:2402.99999v1",
            json!({
                "id": "arxiv:2402.99999v1",
                "version_id": "arxiv:2402.99999v1",
                "source_id": "src-v2-on-v1-work",
                "text": txt_art
            }),
        )?;
        tx.put_record(
            "fulltext_capture",
            "arxiv:2402.99999v1",
            json!({
                "id": "arxiv:2402.99999v1",
                "status": "captured",
                "version_id": "arxiv:2402.99999v1",
                "requested_identifier": "arxiv:2402.99999v1",
                "text": txt_art,
                "original": txt_art
            }),
        )?;
        tx.put_record(
            "source",
            "src-v2-on-v1-work",
            json!({
                "id": "src-v2-on-v1-work",
                "work_id": "arxiv:2402.99999v1",
                "version_id": "arxiv:2402.99999v2",
                "text": txt_art
            }),
        )?;
        // Case C (positive control): DOI bridge capture keyed by work_id with matching DOI and no contradictory version!
        tx.put_record(
            "work",
            "openalex:W99999",
            json!({
                "id": "openalex:W99999",
                "doi": "10.1000/r18-bridge"
            }),
        )?;
        tx.put_record(
            "fulltext_capture",
            "openalex:W99999",
            json!({
                "id": "openalex:W99999",
                "status": "captured",
                "requested_identifier": "doi:10.1000/r18-bridge",
                "text": txt_art,
                "original": txt_art
            }),
        )?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let seven_notes = json!({
        "problem": {"text": "Revision-bound verification question", "status": "present"},
        "claims": {"text": "Main theorem holds.", "status": "present"},
        "assumptions": {"text": "Finite domain.", "status": "present"},
        "methods": {"text": "Direct proof.", "status": "present"},
        "evidence": {"text": "Section 2.", "status": "present"},
        "limitations": {"text": "Asymptotic constant.", "status": "present"},
        "relevance": {"text": "Direct comparison.", "status": "present"}
    });

    // Case A refused on record_reading (research.rs)!
    let err_a = record_reading(
        &ws,
        json!({
            "id": "read-a",
            "version_id": "arxiv:2402.14112v1",
            "depth": "fulltext",
            "note": "Claiming fulltext of v1 from contradictory v2 capture.",
            "notes": seven_notes
        }),
        rev,
        "ra",
    )
    .err()
    .ok_or("versionless capture with contradictory requested_identifier must fail")?;
    assert!(
        err_a.to_string().contains("fulltext") || err_a.to_string().contains("capture"),
        "expected fulltext capture refusal for Case A, got: {err_a}"
    );

    // Case B: work-linked source with explicit v2 revision refused in v1 reading inspection!
    let err_b = record_reading(
        &ws,
        json!({
            "id": "read-b",
            "version_id": "arxiv:2402.99999v1",
            "depth": "fulltext",
            "note": "Inspection points at v2 source.",
            "notes": seven_notes,
            "inspections": [{
                "claim": "Theorem 1",
                "link": {
                    "source_id": "src-v2-on-v1-work",
                    "artifact": txt_art
                }
            }]
        }),
        rev,
        "rb",
    )
    .err()
    .ok_or("work-linked v2 source must be refused in v1 reading inspection")?;
    assert!(
        err_b.to_string().contains("inspection") || err_b.to_string().contains("reading"),
        "expected inspection refusal for Case B, got: {err_b}"
    );

    // Case C (positive control): DOI bridge capture succeeds on record_reading!
    rev = record_reading(
        &ws,
        json!({
            "id": "read-c",
            "version_id": "openalex:W99999",
            "depth": "fulltext",
            "note": "Legitimate DOI-bridged fulltext capture.",
            "notes": seven_notes
        }),
        rev,
        "rc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert!(rev > 0);
    Ok(())
}

// =========================================================================
// 7 (P1-6): Memoized bounded witness verification handles a 35-node shared
// diamond Fibonacci DAG rapidly AND verifies the 128th route combination
// (> 64 cap) directly while refusing any extraneous acceptance or route ID.
// =========================================================================
#[test]
fn round18_p1_6_memoized_dag_witness_and_beyond_64_route_combinations() -> TestResult {
    // Helper: seed a valid v2 delivered native_attempt + matching review_assignment & native_acceptance_review.
    struct DeliveredGraphCase {
        tag: String,
        obligations: Vec<Value>,
        routes: Vec<Value>,
        checkpoints: Vec<Value>,
        acceptances: Vec<Value>,
        witness_acc_ids: Vec<String>,
        witness_route_ids: Vec<String>,
        expect_ok: bool,
    }
    fn run_delivered_graph_test(case: DeliveredGraphCase) -> Result<(), Box<dyn Error>> {
        let DeliveredGraphCase {
            tag,
            obligations,
            routes,
            checkpoints,
            acceptances,
            witness_acc_ids,
            witness_route_ids,
            expect_ok,
        } = case;
        let td = tempdir()?;
        let ws = td.path().join("ws");
        let root_stmt = obligations[0]["claim"]["statement"]
            .as_str()
            .ok_or("root stmt")?;
        let mut ws_rev = init_problem_with_openai_route(&ws, root_stmt)?;
        let store = ResearchStore::open(&ws, false)?;
        let arts = store.build_artifact_store();
        let contract = build_contract("n-root", root_stmt, "reviewed");
        let cdig = compute_canonical_digest(&contract)?;
        let attack_root = format!("/tmp/r18-p16-{tag}");
        let obj_id = "objective-000001";
        let ptr_key = compute_canonical_digest(&json!({
            "attack_root": attack_root,
            "objective_id": obj_id
        }))?;

        let mut ob_cids: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        for ob in &obligations {
            if let (Some(oid), Some(cl)) = (ob.get("id").and_then(Value::as_str), ob.get("claim")) {
                ob_cids.insert(oid.to_string(), compute_claim_identity(cl)?);
            }
        }
        let mut route_imp_by_id: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        for rt in &routes {
            if let Some(rid) = rt.get("id").and_then(Value::as_str) {
                let conc = rt.get("conclusion").and_then(Value::as_str).unwrap_or("");
                let prems: Vec<&str> = rt
                    .get("premises")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let prem_claims: Vec<Value> = prems
                    .iter()
                    .map(|pid| {
                        json!({
                            "obligation_id": pid,
                            "claim_identity": ob_cids.get(*pid).cloned(),
                        })
                    })
                    .collect();
                let mut imm = serde_json::Map::new();
                imm.insert("id".into(), json!(rid));
                imm.insert("conclusion".into(), json!(conc));
                imm.insert(
                    "conclusion_claim_identity".into(),
                    json!(ob_cids.get(conc).cloned()),
                );
                imm.insert("premises".into(), json!(prems));
                imm.insert("premise_claims".into(), json!(prem_claims));
                if let Some(cls) = rt
                    .get("classification")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    imm.insert("classification".into(), json!(cls));
                }
                let imp_dig = compute_canonical_digest(&json!({
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": rid,
                    "route": Value::Object(imm),
                }))?;
                route_imp_by_id.insert(rid.to_string(), imp_dig);
            }
        }
        let mut cks_with_sha = Vec::with_capacity(checkpoints.len());
        let mut accs_with_review = Vec::with_capacity(acceptances.len());
        let mut acc_review_records: Vec<(String, Value)> = Vec::new();
        for (ck, acc) in checkpoints.iter().zip(acceptances.iter()) {
            let aid = acc["id"].as_str().ok_or("aid")?;
            let cid = acc["checkpoint_id"].as_str().ok_or("cid")?;
            let asg_id = format!("asg-{aid}");
            let run_id = format!("run-{aid}");
            let rev_id = format!("rev-{aid}");
            let mut cand_val = ck["result_candidate"].clone();
            if cand_val.get("outcome").and_then(Value::as_str) == Some("reduction")
                && let Some(rid) = cand_val.get("route_id").and_then(Value::as_str)
                && let Some(imp_dig) = route_imp_by_id.get(rid)
            {
                cand_val["route_implication_digest"] = json!(imp_dig);
            }
            let cand_dig = compute_canonical_digest(&cand_val)?;
            let mut pkt_obj = json!({
                "id": cid,
                "obligation_id": ck["obligation_id"],
                "kind": ck["kind"],
                "claim": ck["claim"],
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": cid,
                "result_candidate": cand_val,
                "subject_envelope": {
                    "schema_version": 2,
                    "objective_id": obj_id,
                    "contract_digest": cdig,
                    "target_id": cid
                }
            });
            if let Some(rid) = ck.get("route_id").filter(|v| !v.is_null()) {
                pkt_obj["route_id"] = rid.clone();
            }
            let ck_sha = compute_canonical_digest(&pkt_obj)?;
            let out_doc = json!({
                "decision": "approve",
                "objective_id": obj_id,
                "contract_digest": cdig,
                "target_id": cid,
                "packet_sha256": ck_sha,
                "checkpoint_sha256": ck_sha,
                "reviewer_id": rev_id,
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            });
            let out_bytes = encode_canonical_json(&out_doc)?;
            let out_ref = arts.put_bytes(out_bytes.as_bytes(), "application/json")?;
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
                        "objective_id": obj_id,
                        "contract_digest": cdig,
                        "target_id": cid,
                        "packet_sha256": ck_sha,
                        "checkpoint_sha256": ck_sha,
                        "native_packet": pkt_obj
                    }
                }),
                ws_rev,
                &format!("ca-{aid}"),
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
                    "context_evidence": build_verified_context_evidence(),
                    "request": {"tools": [], "store": false, "retention_control": "sent_store_false"}
                }),
                ws_rev,
                &format!("rr-{aid}"),
            )?["revision"]
                .as_u64()
                .ok_or("rev")?;
            let mut ck2 = ck.clone();
            ck2["result_candidate"] = cand_val;
            ck2["result_candidate_digest"] = json!(cand_dig);
            ck2["checkpoint_sha256"] = json!(ck_sha);
            cks_with_sha.push(ck2);
            let mut a2 = acc.clone();
            a2["result_candidate_digest"] = json!(cand_dig);
            a2["checkpoint_sha256"] = json!(ck_sha);
            a2["review_assignment_id"] = json!(asg_id);
            a2["acceptance_policy_version"] = json!(2);
            a2["attestation_invocation_id"] = json!(run_id);
            a2["attestation_output_digest"] = json!(out_ref.sha256);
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
                if let Some(val) = a2.get(key)
                    && !val.is_null()
                {
                    deliv_proj.insert(key.to_string(), val.clone());
                }
            }
            let deliv_acc_dig = compute_canonical_digest(&Value::Object(deliv_proj))?;
            accs_with_review.push(a2);
            let link_key = compute_canonical_digest(&json!({
                "attack_root": attack_root,
                "objective_id": obj_id,
                "acceptance_id": aid
            }))?;
            acc_review_records.push((
                link_key,
                json!({
                    "attack_root": attack_root,
                    "objective_id": obj_id,
                    "acceptance_id": aid,
                    "checkpoint_id": cid,
                    "delivered_acceptance_digest": deliv_acc_dig,
                    "checkpoint_sha256": ck_sha,
                    "review_assignment_id": asg_id,
                    "attestation_invocation_id": run_id,
                    "attestation_output_digest": out_ref.sha256,
                    "strict_envelope": true,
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
        }

        let summary = json!({
            "schema_version": 1,
            "summary_policy_version": 2,
            "objective_id": obj_id,
            "attack_root": attack_root,
            "contract": contract,
            "state": {
                "proof_status": "proved",
                "execution_status": "resolved",
                "witness_mode": "strict_v2",
                "closure_digest": null,
                "root_resolution_eligible": true,
                "root_resolution_outcome": "proof",
                "root_witness_kind": "reduction_proof",
                "root_witness_acceptance_ids": witness_acc_ids,
                "root_witness_route_ids": witness_route_ids
            },
            "obligations": obligations,
            "routes": routes,
            "checkpoints": cks_with_sha,
            "acceptances": accs_with_review,
            "retreats": [],
            "failed_strategies": [],
            "nodes": [],
            "totals": {"moves": 1, "runs": 1, "elapsed_seconds": null, "workers": 1, "timeout_seconds": 60, "historical_usage": "known"}
        });
        let dig = compute_canonical_digest(&summary)?;
        let ws_rev = store.mutate_serialized("test.seed_p16", json!({}), "s-p16", |tx, _| {
            for (k, v) in &acc_review_records {
                tx.put_record("native_acceptance_review", k, v.clone())?;
            }
            tx.put_record("native_attempt", &dig, summary.clone())?;
            tx.put_record(
                "native_attempt_current",
                &ptr_key,
                json!({
                    "attack_root": attack_root,
                    "objective_id": obj_id,
                    "native_attempt_digest": dig,
                    "summary_policy_version": 2,
                    "recorded_revision": 1
                }),
            )?;
            Ok(json!({}))
        })?["revision"]
            .as_u64()
            .ok_or("ws_rev")?;

        let t0 = Instant::now();
        let res = record_problem_attempt(
            &ws,
            json!({
                "id": "pa-p16",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig, "applicability": "direct"},
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            ws_rev,
            "pa-p16",
        );
        let elapsed = t0.elapsed();
        assert!(
            elapsed.as_secs_f64() < 15.0,
            "{tag}: memoized validation took too long: {elapsed:?}"
        );
        if expect_ok {
            res.map_err(|e| format!("{tag}: expected valid witness to succeed, got: {e}"))?;
        } else {
            let err = res
                .err()
                .ok_or_else(|| format!("{tag}: extraneous witness ID must be rejected"))?;
            let msg = err.to_string();
            assert!(
                msg.contains("native_attempt_witness_mismatch")
                    && (msg.contains("do not compose") || msg.contains("does not form")),
                "{tag}: expected native_attempt_witness_mismatch with composition diagnostic, got: {msg}"
            );
        }
        Ok(())
    }

    let mk_proof_pair =
        |idx: usize, oid: &str, claim: &Value| -> Result<(Value, Value), Box<dyn Error>> {
            let cid_str = format!("checkpoint-{idx:06}");
            let aid_str = format!("acceptance-{idx:06}");
            let claim_id = compute_claim_identity(claim)?;
            let cand = json!({
                "outcome": "proof",
                "claim_identity": claim_id,
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            });
            let cand_dig = compute_canonical_digest(&cand)?;
            let ck_sha = compute_canonical_digest(&json!({"cid": cid_str, "cand": cand_dig}))?;
            let ck = json!({
                "id": cid_str,
                "obligation_id": oid,
                "kind": "proof",
                "claim": claim,
                "claim_identity": claim_id,
                "checkpoint_sha256": ck_sha,
                "result_candidate": cand,
                "result_candidate_digest": cand_dig
            });
            let acc = json!({
                "id": aid_str,
                "obligation_id": oid,
                "checkpoint_id": cid_str,
                "status": "accepted",
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "witness_eligible": true,
                "dependency_ids": [],
                "claim": claim,
                "claim_identity": claim_id,
                "checkpoint_sha256": ck_sha,
                "result_candidate_digest": cand_dig
            });
            Ok((ck, acc))
        };

    let mk_reduction_pair = |idx: usize,
                             oid: &str,
                             rid: &str,
                             premises: &[String],
                             claim: &Value|
     -> Result<(Value, Value), Box<dyn Error>> {
        let cid_str = format!("checkpoint-{idx:06}");
        let aid_str = format!("acceptance-{idx:06}");
        let claim_id = compute_claim_identity(claim)?;
        let cand = json!({
            "outcome": "reduction",
            "claim_identity": claim_id,
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": [],
            "route_id": rid,
            "premise_obligation_ids": premises
        });
        let cand_dig = compute_canonical_digest(&cand)?;
        let ck_sha = compute_canonical_digest(&json!({"cid": cid_str, "cand": cand_dig}))?;
        let ck = json!({
            "id": cid_str,
            "obligation_id": oid,
            "kind": "reduction",
            "route_id": rid,
            "claim": claim,
            "claim_identity": claim_id,
            "checkpoint_sha256": ck_sha,
            "result_candidate": cand,
            "result_candidate_digest": cand_dig
        });
        let acc = json!({
            "id": aid_str,
            "obligation_id": oid,
            "checkpoint_id": cid_str,
            "route_id": rid,
            "status": "accepted",
            "outcome": "reduction",
            "classification": "analytical",
            "standard": "reviewed",
            "witness_eligible": true,
            "dependency_ids": [],
            "claim": claim,
            "claim_identity": claim_id,
            "checkpoint_sha256": ck_sha,
            "result_candidate_digest": cand_dig
        });
        Ok((ck, acc))
    };

    // Part A: 35-node two-predecessor Fibonacci diamond DAG (exponential ~9M paths without memoization!).
    {
        let n = 35usize;
        let mut obs = Vec::new();
        let mut routes = Vec::new();
        let mut cks = Vec::new();
        let mut accs = Vec::new();
        let mut w_accs = Vec::new();
        let mut w_routes = Vec::new();
        for i in 1..=n {
            let oid = format!("obligation-{i:06}");
            let stmt = format!(
                "For every positive integer k >= 1, Fibonacci DAG property FibDAG_{i}(k) holds."
            );
            let cl = build_claim(&stmt, &format!("fib_{i}"), "reviewed");
            obs.push(
                json!({"id": oid, "status": "accepted", "proof_policy": "reviewed", "claim": cl}),
            );
            if i <= n - 2 {
                let rid = format!("route-{i:06}");
                let p1 = format!("obligation-{:06}", i + 1);
                let p2 = format!("obligation-{:06}", i + 2);
                let (ck, acc) = mk_reduction_pair(i, &oid, &rid, &[p1.clone(), p2.clone()], &cl)?;
                let red_aid = acc["id"].as_str().ok_or("aid")?.to_string();
                routes.push(json!({
                    "id": rid,
                    "status": "established",
                    "conclusion": oid,
                    "premises": [p1, p2],
                    "establishment": {
                        "kind": "reduction_acceptance",
                        "acceptance_id": red_aid
                    }
                }));
                w_accs.push(red_aid);
                w_routes.push(rid);
                cks.push(ck);
                accs.push(acc);
            } else {
                let (ck, acc) = mk_proof_pair(i, &oid, &cl)?;
                w_accs.push(acc["id"].as_str().ok_or("aid")?.to_string());
                cks.push(ck);
                accs.push(acc);
            }
        }
        run_delivered_graph_test(DeliveredGraphCase {
            tag: "fib35".into(),
            obligations: obs,
            routes,
            checkpoints: cks,
            acceptances: accs,
            witness_acc_ids: w_accs,
            witness_route_ids: w_routes,
            expect_ok: true,
        })?;
    }

    // Part B: 7-stage binary-choice chain (2^7 = 128 > 64 combinations!) selecting the 128th route combination!
    {
        let stages = 7usize;
        let mut obs = Vec::new();
        let mut routes = Vec::new();
        let mut cks = Vec::new();
        let mut accs = Vec::new();
        let mut w_accs = Vec::new();
        let mut w_routes = Vec::new();
        let mut next_idx = 1usize;
        for s in 1..=stages + 1 {
            let oid = format!("obligation-{s:06}");
            let stmt = format!(
                "For every positive integer k >= 1, binary choice chain property ChoiceChain_{s}(k) holds."
            );
            let cl = build_claim(&stmt, &format!("choice_{s}"), "reviewed");
            obs.push(
                json!({"id": oid, "status": "accepted", "proof_policy": "reviewed", "claim": cl}),
            );
            if s <= stages {
                let next_oid = format!("obligation-{:06}", s + 1);
                for branch in 0..2usize {
                    let rid = format!("route-{s:02}-{branch}");
                    let (ck, acc) = mk_reduction_pair(
                        next_idx,
                        &oid,
                        &rid,
                        std::slice::from_ref(&next_oid),
                        &cl,
                    )?;
                    next_idx += 1;
                    let red_aid = acc["id"].as_str().ok_or("aid")?.to_string();
                    routes.push(json!({
                        "id": rid,
                        "status": "established",
                        "conclusion": oid,
                        "premises": [next_oid],
                        "establishment": {
                            "kind": "reduction_acceptance",
                            "acceptance_id": red_aid
                        }
                    }));
                    // Select branch == 1 (lexicographically last -> 128th combination!).
                    if branch == 1 {
                        w_accs.push(red_aid);
                        w_routes.push(rid);
                    }
                    cks.push(ck);
                    accs.push(acc);
                }
            } else {
                let (ck, acc) = mk_proof_pair(next_idx, &oid, &cl)?;
                next_idx += 1;
                w_accs.push(acc["id"].as_str().ok_or("aid")?.to_string());
                cks.push(ck);
                accs.push(acc);
            }
        }
        // Positive: 128th combination passes cleanly without 64-witness truncation!
        run_delivered_graph_test(DeliveredGraphCase {
            tag: "choice128-ok".into(),
            obligations: obs.clone(),
            routes: routes.clone(),
            checkpoints: cks.clone(),
            acceptances: accs.clone(),
            witness_acc_ids: w_accs.clone(),
            witness_route_ids: w_routes.clone(),
            expect_ok: true,
        })?;
        // Negative 1: adding 1 extraneous valid acceptance ID fails!
        let mut bad_w_accs = w_accs.clone();
        bad_w_accs.push(accs[0]["id"].as_str().ok_or("a0")?.to_string());
        run_delivered_graph_test(DeliveredGraphCase {
            tag: "choice128-extra-acc".into(),
            obligations: obs.clone(),
            routes: routes.clone(),
            checkpoints: cks.clone(),
            acceptances: accs.clone(),
            witness_acc_ids: bad_w_accs,
            witness_route_ids: w_routes.clone(),
            expect_ok: false,
        })?;
        // Negative 2: adding 1 extraneous valid route ID fails!
        let mut bad_w_routes = w_routes;
        bad_w_routes.push("route-01-0".to_string());
        run_delivered_graph_test(DeliveredGraphCase {
            tag: "choice128-extra-route".into(),
            obligations: obs,
            routes,
            checkpoints: cks,
            acceptances: accs,
            witness_acc_ids: w_accs,
            witness_route_ids: bad_w_routes,
            expect_ok: false,
        })?;
    }
    Ok(())
}

// =========================================================================
// 8 (P2-1): Colab manifest validation aligns terminal status/exit_code with
// stream_drain_incomplete and refuses listing stdout/stderr as missing_outputs.
// =========================================================================
#[tokio::test]
async fn round18_p2_1_colab_stream_drain_and_missing_stdio_refused() -> TestResult {
    let td = tempdir()?;
    let sync_root = td.path().join("sync");
    let job_id = "job-r18-p21";
    let job_dir = sync_root.join("jobs").join(job_id);
    fs::create_dir_all(&job_dir)?;
    let script_bytes = b"import json, pathlib\npathlib.Path('a.json').write_text(json.dumps({'v': 1}))\nprint(json.dumps({'metric': 1.0}))\n";
    fs::write(job_dir.join("run.py"), script_bytes)?;
    let cfg = json!({
        "admission_id": "adm-r18-p21",
        "interpreter": "python3",
        "script": "run.py",
        "timeout_seconds": 30.0,
        "seed": 1,
        "files": [{"path": "run.py", "sha256": compute_sha256_hex(script_bytes)}],
        "outputs": [{"id": "a", "path": "a.json", "optional": false}]
    });
    let cfg_sha = compute_canonical_digest(&cfg)?;
    let job_doc = json!({
        "schema_version": 2,
        "job_id": job_id,
        "admission_id": "adm-r18-p21",
        "config_sha256": cfg_sha,
        "config": cfg
    });
    let job_sha = compute_canonical_digest(&job_doc)?;
    let nonce = "nonce-r18-p21";
    let worker = json!({
        "worker_nonce": nonce,
        "runtime": {"kind": "exactory-rust", "version": env!("CARGO_PKG_VERSION")},
        "job_sha256": job_sha
    });
    fs::create_dir_all(job_dir.join("claims"))?;
    fs::write(job_dir.join("job.json"), encode_canonical_json(&job_doc)?)?;
    fs::write(job_dir.join("READY"), format!("{job_sha}\n"))?;
    fs::write(
        job_dir.join("claims").join(format!("{nonce}.json")),
        encode_canonical_json(&worker)?,
    )?;
    fs::write(job_dir.join("PROCESSED"), encode_canonical_json(&worker)?)?;
    fs::write(
        job_dir.join(format!("GO-{nonce}")),
        encode_canonical_json(&json!({
            "admission_id": "adm-r18-p21",
            "job_sha256": job_sha,
            "worker": worker
        }))?,
    )?;

    let run1 = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert_eq!(run1.executed.as_deref(), Some(job_id));
    assert!(run1.skipped_errors.is_empty());

    let res_dir = sync_root.join("results").join(job_id);
    let orig_man = fs::read(res_dir.join("manifest.json"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            res_dir.join("manifest.json"),
            fs::Permissions::from_mode(0o600),
        )?;
        fs::set_permissions(res_dir.join("DONE"), fs::Permissions::from_mode(0o600))?;
    }

    type MutFn = fn(&mut Value);
    let bad_cases: &[(&str, MutFn)] = &[
        ("completed_with_stream_drain_incomplete", |m| {
            m["terminal"]["status"] = json!("completed");
            m["terminal"]["exit_code"] = json!(0);
            m["terminal"]["stream_drain_incomplete"] = json!(true);
        }),
        ("failed_with_stream_drain_incomplete", |m| {
            m["terminal"]["status"] = json!("failed");
            m["terminal"]["exit_code"] = json!(1);
            m["terminal"]["stream_drain_incomplete"] = json!(true);
        }),
        ("failed_missing_stdout", |m| {
            m["terminal"]["status"] = json!("failed");
            m["terminal"]["exit_code"] = json!(1);
            m["missing_outputs"] = json!(["stdout"]);
            m["terminal"]["missing_outputs"] = json!(["stdout"]);
            if let Some(arr) = m["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("stdout"));
            }
            if let Some(arr) = m["terminal"]["output_seal"]["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("stdout"));
            }
        }),
        ("failed_missing_stderr", |m| {
            m["terminal"]["status"] = json!("failed");
            m["terminal"]["exit_code"] = json!(1);
            m["missing_outputs"] = json!(["stderr"]);
            m["terminal"]["missing_outputs"] = json!(["stderr"]);
            if let Some(arr) = m["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("stderr"));
            }
            if let Some(arr) = m["terminal"]["output_seal"]["files"].as_array_mut() {
                arr.retain(|e| e["path"] != json!("stderr"));
            }
        }),
    ];
    for (label, f) in bad_cases {
        let mut man: Value = serde_json::from_slice(&orig_man)?;
        f(&mut man);
        let bytes = encode_canonical_json(&man)?.into_bytes();
        fs::write(res_dir.join("manifest.json"), &bytes)?;
        fs::write(
            res_dir.join("DONE"),
            format!("{}\n", compute_sha256_hex(&bytes)),
        )?;
        let scan = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        assert!(
            scan.skipped_errors.iter().any(|e| {
                let s = e.to_string();
                s.contains(job_id) && s.contains("operator_recovery_required")
            }),
            "P2-1 '{label}' must fail validation and require operator recovery: {:?}",
            scan.skipped_errors
        );
    }

    // Positive control: failed run with stream_drain_incomplete=false and missing declared output (while stdout+stderr remain sealed) passes!
    let mut good_fail: Value = serde_json::from_slice(&orig_man)?;
    good_fail["terminal"]["status"] = json!("failed");
    good_fail["terminal"]["exit_code"] = json!(1);
    good_fail["terminal"]["stream_drain_incomplete"] = json!(false);
    good_fail["missing_outputs"] = json!(["work/a.json"]);
    good_fail["terminal"]["missing_outputs"] = json!(["work/a.json"]);
    if let Some(arr) = good_fail["files"].as_array_mut() {
        arr.retain(|e| e["path"] != json!("work/a.json"));
    }
    if let Some(arr) = good_fail["terminal"]["output_seal"]["files"].as_array_mut() {
        arr.retain(|e| e["path"] != json!("work/a.json"));
    }
    let gf_bytes = encode_canonical_json(&good_fail)?.into_bytes();
    fs::write(res_dir.join("manifest.json"), &gf_bytes)?;
    fs::write(
        res_dir.join("DONE"),
        format!("{}\n", compute_sha256_hex(&gf_bytes)),
    )?;
    let scan_ok = serve_colab_once(&sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert!(
        scan_ok.skipped_errors.is_empty(),
        "valid failed Colab manifest with sealed stdout/stderr must pass rescan: {:?}",
        scan_ok.skipped_errors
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
