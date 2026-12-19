use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::math_search::{
    AttestationResolver, STANDING_LOCAL_UNATTESTED_REVIEW, SearchCommandRequest,
    WorkspaceAttestationResolver, execute_search_command, execute_search_command_with_resolver,
    resolve_parent_research_store_root,
};
use exactory_core::problem::{
    assess_problem_post_readiness, compute_statement_digest, export_problem_bundle_with_kind,
    init_problem_workspace, record_problem_attempt, record_problem_candidate,
    record_problem_statement,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, PROBLEM_REVIEW_PROTOCOL, PROBLEM_REVIEW_PROTOCOL_V6,
    create_review_assignment, record_review_run, record_route_probe, record_value_review,
    register_review_route,
};
use exactory_core::store::{
    ArtifactRef, ResearchStore, compute_canonical_digest, encode_canonical_json,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

type TestResult = Result<(), Box<dyn Error>>;

const SAMPLE_STATEMENT: &str =
    "For every integer n >= 1, determine the exact maximum value of f(n) over admissible graphs.";
const SAMPLE_CRITERIA: &str = "Provide a complete proof establishing the exact value of f(n) for every integer n >= 1, or construct a counterexample.";

struct AssignmentSpec<'a> {
    assignment_id: &'a str,
    run_id: &'a str,
    role: &'a str,
    reviewer_id: &'a str,
    context: Value,
}

struct SearchFixture {
    objective_id: String,
    contract_digest: String,
    checkpoint_id: String,
    checkpoint_sha256: String,
    checkpoint_packet: Value,
    step_dir: PathBuf,
    log_bytes: Vec<u8>,
    log_sha256: String,
    result_sha256: String,
    revision: u64,
}

fn extract_rev(receipt: &Value) -> Result<u64, Box<dyn Error>> {
    receipt["revision"]
        .as_u64()
        .ok_or_else(|| format!("missing revision in {receipt}").into())
}

fn build_verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire"
    })
}

fn build_rubric_grades(accessibility: &str, b1: u64, b2: u64) -> Value {
    json!({
        "admission": {
            "A1": "pass",
            "A2": "pass",
            "A3": "pass",
            "A4": "pass",
            "A5": "pass",
            "A6": "pass",
            "A7": "pass"
        },
        "significance": {"B1": b1, "B2": b2},
        "priority": 2,
        "attempt": "pass",
        "accessibility": accessibility,
        "calibration": "pass"
    })
}

fn build_result_review_payload(
    review_id: &str,
    assignment_id: &str,
    status: &str,
    grades: Option<Value>,
) -> Value {
    let mut payload = json!({
        "id": review_id,
        "dossier_id": "stmt-1",
        "assignment_id": assignment_id,
        "stage": "result",
        "support": "strong",
        "value": {
            "status": status,
            "objective_adequacy": "adequate",
            "method_adequacy": "adequate",
            "assurances": [
                {"check": "problem_statement", "status": "passed"},
                {"check": "problem_openness", "status": "passed"},
                {"check": "problem_value", "status": "passed"},
                {"check": "problem_citations", "status": "passed"},
                {"check": "stop", "status": "passed"}
            ]
        },
        "objections": [],
        "limitations": []
    });
    if let (Some(grades_val), Some(obj)) = (grades, payload.as_object_mut()) {
        obj.insert("grades".into(), grades_val);
    }
    payload
}

fn init_problem_workspace_with_verified_route(
    protocol: &str,
) -> Result<(TempDir, ArtifactRef, u64), Box<dyn Error>> {
    let ws = tempdir()?;
    let root = ws.path();
    let mut rev = extract_rev(&init_problem_workspace(
        root,
        json!({
            "slug": "wave-a1-fixture",
            "area": "math.CO",
            "field": "extremal combinatorics",
            "authors": ["author-1"],
            "review_protocol": protocol
        }),
        0,
        "req-init",
    )?)?;
    rev = extract_rev(&register_review_route(
        root,
        json!({
            "id": "route-1",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "req-route",
    )?)?;
    rev = extract_rev(&record_route_probe(
        root,
        json!({
            "id": "probe-1",
            "route_id": "route-1",
            "status": "completed",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "observed_text": "allow-1 evid-1",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": {
                "tools": [],
                "store": false,
                "retention_control": "sent_store_false"
            },
            "context_evidence": build_verified_context_evidence()
        }),
        rev,
        "req-probe",
    )?)?;
    let out_ref = ResearchStore::open(root, false)?
        .build_artifact_store()
        .put_bytes(b"review output fixture", "text/plain")?;
    Ok((ws, out_ref, rev))
}

fn record_completed_assignment(
    workspace: &Path,
    spec: AssignmentSpec<'_>,
    output_ref: &ArtifactRef,
    rev: u64,
) -> Result<u64, Box<dyn Error>> {
    let next_rev = extract_rev(&create_review_assignment(
        workspace,
        json!({
            "id": spec.assignment_id,
            "route_id": "route-1",
            "dossier_id": "stmt-1",
            "role": spec.role,
            "reviewer_id": spec.reviewer_id,
            "author_id": "author-1",
            "context": spec.context
        }),
        rev,
        &format!("req-{}", spec.assignment_id),
    )?)?;
    let run_rcpt = record_review_run(
        workspace,
        json!({
            "id": spec.run_id,
            "assignment_id": spec.assignment_id,
            "status": "completed",
            "output": output_ref,
            "usage": {},
            "context_evidence": build_verified_context_evidence()
        }),
        next_rev,
        &format!("req-{}", spec.run_id),
    )?;
    assert_eq!(run_rcpt["result"]["route_id"], json!("route-1"));
    extract_rev(&run_rcpt)
}

fn record_completed_result_assignment(
    workspace: &Path,
    assignment_id: &str,
    run_id: &str,
    reviewer_id: &str,
    output_ref: &ArtifactRef,
    rev: u64,
) -> Result<u64, Box<dyn Error>> {
    record_completed_assignment(
        workspace,
        AssignmentSpec {
            assignment_id,
            run_id,
            role: "result",
            reviewer_id,
            context: json!({}),
        },
        output_ref,
        rev,
    )
}

fn seed_stored_result_reviews(
    protocol: &str,
    first_grades: Option<Value>,
    second_grades: Option<Value>,
) -> Result<TempDir, Box<dyn Error>> {
    let (ws, out_ref, mut rev) = init_problem_workspace_with_verified_route(protocol)?;
    let root = ws.path();
    rev = record_completed_result_assignment(root, "asg-1", "run-1", "rev-1", &out_ref, rev)?;
    rev = record_completed_result_assignment(root, "asg-2", "run-2", "rev-2", &out_ref, rev)?;

    let mut first_review =
        build_result_review_payload("vr-res-1", "asg-1", "sufficient", first_grades);
    first_review["attempt_id"] = json!("run-1");
    let mut second_review =
        build_result_review_payload("vr-res-2", "asg-2", "sufficient", second_grades);
    second_review["attempt_id"] = json!("run-2");

    let store = ResearchStore::open(root, false)?;
    let _ = store.mutate(
        "test.seed_result_reviews",
        json!({}),
        rev,
        "req-seed-reviews",
        |tx| {
            tx.put_record("value_review", "vr-res-1", first_review)?;
            tx.put_record("value_review", "vr-res-2", second_review)?;
            Ok(json!({}))
        },
    )?;
    assert!(root.join(".exactory/store-v2.json").is_file());
    Ok(ws)
}

fn has_obligation_code(readiness: &Value, code: &str) -> Result<bool, Box<dyn Error>> {
    let obligations = readiness["obligations"]
        .as_array()
        .ok_or("missing obligations array")?;
    Ok(obligations
        .iter()
        .any(|entry| entry.get("code").and_then(Value::as_str) == Some(code)))
}

fn has_obligation_for_review(
    readiness: &Value,
    code: &str,
    review_id: &str,
) -> Result<bool, Box<dyn Error>> {
    let obligations = readiness["obligations"]
        .as_array()
        .ok_or("missing obligations array")?;
    Ok(obligations.iter().any(|entry| {
        entry.get("code").and_then(Value::as_str) == Some(code)
            && entry.get("review_id").and_then(Value::as_str) == Some(review_id)
    }))
}

fn build_search_review(
    target_id: &str,
    kind: &str,
    reviewer_id: &str,
    attestation_id: &str,
    openness_outcome: Option<&str>,
) -> Value {
    let mut findings = json!({
        "statement": "ok",
        "assumptions": "ok",
        "scope": "ok",
        "dependencies": "ok",
        "policy": "ok"
    });
    if let Some(outcome) = openness_outcome {
        findings["openness"] = json!({
            "outcome": outcome,
            "statement_digest": "d".repeat(64)
        });
    }
    json!({
        "target_id": target_id,
        "kind": kind,
        "decision": "approve",
        "blocking_objections": [],
        "reviewer": {
            "id": reviewer_id,
            "attestation_id": attestation_id
        },
        "findings": findings
    })
}

fn setup_search_checkpoint(
    attack_root: &Path,
    workspace_root: Option<&Path>,
    checkpoint_kind: &str,
    contract_provenance: Option<Value>,
) -> Result<SearchFixture, Box<dyn Error>> {
    let claim = json!({
        "statement": SAMPLE_STATEMENT,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "wave-a1-scope"}
    });
    seed_study_blobs(attack_root)?;
    let mut init_spec = json!({
        "schema_version": 1,
        "original_claim": claim,
        "assumption_ids": ["A1"],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "main-attack",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 12, "max_total_runs": 10, "max_workers": 1}
    });
    if let (Some(provenance), Some(obj)) = (contract_provenance, init_spec.as_object_mut()) {
        obj.insert("authoring_provenance".into(), provenance);
    }

    let run = |command: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str| {
        execute_search_command(
            attack_root,
            &SearchCommandRequest {
                command,
                target,
                spec,
                workspace_root,
                expected_revision: Some(rev),
                request_id: Some(req_id),
                is_check: false,
            },
        )
    };

    let mut rev = extract_rev(&run("init", None, init_spec, 0, "req-init")?)?;
    rev = extract_rev(&run(
        "focus",
        None,
        json!({"session_id": "codex:sess-1", "focus_request_id": "foc-1"}),
        rev,
        "req-focus",
    )?)?;
    let prop_rcpt = run(
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "spectral",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "node-a",
            "native_parent": null,
            "claim": claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
                "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
                "strategies": [{"method": "spectral", "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
            },
            "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        rev,
        "req-propose",
    )?;
    let prop_id = prop_rcpt["result"]["proposal_id"]
        .as_str()
        .ok_or("missing proposal_id")?
        .to_string();
    rev = extract_rev(&prop_rcpt)?;
    if let Some(ws_root) = workspace_root {
        let prop_pkt = execute_search_command(
            attack_root,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(&prop_id),
                spec: json!({}),
                workspace_root,
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let prop_sha = prop_pkt["packet_sha256"]
            .as_str()
            .ok_or("missing proposal packet_sha256")?
            .to_string();
        let ws_store = ResearchStore::open(ws_root, false)?;
        let ws_rev = ws_store.load_snapshot()?.revision;
        let prop_out_bytes = serde_json::to_vec(&json!({
            "decision": "approve",
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "blocking_objections": []
        }))?;
        let prop_out_ref = ws_store
            .build_artifact_store()
            .put_bytes(&prop_out_bytes, "application/json")?;
        let _ = record_completed_assignment(
            ws_root,
            AssignmentSpec {
                assignment_id: "asg-prop-1",
                run_id: "run-prop-1",
                role: "native_math",
                reviewer_id: "prop-rev-1",
                context: json!({"target_id": prop_id, "packet_sha256": prop_sha, "native_packet": prop_pkt["packet"]}),
            },
            &prop_out_ref,
            ws_rev,
        )?;
    }
    rev = extract_rev(&run(
        "review",
        None,
        build_search_review(
            &prop_id,
            "proposal",
            "prop-rev-1",
            "review-assignment:asg-prop-1",
            None,
        ),
        rev,
        "req-prop-review",
    )?)?;
    if checkpoint_kind == "reduction" {
        let sub_prop = run(
            "propose",
            None,
            json!({
                "schema_version": 3,
                "method": "spectral",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": "node-sub",
                "native_parent": null,
                "claim": {
                    "statement": "Balanced case sub-obligation.",
                    "quantifiers": ["forall n >= 1"],
                    "assumption_ids": ["A1"],
                    "proof_policy": "reviewed",
                    "scope": {"kind": "named", "name": "wave-a1-sub"}
                },
                "route": {
                    "conclusion": "obligation-000001",
                    "premises": ["obligation-000002"]
                },
                "task": {"kind": "proof"},
                "studies": {
                    "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
                    "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
                    "strategies": [{"method": "spectral", "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
                },
                "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            rev,
            "req-propose-sub",
        )?;
        rev = extract_rev(&sub_prop)?;
    }
    let admit_rcpt = run("admit", Some(&prop_id), json!({}), rev, "req-admit")?;
    let node_id = admit_rcpt["result"]["node_id"]
        .as_str()
        .ok_or("missing node_id")?
        .to_string();
    rev = extract_rev(&admit_rcpt)?;
    rev = extract_rev(&run(
        "begin",
        Some(&node_id),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "req-begin",
    )?)?;

    let step_dir = attack_root.join("node-a/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let log_bytes = b"all deterministic checks passed\n".to_vec();
    let log_sha256 = compute_sha256_hex(&log_bytes);
    fs::write(step_dir.join("inspection.log"), &log_bytes)?;
    let mut encoded_result = encode_canonical_json(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "pass",
        "exit_code": 0,
        "log_sha256": log_sha256
    }))?;
    encoded_result.push('\n');
    let result_sha256 = compute_sha256_hex(encoded_result.as_bytes());
    fs::write(step_dir.join("result.json"), encoded_result.as_bytes())?;

    let evidence_digests: Vec<String> = vec![result_sha256.clone()];
    let mut ckpt_spec = json!({
        "kind": checkpoint_kind,
        "obligation_id": "obligation-000001",
        "claim": claim,
        "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
        "evidence_digests": evidence_digests
    });
    if checkpoint_kind == "reduction"
        && let Some(obj) = ckpt_spec.as_object_mut()
    {
        obj.insert("route_id".into(), json!("route-000001"));
    }
    let ckpt_rcpt = run(
        "checkpoint",
        Some(&node_id),
        ckpt_spec,
        rev,
        "req-checkpoint",
    )?;
    let checkpoint_id = ckpt_rcpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("missing checkpoint_id")?
        .to_string();
    rev = extract_rev(&ckpt_rcpt)?;
    let ckpt_packet = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&checkpoint_id),
            spec: json!({}),
            workspace_root,
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let checkpoint_sha256 = ckpt_packet["checkpoint_sha256"]
        .as_str()
        .ok_or("missing checkpoint_sha256")?
        .to_string();
    let objective_id = ckpt_packet["objective_id"]
        .as_str()
        .ok_or("missing objective_id")?
        .to_string();
    let contract_digest = ckpt_packet["contract_digest"]
        .as_str()
        .ok_or("missing contract_digest")?
        .to_string();

    Ok(SearchFixture {
        objective_id,
        contract_digest,
        checkpoint_id,
        checkpoint_sha256,
        checkpoint_packet: ckpt_packet["packet"].clone(),
        step_dir,
        log_bytes,
        log_sha256,
        result_sha256,
        revision: rev,
    })
}

fn accept_attested_checkpoint(
    attack_root: &Path,
    workspace_root: &Path,
    checkpoint_id: &str,
    outcome: &str,
    rev: u64,
) -> Result<(String, u64), Box<dyn Error>> {
    let reviewed = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: build_search_review(
                checkpoint_id,
                "result",
                "rev-1",
                "review-assignment:asg-res-1",
                Some("supported_open"),
            ),
            workspace_root: Some(workspace_root),
            expected_revision: Some(rev),
            request_id: Some("req-res-review"),
            is_check: false,
        },
    )?;
    let rev_after_review = extract_rev(&reviewed)?;
    let mut accept_spec = json!({
        "outcome": outcome,
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });
    if outcome == "reduction"
        && let Some(obj) = accept_spec.as_object_mut()
    {
        obj.insert("route_id".into(), json!("route-000001"));
    }
    let accepted = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(checkpoint_id),
            spec: accept_spec,
            workspace_root: Some(workspace_root),
            expected_revision: Some(rev_after_review),
            request_id: Some("req-accept"),
            is_check: false,
        },
    )?;
    let acceptance_id = accepted["result"]["acceptance_id"]
        .as_str()
        .ok_or("missing acceptance_id")?
        .to_string();
    Ok((acceptance_id, extract_rev(&accepted)?))
}

#[test]
fn select_active_stage_reviews_checks_same_pair_for_independence_and_grades() -> TestResult {
    let (ws, out_ref, mut rev) =
        init_problem_workspace_with_verified_route(PROBLEM_REVIEW_PROTOCOL_V6)?;
    let root = ws.path();
    let shortfall_grades = build_rubric_grades("E-A", 2, 2);
    let passing_grades = build_rubric_grades("E-F", 2, 1);

    // Non-monotonic lexicographic IDs: both lexicographic prefix ("res-a-old-1", "res-c-same-b")
    // and suffix ("res-m-old-2", "res-z-same-a") pair distinct actors, whereas the two
    // insertion-newest reviews ("res-z-same-a", "res-c-same-b") share actor "rev-3".
    for (idx, (review_id, reviewer_id, status, grades)) in [
        (
            "res-a-old-1",
            "rev-1",
            "insufficient",
            shortfall_grades.clone(),
        ),
        ("res-m-old-2", "rev-2", "insufficient", shortfall_grades),
        (
            "res-z-same-a",
            "rev-3",
            "sufficient",
            passing_grades.clone(),
        ),
        (
            "res-c-same-b",
            "rev-3",
            "sufficient",
            passing_grades.clone(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let asg_id = format!("asg-{idx}");
        let run_id = format!("run-{idx}");
        rev =
            record_completed_result_assignment(root, &asg_id, &run_id, reviewer_id, &out_ref, rev)?;
        let payload = build_result_review_payload(review_id, &asg_id, status, Some(grades));
        rev = extract_rev(&record_value_review(
            root,
            payload,
            rev,
            &format!("req-vr-{idx}"),
        )?)?;
    }

    let pending_readiness = assess_problem_post_readiness(root)?;
    assert!(
        has_obligation_code(&pending_readiness, "problem_result_pending")?,
        "expected problem_result_pending for duplicate insertion-newest actor: {pending_readiness}"
    );
    assert!(
        !has_obligation_code(&pending_readiness, "problem_rubric_shortfall")?,
        "did not expect rubric shortfall while active pair fails independence: {pending_readiness}"
    );

    // Replace with two insertion-newest independent sufficient reviews carrying lexicographically
    // smaller IDs than "res-m-old-2" and "res-z-same-a"; older rubric shortfalls must not leak.
    for (idx, (review_id, reviewer_id)) in [("res-b-final-1", "rev-4"), ("res-d-final-2", "rev-5")]
        .into_iter()
        .enumerate()
    {
        let asg_id = format!("asg-final-{idx}");
        let run_id = format!("run-final-{idx}");
        rev =
            record_completed_result_assignment(root, &asg_id, &run_id, reviewer_id, &out_ref, rev)?;
        let payload = build_result_review_payload(
            review_id,
            &asg_id,
            "sufficient",
            Some(passing_grades.clone()),
        );
        rev = extract_rev(&record_value_review(
            root,
            payload,
            rev,
            &format!("req-vr-final-{idx}"),
        )?)?;
    }

    let cleared_readiness = assess_problem_post_readiness(root)?;
    for forbidden_code in [
        "problem_result_pending",
        "problem_result_not_sufficient",
        "problem_checks_incomplete",
        "problem_rubric_shortfall",
    ] {
        assert!(
            !has_obligation_code(&cleared_readiness, forbidden_code)?,
            "unexpected obligation '{forbidden_code}' in {cleared_readiness}"
        );
    }
    Ok(())
}

#[test]
fn v6_result_review_requires_valid_top_level_grades_and_emits_documented_codes() -> TestResult {
    let (ws, out_ref, mut rev) =
        init_problem_workspace_with_verified_route(PROBLEM_REVIEW_PROTOCOL_V6)?;
    let root = ws.path();
    let store = ResearchStore::open(root, false)?;

    for (label, grades, expected_fragment) in [
        (
            "missing",
            None,
            "v6 result value_review requires top-level grades",
        ),
        (
            "null",
            Some(Value::Null),
            "v6 result value_review requires top-level grades",
        ),
        (
            "invalid",
            Some(json!({"admission": "not-an-object"})),
            "review.value",
        ),
    ] {
        let asg_id = format!("asg-{label}");
        let run_id = format!("run-{label}");
        let reviewer_id = format!("rev-{label}");
        rev = record_completed_result_assignment(
            root,
            &asg_id,
            &run_id,
            &reviewer_id,
            &out_ref,
            rev,
        )?;
        let mut payload =
            build_result_review_payload(&format!("vr-{label}"), &asg_id, "sufficient", None);
        if let Some(grades_val) = grades {
            payload["grades"] = grades_val;
        }
        let err = record_value_review(root, payload, rev, &format!("req-vr-{label}"))
            .err()
            .ok_or_else(|| format!("expected v6 result review rejection for '{label}' grades"))?;
        assert!(
            err.to_string().contains(expected_fragment),
            "unexpected error for '{label}': {err}"
        );
        // Reload because record_value_review persists an automatic refusal record on rejection.
        rev = store.load_snapshot()?.revision;
    }

    let passing_grades = build_rubric_grades("E-F", 2, 1);

    let ws_missing = seed_stored_result_reviews(
        PROBLEM_REVIEW_PROTOCOL_V6,
        None,
        Some(passing_grades.clone()),
    )?;
    let missing_readiness = assess_problem_post_readiness(ws_missing.path())?;
    assert!(
        has_obligation_for_review(
            &missing_readiness,
            "problem_rubric_review_required",
            "vr-res-1"
        )?,
        "expected problem_rubric_review_required: {missing_readiness}"
    );
    assert!(!has_obligation_code(
        &missing_readiness,
        "problem_rubric_regrade_required"
    )?);

    let ws_malformed = seed_stored_result_reviews(
        PROBLEM_REVIEW_PROTOCOL_V6,
        Some(json!({"admission": "malformed"})),
        Some(passing_grades),
    )?;
    let malformed_readiness = assess_problem_post_readiness(ws_malformed.path())?;
    assert!(
        has_obligation_for_review(
            &malformed_readiness,
            "problem_rubric_regrade_required",
            "vr-res-1"
        )?,
        "expected problem_rubric_regrade_required: {malformed_readiness}"
    );
    assert!(!has_obligation_code(
        &malformed_readiness,
        "problem_rubric_review_required"
    )?);

    let ws_v5 = seed_stored_result_reviews(PROBLEM_REVIEW_PROTOCOL, None, None)?;
    let v5_readiness = assess_problem_post_readiness(ws_v5.path())?;
    assert!(!has_obligation_code(
        &v5_readiness,
        "problem_result_pending"
    )?);
    assert!(!has_obligation_code(
        &v5_readiness,
        "problem_rubric_review_required"
    )?);
    assert!(!has_obligation_code(
        &v5_readiness,
        "problem_rubric_regrade_required"
    )?);
    Ok(())
}

#[test]
fn problem_statement_persists_optional_authoring_provenance() -> TestResult {
    let base_statement = json!({
        "id": "stmt-1",
        "title": "Sharp extremal graph bound",
        "area": "math.CO",
        "statement": SAMPLE_STATEMENT,
        "resolution_criteria": SAMPLE_CRITERIA,
        "neighbours": []
    });

    let ws_plain = tempdir()?;
    let rev_plain = extract_rev(&init_problem_workspace(
        ws_plain.path(),
        json!({
            "slug": "plain-stmt",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init-plain",
    )?)?;
    let plain_rcpt = record_problem_statement(
        ws_plain.path(),
        base_statement.clone(),
        rev_plain,
        "req-stmt",
    )?;
    assert!(plain_rcpt["result"].get("authoring_provenance").is_none());
    let plain_digest = plain_rcpt["result"]["statement_digest"]
        .as_str()
        .ok_or("missing plain statement_digest")?;
    assert_eq!(
        plain_digest,
        compute_statement_digest(&plain_rcpt["result"])?
    );

    let ws_prov = tempdir()?;
    let rev_prov = extract_rev(&init_problem_workspace(
        ws_prov.path(),
        json!({
            "slug": "prov-stmt",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init-prov",
    )?)?;
    let mut with_prov = base_statement;
    with_prov["authoring_provenance"] = json!([
        {"model_family": "OpenAI", "serving_provider": "OpenAI"},
        {"model_family": "Anthropic", "serving_provider": "Anthropic"}
    ]);
    let prov_rcpt = record_problem_statement(ws_prov.path(), with_prov, rev_prov, "req-stmt")?;
    let expected_provenance = json!([
        {"model_family": "openai", "serving_provider": "openai"},
        {"model_family": "anthropic", "serving_provider": "anthropic"}
    ]);
    assert_eq!(
        prov_rcpt["result"]["authoring_provenance"],
        expected_provenance
    );
    assert_eq!(prov_rcpt["result"]["statement_digest"], json!(plain_digest));
    assert_eq!(
        compute_statement_digest(&prov_rcpt["result"])?,
        plain_digest
    );

    let stored_stmt = ResearchStore::open(ws_prov.path(), false)?
        .load_snapshot()?
        .get_record("problem_statement", "stmt-1")
        .cloned()
        .ok_or("missing stored problem_statement")?;
    assert_eq!(stored_stmt["authoring_provenance"], expected_provenance);
    assert_eq!(stored_stmt["statement_digest"], json!(plain_digest));
    Ok(())
}

#[test]
fn export_readiness_and_manifest_include_standing_disjoint_and_source_kind_including_early_return()
-> TestResult {
    let ws = tempdir()?;
    let root = ws.path();
    let mut rev = extract_rev(&init_problem_workspace(
        root,
        json!({
            "slug": "early-return-export",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?)?;
    let ev_ref = ResearchStore::open(root, false)?
        .build_artifact_store()
        .put_bytes(b"candidate source evidence", "text/plain")?;
    rev = extract_rev(&record_problem_candidate(
        root,
        json!({
            "id": "cand-1",
            "previous": null,
            "statement": SAMPLE_STATEMENT,
            "nearest_statements": ["For every integer n >= 1, does f(n) <= 2n^2 hold?"],
            "open_item": "Exact maximum value of f(n) over admissible graphs.",
            "expected_tie": "Matches the open threshold in the cited survey.",
            "source": {"kind": "literature", "reference": "survey", "evidence": [ev_ref]},
            "observation": "Open in survey.",
            "neighbours": [],
            "potential": {"significance": {"B1": 2, "B2": 1}, "priority": 2, "readiness": "pass"},
            "notes": "fixture",
            "disposition": {"status": "open", "reason": "initial", "evidence_needed": null}
        }),
        rev,
        "req-cand",
    )?)?;
    let _ = extract_rev(&record_problem_statement(
        root,
        json!({
            "id": "stmt-1",
            "title": "Early return standing fixture",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "neighbours": [],
            "candidate_id": "cand-1",
            "authoring_provenance": [{"model_family": "google", "serving_provider": "google"}]
        }),
        rev,
        "req-stmt",
    )?)?;

    // No result reviews recorded, exercising the early return in evaluate_problem_reviews.
    let readiness = assess_problem_post_readiness(root)?;
    assert_eq!(readiness["ready"], json!(false));
    assert!(has_obligation_code(&readiness, "problem_result_pending")?);
    assert_eq!(
        readiness["independence_standing"],
        json!("unknown_isolation")
    );
    assert_eq!(readiness["is_author_family_disjoint"], json!(false));
    assert_eq!(readiness["source_kind"], json!("literature"));

    let exported = export_problem_bundle_with_kind(root, None, "problem-override")?;
    assert_eq!(
        exported["manifest"]["export_kind"],
        json!("problem-override")
    );
    assert_eq!(
        exported["manifest"]["independence_standing"],
        json!("bypassed")
    );
    assert_eq!(
        exported["manifest"]["is_author_family_disjoint"],
        json!(false)
    );

    // export_problem_bundle_with_kind writes source_kind into readiness.json (not manifest.json).
    let dest_dir = Path::new(
        exported["destination"]
            .as_str()
            .ok_or("missing export destination path")?,
    );
    let exported_readiness: Value =
        serde_json::from_slice(&fs::read(dest_dir.join("readiness.json"))?)?;
    assert_eq!(
        exported_readiness["independence_standing"],
        json!("bypassed")
    );
    assert_eq!(
        exported_readiness["is_author_family_disjoint"],
        json!(false)
    );
    assert_eq!(exported_readiness["source_kind"], json!("literature"));
    Ok(())
}

#[test]
fn math_search_accept_verifies_attestation_and_confined_digests() -> TestResult {
    let (ws, out_ref, _) = init_problem_workspace_with_verified_route(PROBLEM_REVIEW_PROTOCOL_V6)?;
    let root = ws.path();
    let attack_root = root.join("attack");
    let mut fixture = setup_search_checkpoint(&attack_root, Some(root), "proof", None)?;

    let store = ResearchStore::open(root, false)?;
    let mut ws_rev = store.load_snapshot()?.revision;
    ws_rev = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-res-unbound",
            run_id: "run-res-unbound",
            role: "result",
            reviewer_id: "rev-1",
            context: json!({}),
        },
        &out_ref,
        ws_rev,
    )?;
    let res_out_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "objective_id": fixture.objective_id,
        "contract_digest": fixture.contract_digest,
        "target_id": fixture.checkpoint_id,
        "packet_sha256": fixture.checkpoint_sha256,
        "checkpoint_sha256": fixture.checkpoint_sha256,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    }))?;
    let res_out_ref = store
        .build_artifact_store()
        .put_bytes(&res_out_bytes, "application/json")?;
    let _ = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-res-1",
            run_id: "run-res-1",
            role: "result",
            reviewer_id: "rev-1",
            context: json!({
                "objective_id": fixture.objective_id,
                "contract_digest": fixture.contract_digest,
                "checkpoint_sha256": fixture.checkpoint_sha256,
                "packet_sha256": fixture.checkpoint_sha256,
                "native_packet": fixture.checkpoint_packet
            }),
        },
        &res_out_ref,
        ws_rev,
    )?;
    let resolver = WorkspaceAttestationResolver::new(&store);
    let resolver_ref: &dyn AttestationResolver = &resolver;

    let accept_spec = json!({
        "outcome": "proof",
        "classification": "analytical",
        "standard": "reviewed",
        "dependency_ids": []
    });

    for (label, attestation_id, expected_code) in [
        ("opaque", "opaque-attestation", "attestation_invalid"),
        (
            "unknown",
            "review-assignment:asg-does-not-exist",
            "attestation_not_found",
        ),
        (
            "synthetic",
            "filesystem-audit:forged",
            "attestation_invalid",
        ),
        (
            "missing-checkpoint-binding",
            "review-assignment:asg-res-unbound",
            "attestation_subject_missing",
        ),
    ] {
        let req_id = format!("req-bad-rev-{label}");
        let err = execute_search_command_with_resolver(
            &attack_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: build_search_review(
                    &fixture.checkpoint_id,
                    "result",
                    "rev-1",
                    attestation_id,
                    Some("supported_open"),
                ),
                workspace_root: Some(root),
                expected_revision: Some(fixture.revision),
                request_id: Some(&req_id),
                is_check: false,
            },
            Some(resolver_ref),
        )
        .err()
        .ok_or_else(|| format!("expected review rejection for {label} attestation_id"))?;
        assert!(
            err.to_string().contains(expected_code),
            "unexpected error for {label}: {err}"
        );
    }

    let synthetic_unattached_err = execute_search_command_with_resolver(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: build_search_review(
                &fixture.checkpoint_id,
                "result",
                "rev-1",
                "filesystem-audit:forged-local",
                Some("supported_open"),
            ),
            workspace_root: Some(root),
            expected_revision: Some(fixture.revision),
            request_id: Some("req-bad-rev-synthetic-local"),
            is_check: false,
        },
        None,
    )
    .err()
    .ok_or("expected synthetic filesystem-audit attestation_id rejection without resolver")?;
    assert!(
        synthetic_unattached_err
            .to_string()
            .contains("synthetic filesystem-audit"),
        "{synthetic_unattached_err}"
    );

    // Seed unattested review records without a resolver so accept itself must reject them.
    for (label, attestation_id, expected_code) in [
        ("opaque", "opaque-attestation", "attestation_invalid"),
        (
            "unknown",
            "review-assignment:asg-does-not-exist",
            "attestation_not_found",
        ),
    ] {
        let seed_req_id = format!("req-seed-unatt-{label}");
        let seeded = execute_search_command_with_resolver(
            &attack_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: build_search_review(
                    &fixture.checkpoint_id,
                    "result",
                    "rev-1",
                    attestation_id,
                    Some("supported_open"),
                ),
                workspace_root: Some(root),
                expected_revision: Some(fixture.revision),
                request_id: Some(&seed_req_id),
                is_check: false,
            },
            None,
        )?;
        fixture.revision = extract_rev(&seeded)?;

        let reject_req_id = format!("req-reject-acc-{label}");
        let accept_err = execute_search_command_with_resolver(
            &attack_root,
            &SearchCommandRequest {
                command: "accept",
                target: Some(&fixture.checkpoint_id),
                spec: accept_spec.clone(),
                workspace_root: Some(root),
                expected_revision: Some(fixture.revision),
                request_id: Some(&reject_req_id),
                is_check: false,
            },
            Some(resolver_ref),
        )
        .err()
        .ok_or_else(|| format!("expected accept rejection for {label} attestation_id"))?;
        assert!(
            accept_err.to_string().contains(expected_code),
            "unexpected accept error for {label}: {accept_err}"
        );
    }

    let auth_review = execute_search_command_with_resolver(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: build_search_review(
                &fixture.checkpoint_id,
                "result",
                "rev-1",
                "review-assignment:asg-res-1",
                Some("supported_open"),
            ),
            workspace_root: Some(root),
            expected_revision: Some(fixture.revision),
            request_id: Some("req-auth-review"),
            is_check: false,
        },
        Some(resolver_ref),
    )?;
    fixture.revision = extract_rev(&auth_review)?;

    let log_path = fixture.step_dir.join("inspection.log");
    fs::write(&log_path, b"tampered verification log\n")?;
    let tamper_err = execute_search_command_with_resolver(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&fixture.checkpoint_id),
            spec: accept_spec.clone(),
            workspace_root: Some(root),
            expected_revision: Some(fixture.revision),
            request_id: Some("req-accept-tampered"),
            is_check: false,
        },
        Some(resolver_ref),
    )
    .err()
    .ok_or("expected accept rejection for tampered inspection.log")?;
    assert!(
        tamper_err
            .to_string()
            .contains("evidence_log_hash_mismatch"),
        "{tamper_err}"
    );

    fs::write(&log_path, &fixture.log_bytes)?;
    let accepted = execute_search_command_with_resolver(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&fixture.checkpoint_id),
            spec: accept_spec,
            workspace_root: Some(root),
            expected_revision: Some(fixture.revision),
            request_id: Some("req-accept-valid"),
            is_check: false,
        },
        Some(resolver_ref),
    )?;
    let acceptance_id = accepted["result"]["acceptance_id"]
        .as_str()
        .ok_or("missing acceptance_id")?;

    let packet = execute_search_command_with_resolver(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: Some(root),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(resolver_ref),
    )?;
    let stored_acc = &packet["summary"]["acceptances"][0];
    assert_eq!(stored_acc["id"], json!(acceptance_id));
    assert_eq!(
        stored_acc["verified_step_evidence"],
        json!({
            "entries": [{
                "step_dir": "step-1",
                "result_sha256": fixture.result_sha256,
                "log_sha256": fixture.log_sha256
            }]
        })
    );
    assert_eq!(
        stored_acc["isolation_assurance_tier"],
        json!("harness_constructed_http_wire")
    );
    assert_eq!(
        stored_acc["independence_standing"],
        json!("single_family_degraded")
    );
    Ok(())
}

#[test]
fn math_search_audit_reports_post_accept_disk_drift() -> TestResult {
    let (ws, _, _) = init_problem_workspace_with_verified_route(PROBLEM_REVIEW_PROTOCOL_V6)?;
    let root = ws.path();
    let attack_root = root.join("attack");
    let fixture = setup_search_checkpoint(&attack_root, Some(root), "proof", None)?;
    let ws_rev = ResearchStore::open(root, false)?.load_snapshot()?.revision;
    let res_out_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "objective_id": fixture.objective_id,
        "contract_digest": fixture.contract_digest,
        "target_id": fixture.checkpoint_id,
        "packet_sha256": fixture.checkpoint_sha256,
        "checkpoint_sha256": fixture.checkpoint_sha256,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    }))?;
    let res_out_ref = ResearchStore::open(root, false)?
        .build_artifact_store()
        .put_bytes(&res_out_bytes, "application/json")?;
    let _ = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-res-1",
            run_id: "run-res-1",
            role: "result",
            reviewer_id: "rev-1",
            context: json!({
                "objective_id": fixture.objective_id,
                "contract_digest": fixture.contract_digest,
                "checkpoint_sha256": fixture.checkpoint_sha256,
                "packet_sha256": fixture.checkpoint_sha256,
                "native_packet": fixture.checkpoint_packet
            }),
        },
        &res_out_ref,
        ws_rev,
    )?;
    let (acceptance_id, _) = accept_attested_checkpoint(
        &attack_root,
        root,
        &fixture.checkpoint_id,
        "proof",
        fixture.revision,
    )?;

    let tree_path = attack_root.join(".search/tree.json");
    let tree_before = fs::read(&tree_path)?;

    let run_audit = || {
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "audit",
                target: None,
                spec: json!({}),
                workspace_root: Some(root),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )
    };

    let clean_audit = run_audit()?;
    assert_eq!(clean_audit["command"], json!("audit"));
    assert_eq!(clean_audit["ok"], json!(true), "clean audit: {clean_audit}");
    assert_eq!(clean_audit["findings"], json!([]));
    assert_eq!(fs::read(&tree_path)?, tree_before);

    fs::write(
        fixture.step_dir.join("inspection.log"),
        b"post-accept drift bytes\n",
    )?;
    let drift_audit = run_audit()?;
    assert_eq!(drift_audit["command"], json!("audit"));
    assert_eq!(drift_audit["ok"], json!(false));
    let findings = drift_audit["findings"]
        .as_array()
        .ok_or("missing audit findings array")?;
    assert!(
        findings.iter().any(|finding| {
            finding.get("code").and_then(Value::as_str) == Some("evidence_drift")
                && finding.get("record_id").and_then(Value::as_str) == Some(acceptance_id.as_str())
        }),
        "expected evidence_drift for '{acceptance_id}': {drift_audit}"
    );
    assert_eq!(fs::read(&tree_path)?, tree_before);
    Ok(())
}

#[test]
fn standalone_math_search_refused_by_deliver_attempt_deliver_closure_and_record_problem_attempt()
-> TestResult {
    let standalone = tempdir()?;
    let attack_root = standalone.path().join("attack");
    assert!(
        resolve_parent_research_store_root(&attack_root, None).is_none(),
        "standalone tempdir unexpectedly sits under a parent store-v2.json"
    );

    let mut fixture = setup_search_checkpoint(&attack_root, None, "proof", None)?;
    let run_standalone =
        |command: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str| {
            execute_search_command(
                &attack_root,
                &SearchCommandRequest {
                    command,
                    target,
                    spec,
                    workspace_root: None,
                    expected_revision: Some(rev),
                    request_id: Some(req_id),
                    is_check: false,
                },
            )
        };

    fixture.revision = extract_rev(&run_standalone(
        "review",
        None,
        build_search_review(
            &fixture.checkpoint_id,
            "result",
            "rev-local",
            "review-assignment:asg-local-1",
            Some("supported_open"),
        ),
        fixture.revision,
        "req-local-res-review",
    )?)?;
    let acc_rcpt = run_standalone(
        "accept",
        Some(&fixture.checkpoint_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        fixture.revision,
        "req-local-accept",
    )?;
    let acceptance_id = acc_rcpt["result"]["acceptance_id"]
        .as_str()
        .ok_or("missing acceptance_id")?
        .to_string();
    fixture.revision = extract_rev(&acc_rcpt)?;

    let packet = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: None,
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        packet["summary"]["acceptances"][0]["standing"],
        json!(STANDING_LOCAL_UNATTESTED_REVIEW)
    );

    // Complete the standalone objective so deliver-closure reaches the standing check.
    fixture.revision = extract_rev(&run_standalone(
        "review",
        None,
        build_search_review(
            "objective-000001",
            "result",
            "rev-local-close",
            "review-assignment:asg-local-close",
            Some("supported_open"),
        ),
        fixture.revision,
        "req-local-close-review",
    )?)?;
    fixture.revision = extract_rev(&run_standalone(
        "complete",
        None,
        json!({"acceptance_ids": [acceptance_id], "deliverables": ["proof.tex"]}),
        fixture.revision,
        "req-local-complete",
    )?)?;

    let prob_ws = tempdir()?;
    let prob_root = prob_ws.path();
    let mut prob_rev = extract_rev(&init_problem_workspace(
        prob_root,
        json!({
            "slug": "standalone-refusal",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-prob-init",
    )?)?;
    prob_rev = extract_rev(&record_problem_statement(
        prob_root,
        json!({
            "id": "stmt-1",
            "title": "Standalone refusal fixture",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "neighbours": []
        }),
        prob_rev,
        "req-prob-stmt",
    )?)?;

    let deliver_attempt_err = run_standalone(
        "deliver-attempt",
        None,
        json!({"workspace": prob_root.display().to_string()}),
        fixture.revision,
        "req-deliver-attempt",
    )
    .err()
    .ok_or("expected deliver-attempt to refuse local_unattested_review")?;
    assert!(
        deliver_attempt_err
            .to_string()
            .contains("local_unattested_review_refused"),
        "{deliver_attempt_err}"
    );

    let deliver_closure_err = run_standalone(
        "deliver-closure",
        None,
        json!({"workspace": prob_root.display().to_string()}),
        fixture.revision,
        "req-deliver-closure",
    )
    .err()
    .ok_or("expected deliver-closure to refuse local_unattested_review")?;
    assert!(
        deliver_closure_err
            .to_string()
            .contains("local_unattested_review_refused"),
        "{deliver_closure_err}"
    );

    let standalone_summary = packet["summary"].clone();
    let summary_digest = compute_canonical_digest(&standalone_summary)?;
    let current_key = compute_canonical_digest(&json!({
        "attack_root": standalone_summary["attack_root"],
        "objective_id": standalone_summary["objective_id"]
    }))?;
    prob_rev = extract_rev(&ResearchStore::open(prob_root, false)?.mutate(
        "test.seed_unattested_native_attempt",
        json!({}),
        prob_rev,
        "req-seed-native",
        |tx| {
            tx.put_record("native_attempt", &summary_digest, standalone_summary)?;
            tx.put_record(
                "native_attempt_current",
                &current_key,
                json!({
                    "native_attempt_digest": summary_digest
                }),
            )?;
            Ok(json!({}))
        },
    )?)?;

    for (label, payload) in [
        (
            "top-level",
            json!({
                "id": "att-top",
                "statement_id": "stmt-1",
                "kind": "solver",
                "standing": STANDING_LOCAL_UNATTESTED_REVIEW,
                "solver": {"native_attempt_digest": summary_digest, "applicability": "direct"},
                "literature": null,
                "outcomes": {"resolved": false, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
        ),
        (
            "solver-nested",
            json!({
                "id": "att-solver",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {
                    "native_attempt_digest": summary_digest,
                    "applicability": "direct",
                    "standing": STANDING_LOCAL_UNATTESTED_REVIEW
                },
                "literature": null,
                "outcomes": {"resolved": false, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
        ),
        (
            "stored-native-acceptance",
            json!({
                "id": "att-stored",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": summary_digest, "applicability": "direct"},
                "literature": null,
                "outcomes": {"resolved": false, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
        ),
    ] {
        let err = record_problem_attempt(prob_root, payload, prob_rev, &format!("req-{label}"))
            .err()
            .ok_or_else(|| {
                format!("expected record_problem_attempt refusal for {label} standing")
            })?;
        assert!(
            err.to_string().contains("local_unattested_review_refused"),
            "unexpected error for {label}: {err}"
        );
    }
    Ok(())
}

#[test]
fn deliver_attempt_forwards_authoring_provenance_and_standing() -> TestResult {
    let (ws, _, rev) = init_problem_workspace_with_verified_route(PROBLEM_REVIEW_PROTOCOL_V6)?;
    let root = ws.path();
    let expected_provenance = json!([
        {"model_family": "google", "serving_provider": "google"}
    ]);
    let _ = extract_rev(&record_problem_statement(
        root,
        json!({
            "id": "stmt-1",
            "title": "Delivered provenance fixture",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "neighbours": [],
            "authoring_provenance": expected_provenance
        }),
        rev,
        "req-stmt",
    )?)?;

    let attack_root = root.join("attack");
    let fixture = setup_search_checkpoint(
        &attack_root,
        Some(root),
        "reduction",
        Some(expected_provenance.clone()),
    )?;
    let ws_rev = ResearchStore::open(root, false)?.load_snapshot()?.revision;
    let res_out_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "objective_id": fixture.objective_id,
        "contract_digest": fixture.contract_digest,
        "target_id": fixture.checkpoint_id,
        "packet_sha256": fixture.checkpoint_sha256,
        "checkpoint_sha256": fixture.checkpoint_sha256,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    }))?;
    let res_out_ref = ResearchStore::open(root, false)?
        .build_artifact_store()
        .put_bytes(&res_out_bytes, "application/json")?;
    let _ = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-res-1",
            run_id: "run-res-1",
            role: "result",
            reviewer_id: "rev-1",
            context: json!({
                "objective_id": fixture.objective_id,
                "contract_digest": fixture.contract_digest,
                "checkpoint_sha256": fixture.checkpoint_sha256,
                "packet_sha256": fixture.checkpoint_sha256,
                "native_packet": fixture.checkpoint_packet
            }),
        },
        &res_out_ref,
        ws_rev,
    )?;
    let (acceptance_id, search_rev) = accept_attested_checkpoint(
        &attack_root,
        root,
        &fixture.checkpoint_id,
        "reduction",
        fixture.revision,
    )?;

    let delivered = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({
                "workspace": root.display().to_string(),
                "authoring_provenance": expected_provenance
            }),
            workspace_root: Some(root),
            expected_revision: Some(search_rev),
            request_id: Some("req-deliver"),
            is_check: false,
        },
    )?;
    let native_digest = delivered["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("missing native_attempt_digest")?
        .to_string();

    let snap = ResearchStore::open(root, false)?.load_snapshot()?;
    let native_attempt = snap
        .get_record("native_attempt", &native_digest)
        .ok_or("missing stored native_attempt")?;
    assert_eq!(
        native_attempt["provenance"]["delivery_integrity_id"],
        json!("filesystem-audit:deliver-attempt")
    );
    assert!(native_attempt["provenance"].get("attestation_id").is_none());
    assert_eq!(native_attempt["authoring_provenance"], expected_provenance);
    assert_eq!(
        native_attempt["isolation_assurance_tier"],
        json!("harness_constructed_http_wire")
    );
    assert_eq!(
        native_attempt["independence_standing"],
        json!("single_family_degraded")
    );
    assert!(native_attempt.get("axiom_check_status").is_none());
    assert_eq!(
        native_attempt["acceptances"][0]["id"],
        json!(acceptance_id.as_str())
    );
    assert_eq!(
        native_attempt["acceptances"][0]["isolation_assurance_tier"],
        json!("harness_constructed_http_wire")
    );
    assert_eq!(
        native_attempt["acceptances"][0]["independence_standing"],
        json!("single_family_degraded")
    );

    let acceptance_links = snap.list_kind("native_acceptance_review");
    let link = acceptance_links
        .values()
        .next()
        .ok_or("missing native_acceptance_review record")?;
    assert_eq!(
        link["provenance"]["delivery_integrity_id"],
        json!("filesystem-audit:deliver-attempt")
    );
    assert!(link["provenance"].get("attestation_id").is_none());

    let mut prob_rev = snap.revision;
    let attempt_rcpt = record_problem_attempt(
        root,
        json!({
            "id": "att-1",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": native_digest, "applicability": "direct"},
            "literature": null,
            "outcomes": {
                "resolved": false,
                "footholds": [{
                    "claim": "Reduced to balanced case.",
                    "evidence": {"kind": "acceptance", "acceptance_id": acceptance_id}
                }],
                "unresolved": [{"description": "General case remains open."}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        prob_rev,
        "req-problem-attempt",
    )?;
    prob_rev = extract_rev(&attempt_rcpt)?;
    for view in [
        attempt_rcpt["result"].clone(),
        ResearchStore::open(root, false)?
            .load_snapshot()?
            .get_record("problem_attempt", "att-1")
            .cloned()
            .ok_or("missing stored problem_attempt 'att-1'")?,
    ] {
        assert_eq!(view["authoring_provenance"], expected_provenance);
        assert_eq!(
            view["isolation_assurance_tier"],
            json!("harness_constructed_http_wire")
        );
        assert_eq!(
            view["independence_standing"],
            json!("single_family_degraded")
        );
        assert!(view.get("axiom_check_status").is_none());
    }

    let spoof_rcpt = record_problem_attempt(
        root,
        json!({
            "id": "att-spoof",
            "statement_id": "stmt-1",
            "kind": "solver",
            "authoring_provenance": [],
            "isolation_assurance_tier": "observed_runtime_rollout",
            "independence_standing": "cross_family_attested",
            "axiom_check_status": "passed_zero_axioms",
            "solver": {"native_attempt_digest": native_digest, "applicability": "direct"},
            "literature": null,
            "outcomes": {
                "resolved": false,
                "footholds": [{
                    "claim": "Reduced to balanced case.",
                    "evidence": {"kind": "acceptance", "acceptance_id": acceptance_id}
                }],
                "unresolved": [{"description": "General case remains open."}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        prob_rev,
        "req-problem-attempt-spoof",
    )?;
    prob_rev = extract_rev(&spoof_rcpt)?;
    for view in [
        spoof_rcpt["result"].clone(),
        ResearchStore::open(root, false)?
            .load_snapshot()?
            .get_record("problem_attempt", "att-spoof")
            .cloned()
            .ok_or("missing stored problem_attempt 'att-spoof'")?,
    ] {
        assert_eq!(view["authoring_provenance"], expected_provenance);
        assert_eq!(
            view["isolation_assurance_tier"],
            json!("harness_constructed_http_wire")
        );
        assert_eq!(
            view["independence_standing"],
            json!("single_family_degraded")
        );
        assert!(view.get("axiom_check_status").is_none());
    }

    let merged_rcpt = record_problem_attempt(
        root,
        json!({
            "id": "att-merged",
            "statement_id": "stmt-1",
            "kind": "solver",
            "authoring_provenance": [
                {"model_family": "Anthropic", "serving_provider": "Anthropic"}
            ],
            "solver": {"native_attempt_digest": native_digest, "applicability": "direct"},
            "literature": null,
            "outcomes": {
                "resolved": false,
                "footholds": [{
                    "claim": "Reduced to balanced case.",
                    "evidence": {"kind": "acceptance", "acceptance_id": acceptance_id}
                }],
                "unresolved": [{"description": "General case remains open."}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        prob_rev,
        "req-problem-attempt-merged",
    )?;
    assert_eq!(
        merged_rcpt["result"]["authoring_provenance"],
        json!([
            {"model_family": "google", "serving_provider": "google"},
            {"model_family": "anthropic", "serving_provider": "anthropic"}
        ])
    );
    Ok(())
}

#[test]
fn explicit_workspace_without_store_returns_workspace_store_missing() -> TestResult {
    let tmp = tempdir()?;
    let missing_ws = tmp.path().join("no-store");
    fs::create_dir_all(&missing_ws)?;
    let attack_root = tmp.path().join("attack");
    let fixture = setup_search_checkpoint(&attack_root, None, "proof", None)?;

    let review_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: build_search_review(
                &fixture.checkpoint_id,
                "result",
                "rev-1",
                "review-assignment:asg-res-1",
                Some("supported_open"),
            ),
            workspace_root: Some(&missing_ws),
            expected_revision: Some(fixture.revision),
            request_id: Some("req-missing-ws-review"),
            is_check: false,
        },
    )
    .err()
    .ok_or("expected workspace_store_missing for explicit workspace_root on review")?;
    assert!(
        review_err.to_string().contains("workspace_store_missing"),
        "{review_err}"
    );

    let audit_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({"workspace": missing_ws.display().to_string()}),
            workspace_root: None,
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )
    .err()
    .ok_or("expected workspace_store_missing for spec.workspace on audit")?;
    assert!(
        audit_err.to_string().contains("workspace_store_missing"),
        "{audit_err}"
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
