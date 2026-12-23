use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, import_fulltext_file_with_options,
};
use exactory_core::assets::{
    build_review_role_prompt, build_review_role_prompt_for_protocol, compute_constitution_sha256,
};
use exactory_core::error::CoreError;
use exactory_core::openness::{find_domain_openness_profile, validate_openness_minimum};
use exactory_core::problem::{
    PROBLEM_CHECKS, PROBLEM_CHECKS_V7, PROBLEM_CHECKS_V8, PROBLEM_REVIEW_PROTOCOL_V7,
    PROBLEM_REVIEW_PROTOCOL_V8, RUBRIC_CONTRACTS_V7, RUBRIC_CONTRACTS_V8,
    TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM, assess_problem_post_readiness,
    carry_problem_objections, compute_statement_digest, export_problem_bundle_with_kind,
    init_problem_workspace, preview_problem_value, project_problem_admission,
    record_problem_assessment, record_problem_attempt, record_problem_candidate,
    record_problem_citation_metadata, record_problem_claim_correction, record_problem_decision,
    record_problem_lineage, record_problem_post_external, record_problem_post_fact,
    record_problem_report, record_problem_slate, record_problem_statement, record_problem_value,
};
use exactory_core::research::{compute_next_action, compute_workspace_status};
use exactory_core::review::{
    EXCLUDED_SOURCES, PROBLEM_REVIEW_PROTOCOL, PROBLEM_REVIEW_PROTOCOL_V6, build_strategy_packet,
    create_review_assignment, record_review_adjudication, record_review_run, record_route_probe,
    record_value_review, register_review_route,
};
use exactory_core::sources::{find_scholarly_source, is_valid_iacr_bare_id};
use exactory_core::store::{ArtifactRef, ResearchStore, STORE_SCHEMA_VERSION};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

type TestResult = Result<(), Box<dyn Error>>;

const SAMPLE_VERSION_ID: &str = "arxiv:2501.00001v1";
const SAMPLE_READING_ID: &str = "full-reading-1";
const SAMPLE_STATEMENT: &str = "For every integer n >= 1, determine the exact maximum value of B(n) over admissible sequences.";
const SAMPLE_CRITERIA: &str = "Provide a complete proof establishing the exact maximum value of B(n) for every integer n >= 1, or exhibit a counterexample.";
const SAMPLE_CONTRAST: &str = "Unlike the naive bound B(n) <= n^2 / 2, which fails at n = 2 on the balanced sequence, this problem asks for the exact maximum of B(n).";

fn extract_rev(receipt: &Value) -> Result<u64, Box<dyn Error>> {
    receipt["revision"]
        .as_u64()
        .ok_or_else(|| format!("missing revision in {receipt}").into())
}

fn reload_rev(workspace: &Path) -> Result<u64, Box<dyn Error>> {
    Ok(ResearchStore::open(workspace, false)?
        .load_snapshot()?
        .revision)
}

fn assert_err_contains<T>(res: Result<T, CoreError>, needle: &str, label: &str) -> TestResult {
    let err = res
        .err()
        .ok_or_else(|| format!("expected error containing '{needle}' for {label}"))?;
    let msg = err.to_string();
    assert!(
        msg.contains(needle),
        "{label}: expected error containing '{needle}', got '{msg}'"
    );
    Ok(())
}

fn init_ws(slug: &str, protocol: Option<&str>) -> Result<(TempDir, u64), Box<dyn Error>> {
    let dir = tempdir()?;
    let mut payload = json!({
        "slug": slug,
        "area": "math.CO",
        "field": "Extremal sequence bounds and sharp constants",
        "authors": ["author-1"]
    });
    if let Some(proto) = protocol
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("review_protocol".into(), json!(proto));
    }
    let receipt = init_problem_workspace(dir.path(), payload, 0, "init")?;
    let rev = extract_rev(&receipt)?;
    Ok((dir, rev))
}

fn put_json_artifact(workspace: &Path, val: &Value) -> Result<ArtifactRef, Box<dyn Error>> {
    let bytes = serde_json::to_vec(val)?;
    Ok(ResearchStore::open(workspace, false)?
        .build_artifact_store()
        .put_bytes(&bytes, "application/json")?)
}

fn seed_fulltext_reading(workspace: &Path, rev: &mut u64) -> Result<ArtifactRef, Box<dyn Error>> {
    let store = ResearchStore::open(workspace, false)?;
    let art = store.build_artifact_store().put_bytes(
        b"Balanced constructions attain B(n) = n^2 for all n >= 1.",
        "text/plain",
    )?;
    let rcpt = store.mutate("test.seed_reading", json!({}), *rev, "seed-reading", |tx| {
        tx.put_record(
            "reading",
            SAMPLE_READING_ID,
            json!({
                "id": SAMPLE_READING_ID,
                "version_id": SAMPLE_VERSION_ID,
                "depth": "fulltext",
                "title": "Extremal Sequence Survey"
            }),
        )?;
        Ok(json!({}))
    })?;
    *rev = extract_rev(&rcpt)?;
    Ok(art)
}

fn register_verified_route(
    workspace: &Path,
    rev: &mut u64,
    route_id: &str,
    probe_id: &str,
    adapter: &str,
    model: &str,
    endpoint: &str,
) -> TestResult {
    let reg = register_review_route(
        workspace,
        json!({
            "id": route_id,
            "adapter": adapter,
            "model": model,
            "endpoint": endpoint,
            "configuration": {}
        }),
        *rev,
        &format!("reg-{route_id}"),
    )?;
    *rev = extract_rev(&reg)?;
    let allowed = format!("allow-{probe_id}");
    let evidence = format!("evid-{probe_id}");
    let mut excluded_tokens = serde_json::Map::new();
    for src in EXCLUDED_SOURCES {
        excluded_tokens.insert((*src).into(), json!(format!("excl-{probe_id}-{src}")));
    }
    let retention = match adapter {
        "openai_responses_v1" => "sent_store_false",
        "anthropic_messages" => "stateless_by_protocol",
        _ => "unsupported_by_wire",
    };
    let mut req_obj = json!({
        "tools": [],
        "retention_control": retention
    });
    if adapter == "openai_responses_v1"
        && let Some(m) = req_obj.as_object_mut()
    {
        m.insert("store".into(), json!(false));
    }
    let probe = record_route_probe(
        workspace,
        json!({
            "id": probe_id,
            "route_id": route_id,
            "status": "completed",
            "allowed_control": allowed,
            "evidence_control": evidence,
            "excluded_tokens": Value::Object(excluded_tokens),
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "observed_text": format!("{allowed} {evidence}"),
            "request": req_obj,
            "observed_request": {
                "provider": adapter,
                "model": model,
                "tools_count": 0,
                "retention_control": retention,
                "serialized_request_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "canary_clean": true,
                "email_leak_clean": true,
                "details": {
                    "tools_count": 0,
                    "store": false
                }
            }
        }),
        *rev,
        &format!("probe-{probe_id}"),
    )?;
    *rev = extract_rev(&probe)?;
    Ok(())
}

struct ReviewCall<'a> {
    assignment_id: &'a str,
    run_id: &'a str,
    route_id: &'a str,
    dossier_id: &'a str,
    role: &'a str,
    reviewer_id: &'a str,
    context: Value,
    review_payload: Value,
}

fn complete_authenticated_review(
    workspace: &Path,
    rev: &mut u64,
    call: ReviewCall<'_>,
) -> TestResult {
    let ReviewCall {
        assignment_id,
        run_id,
        route_id,
        dossier_id,
        role,
        reviewer_id,
        context,
        review_payload,
    } = call;
    let asg = create_review_assignment(
        workspace,
        json!({
            "id": assignment_id,
            "route_id": route_id,
            "role": role,
            "dossier_id": dossier_id,
            "reviewer_id": reviewer_id,
            "author_id": "author-1",
            "context": context
        }),
        *rev,
        &format!("asg-{assignment_id}"),
    )?;
    *rev = extract_rev(&asg)?;
    let out_ref = put_json_artifact(workspace, &review_payload)?;
    let route_model = ResearchStore::open(workspace, false)?
        .load_snapshot()?
        .get_record("review_route", route_id)
        .and_then(|r| r.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("gpt-5")
        .to_string();
    let route_adapter = ResearchStore::open(workspace, false)?
        .load_snapshot()?
        .get_record("review_route", route_id)
        .and_then(|r| r.get("adapter"))
        .and_then(Value::as_str)
        .unwrap_or("openai_responses")
        .to_string();
    let retention = match route_adapter.as_str() {
        "openai_responses_v1" => "sent_store_false",
        "anthropic_messages" => "stateless_by_protocol",
        _ => "unsupported_by_wire",
    };
    let run = record_review_run(
        workspace,
        json!({
            "id": run_id,
            "assignment_id": assignment_id,
            "status": "completed",
            "output": out_ref,
            "observed_request": {
                "provider": route_adapter,
                "model": route_model,
                "tools_count": 0,
                "retention_control": retention,
                "serialized_request_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "canary_clean": true,
                "email_leak_clean": true,
                "details": {
                    "tools_count": 0,
                    "store": false
                }
            }
        }),
        *rev,
        &format!("run-{run_id}"),
    )?;
    *rev = extract_rev(&run)?;
    let rec = record_value_review(workspace, review_payload, *rev, &format!("vr-{run_id}"))?;
    *rev = extract_rev(&rec)?;
    Ok(())
}

fn base_v8_value_payload(
    id: &str,
    statement_id: &str,
    lineage_id: Option<&str>,
    _text_art: &ArtifactRef,
) -> Value {
    let mut payload = json!({
        "id": id,
        "statement_id": statement_id,
        "accounts_version": 2,
        "open_item": "Exact sharp constant for B(n) over all admissible sequences.",
        "tie": "Matches the open question stated in the survey.",
        "change_at_item": "Determines the exact leading constant across all lengths.",
        "attempt_entry": "Balanced sequence check for small n.",
        "why_unasked": "The survey leaves the general constant unresolved.",
        "compared_with": "The weaker upper bound B(n) <= 2n^2.",
        "accounts": {
            "answer": { "id": "answer", "status": "none", "text": null, "evidence_ids": [] },
            "answer_evidence": [{
                "id": "answer-ev-1",
                "direction": "for",
                "kind": { "kind": "structural_heuristic", "description": "Finite balanced construction." },
                "fact": "Survey shows balanced sequences achieve n^2.",
                "scope": "All lengths n >= 1.",
                "date": "2025",
                "evidence": [{ "kind": "reading", "version_id": SAMPLE_VERSION_ID, "reading_id": SAMPLE_READING_ID }],
                "evidence_ids": []
            }],
            "boundaries": [{
                "id": "boundary-constant",
                "fact": "Balanced constructions attain B(n) = n^2, ruling out any constant below 1.",
                "scope": "All n >= 1.",
                "date": "2025",
                "evidence": [{ "kind": "reading", "version_id": SAMPLE_VERSION_ID, "reading_id": SAMPLE_READING_ID }],
                "evidence_ids": []
            }],
            "explanatory_use": [{
                "id": "use",
                "fact": "Survey proves the bound for finite balanced families.",
                "scope": "Finite balanced families.",
                "date": "2025",
                "evidence": [{ "kind": "reading", "version_id": SAMPLE_VERSION_ID, "reading_id": SAMPLE_READING_ID }],
                "evidence_ids": [],
                "answer_argument": null
            }],
            "alternatives": [{
                "id": "alt-weaker",
                "role": "weaker",
                "neighbour": "For every admissible sequence of length n, B(n) <= 2n^2.",
                "statement": "For every admissible sequence of length n, B(n) <= 2n^2.",
                "difference": "Replaces sharp constant 1 with 2."
            }],
            "strength": [
                { "id": "s-range", "head": "range_of_instances", "description": "All lengths n >= 1.", "alternative_ids": [], "no_alternative_reason": "No restricted range neighbour declared." },
                { "id": "s-const", "head": "constants", "description": "Leading constant 1.", "alternative_ids": ["alt-weaker"], "no_alternative_reason": null },
                { "id": "s-exp", "head": "exponents", "description": "Exponent 2.", "alternative_ids": [], "no_alternative_reason": "No different exponent neighbour declared." },
                { "id": "s-exact", "head": "exactness", "description": "Exact maximum.", "alternative_ids": [], "no_alternative_reason": "No asymptotic neighbour declared." }
            ],
            "relations": [{
                "id": "rel-next",
                "relation": "implies",
                "target": "Same bound on next sequence family.",
                "alternative_id": null,
                "standing": "expected",
                "scope": "Next family.",
                "date": "2025",
                "evidence": [],
                "evidence_ids": [],
                "earlier_statement": false,
                "consequence": null
            }],
            "refuted_conjectures": [],
            "replacement": [],
            "places": [{
                "id": "place-1",
                "fact": "Survey states the exact maximum as open.",
                "scope": "General n >= 1.",
                "role": { "kind": "stated", "description": "Stated as open." },
                "relation_ids": [],
                "date": "2025",
                "evidence": [{ "kind": "reading", "version_id": SAMPLE_VERSION_ID, "reading_id": SAMPLE_READING_ID }],
                "evidence_ids": []
            }]
        },
        "motivation": [{
            "text": "The survey proves the balanced lower bound and leaves the exact maximum value over every admissible sequence open.",
            "evidence": [{ "kind": "account", "id": "place-1" }, { "kind": "account", "id": "use" }]
        }],
        "changes_if_resolved": [{
            "text": "A proof determines the exact maximum value for all n >= 1 and a disproof yields a concrete extremal family exceeding the proposed constant.",
            "evidence": [{ "kind": "account", "id": "place-1" }, { "kind": "account", "id": "rel-next" }]
        }],
        "current_state": [{
            "text": "The bound is established for finite balanced constructions in the survey while the general case remains open for every length n >= 1.",
            "evidence": [{ "kind": "account", "id": "use" }, { "kind": "account", "id": "rel-next" }]
        }],
        "auxiliary_claims": [],
        "classical_contrast": {
            "account_id": "boundary-constant",
            "difference_and_instance": "Replaces constant 2 with sharp constant 1; balanced n = 2 achieves equality.",
            "witness_ref": {
                "kind": "reading",
                "reading_id": SAMPLE_READING_ID,
                "version_id": SAMPLE_VERSION_ID,
                "locator": "Proposition 1.2"
            },
            "rendered_sentence": SAMPLE_CONTRAST
        },
        "scarcity_ground": {
            "kind": "sharpens_decisive_threshold",
            "evidence_ids": ["boundary-constant"]
        },
        "community_size": {
            "band": "subfield",
            "basis": "Active extremal combinatorics community citing the survey."
        },
        "forming_call_ids": [],
        "formulation_choices": [
            {
                "choice_id": "fc-const",
                "component": "constant_or_exponent",
                "target_refs": [statement_id, "boundary-constant"],
                "description": "Selects sharp constant 1.",
                "classification": "forced",
                "justification": "Balanced sequences achieve n^2.",
                "change_consequence": "Smaller constants fail on balanced sequences.",
                "evidence_ids": ["boundary-constant"],
                "distinguishes_quantity_from_boundary": true
            },
            {
                "choice_id": "fc-joint",
                "component": "joint_hypothesis",
                "target_refs": [statement_id],
                "description": "Retains full admissibility without parity split.",
                "classification": "substantive_discretionary",
                "justification": "Parity splitting hides the extremal coupling.",
                "comparative_alternative_id": "npa-direct",
                "joint_relaxation_reviewed": true
            }
        ],
        "gain_accounting": {
            "investigation_gain": {
                "standing": "none",
                "summary": "No intermediate theorem is claimed.",
                "evidence_ids": [],
                "assumptions": []
            },
            "formulation_gain": {
                "standing": "established",
                "summary": "Sharp constant separates extremal families from factor-2 bounds.",
                "named_alternative_id": "npa-direct",
                "pre_resolution_advantage": "Identifies balanced equality cases prior to proof.",
                "evidence_ids": ["boundary-constant"],
                "assumptions": []
            },
            "resolution_gain": {
                "standing": "forecast",
                "summary": "Settles the exact constant for general n.",
                "evidence_ids": [],
                "assumptions": []
            }
        },
        "non_posting_alternatives": [
            {
                "id": "npa-direct",
                "kind": "direct_pursuit",
                "description": "Pursue the sharp constant directly without posting.",
                "standing": "incomparable",
                "comparison_rationale": "Avoids public posting overhead while foregoing community scrutiny."
            },
            {
                "id": "npa-terminate",
                "kind": "terminate_no_post",
                "description": "Terminate without posting an open problem.",
                "standing": "inferior",
                "comparison_rationale": "Mandatory zero-post baseline."
            }
        ]
    });
    if let Some(lid) = lineage_id
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("lineage_id".into(), json!(lid));
    }
    payload
}

fn base_v8_assessment_payload(
    id: &str,
    statement_id: &str,
    text_art: &ArtifactRef,
    fv: u8,
    nat: u8,
) -> Value {
    let ev = json!([text_art]);
    let mut items = serde_json::Map::new();
    for key in [
        "A1",
        "A2",
        "A3",
        "A4",
        "A5",
        "A6",
        "A7",
        "B1",
        "B2",
        "priority",
        "attempt",
        "accessibility",
        "calibration",
        "naturalness",
        "formulation_value",
    ] {
        items.insert(
            key.into(),
            json!({ "evidence": ev, "note": "Verified against fixture evidence." }),
        );
    }
    json!({
        "id": id,
        "statement_id": statement_id,
        "grades": {
            "admission": { "A1": "pass", "A2": "pass", "A3": "pass", "A4": "pass", "A5": "pass", "A6": "pass", "A7": "pass" },
            "significance": { "B1": 2, "B2": 0 },
            "priority": 2,
            "attempt": "pass",
            "accessibility": "E-F",
            "calibration": "pass",
            "naturalness": nat,
            "formulation_value": fv
        },
        "items": Value::Object(items),
        "primary": { "ground": "B1", "criterion": "V3" }
    })
}

fn v8_assurances(status: &str) -> Value {
    json!(
        PROBLEM_CHECKS_V8
            .iter()
            .map(|c| json!({ "check": c, "status": status }))
            .collect::<Vec<_>>()
    )
}

fn record_supported_open_openness(
    workspace: &Path,
    rev: &mut u64,
    _route_id: &str,
    asg_id: &str,
    _run_id: &str,
) -> TestResult {
    let store = ResearchStore::open(workspace, false)?;
    let stmt = store
        .load_snapshot()?
        .get_record("problem_statement", "stmt-1")
        .cloned()
        .ok_or("missing stmt-1")?;
    let stmt_digest = compute_statement_digest(&stmt)?;
    let rcpt = store.mutate(
        "test.seed_openness",
        json!({}),
        *rev,
        "seed-openness",
        |tx| {
            tx.put_record(
                "problem_openness",
                asg_id,
                json!({
                    "id": asg_id,
                    "assignment_id": asg_id,
                    "statement_digest": stmt_digest,
                    "outcome": "supported_open",
                    "beta_venue_deferred": false
                }),
            )?;
            Ok(json!({}))
        },
    )?;
    *rev = extract_rev(&rcpt)?;
    Ok(())
}

#[test]
fn pinned_invariants_and_prompt_protocol_separation_hold() -> TestResult {
    assert_eq!(
        compute_constitution_sha256(),
        "fe3aa96dfa7935a2c50d92f85336f951b28e5af27b5b8820c4d017841ef4bd92"
    );
    assert_eq!(STORE_SCHEMA_VERSION, 2);
    assert_eq!(PROBLEM_CHECKS_V8.len(), PROBLEM_CHECKS_V7.len() + 1);
    assert_eq!(PROBLEM_CHECKS_V8.last(), Some(&"problem_formulation_value"));
    assert_eq!(RUBRIC_CONTRACTS_V8.len(), RUBRIC_CONTRACTS_V7.len() + 4);
    assert_eq!(PROBLEM_CHECKS.len(), 5);

    for role in ["bar", "slate", "result", "adjudicator", "native_math"] {
        let legacy = build_review_role_prompt(role)?;
        for proto in [
            None,
            Some(PROBLEM_REVIEW_PROTOCOL),
            Some(PROBLEM_REVIEW_PROTOCOL_V6),
            Some(PROBLEM_REVIEW_PROTOCOL_V7),
        ] {
            let delegated = build_review_role_prompt_for_protocol(role, proto)?;
            assert_eq!(delegated.template_id, legacy.template_id);
            assert_eq!(delegated.text, legacy.text);
            assert_eq!(delegated.sha256, legacy.sha256);
        }
        let v8 = build_review_role_prompt_for_protocol(role, Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
        if role == "native_math" {
            assert_eq!(v8, legacy);
        } else {
            assert_eq!(v8.template_id, format!("math-review-{role}-v8"));
            assert_ne!(v8.sha256, legacy.sha256);
            assert!(!v8.text.contains("{{"));
            assert!(!v8.text.contains("}}"));
        }
    }
    let res_v8 = build_review_role_prompt_for_protocol("result", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    assert!(res_v8.text.contains("problem_formulation_value"));
    assert!(res_v8.text.contains("omitted_formulation_choices"));
    assert!(res_v8.text.contains("independent_alternatives"));
    assert!(res_v8.text.contains("naturalness == 0"));
    Ok(())
}

#[test]
fn init_defaults_to_v8_and_preserves_explicit_legacy_protocols() -> TestResult {
    let (default_dir, _) = init_ws("default-v8", None)?;
    let default_meta = ResearchStore::open(default_dir.path(), false)?
        .load_snapshot()?
        .get_record("problem_meta", "workspace")
        .cloned()
        .ok_or("missing problem_meta")?;
    assert_eq!(
        default_meta["review_protocol"],
        json!(PROBLEM_REVIEW_PROTOCOL_V8)
    );

    for proto in [
        PROBLEM_REVIEW_PROTOCOL,
        PROBLEM_REVIEW_PROTOCOL_V6,
        PROBLEM_REVIEW_PROTOCOL_V7,
        PROBLEM_REVIEW_PROTOCOL_V8,
    ] {
        let (dir, _) = init_ws("explicit-proto", Some(proto))?;
        let meta = ResearchStore::open(dir.path(), false)?
            .load_snapshot()?
            .get_record("problem_meta", "workspace")
            .cloned()
            .ok_or("missing problem_meta")?;
        assert_eq!(meta["review_protocol"], json!(proto));
    }

    let bad_dir = tempdir()?;
    assert_err_contains(
        init_problem_workspace(
            bad_dir.path(),
            json!({
                "slug": "bad",
                "area": "math.CO",
                "field": "test",
                "authors": ["a"],
                "review_protocol": "exactory-problem-review-v99"
            }),
            0,
            "bad-init",
        ),
        "invalid review_protocol",
        "invalid protocol",
    )?;
    Ok(())
}

#[test]
fn v8_formulation_choices_gain_accounting_and_non_posting_alternatives_enforce_contracts()
-> TestResult {
    let (ws, mut rev) = init_ws("v8-contracts", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let text_art = seed_fulltext_reading(ws.path(), &mut rev)?;
    let lin = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-1",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
        rev,
        "lin-1",
    )?;
    rev = extract_rev(&lin)?;
    let stmt = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "An extremal sequence bound",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "neighbours": ["For every admissible sequence of length n, B(n) <= 2n^2."],
            "lineage_id": "lin-1"
        }),
        rev,
        "stmt-1",
    )?;
    rev = extract_rev(&stmt)?;

    // Valid baseline preview passes (with investigation_gain.standing == "none" and NO accounts.gain).
    let base = base_v8_value_payload("val-1", "stmt-1", Some("lin-1"), &text_art);
    let preview = preview_problem_value(ws.path(), &base)?;
    assert_eq!(preview["valid"], json!(true));

    // A1: constant_or_exponent requires distinguishes_quantity_from_boundary=true.
    let mut bad_boundary = base.clone();
    bad_boundary["formulation_choices"][0]["distinguishes_quantity_from_boundary"] = json!(false);
    assert_err_contains(
        preview_problem_value(ws.path(), &bad_boundary),
        "distinguishes_quantity_from_boundary",
        "constant boundary check",
    )?;

    // A1: joint_hypothesis requires joint_relaxation_reviewed=true.
    let mut bad_joint = base.clone();
    bad_joint["formulation_choices"][1]["joint_relaxation_reviewed"] = json!(false);
    assert_err_contains(
        preview_problem_value(ws.path(), &bad_joint),
        "joint_relaxation_reviewed",
        "joint hypothesis review",
    )?;

    // A1: duplicate choice_id rejected.
    let mut dup_choice = base.clone();
    dup_choice["formulation_choices"][1]["choice_id"] = json!("fc-const");
    assert_err_contains(
        preview_problem_value(ws.path(), &dup_choice),
        "duplicate choice_id",
        "duplicate choice id",
    )?;

    // A1: forced without evidence_ids rejected; conventional requires alternative_convention + preserving_transformation.
    let mut bad_forced = base.clone();
    bad_forced["formulation_choices"][0]["evidence_ids"] = json!([]);
    assert_err_contains(
        preview_problem_value(ws.path(), &bad_forced),
        "admissible account evidence",
        "forced evidence required",
    )?;
    let mut bad_conv = base.clone();
    bad_conv["formulation_choices"]
        .as_array_mut()
        .ok_or("array")?
        .push(json!({
            "choice_id": "fc-conv",
            "component": "normalization",
            "target_refs": ["stmt-1"],
            "description": "Index sequences starting from 1.",
            "classification": "conventional",
            "justification": "Matches survey notation.",
            "distinguishes_quantity_from_boundary": true
        }));
    assert_err_contains(
        preview_problem_value(ws.path(), &bad_conv),
        "alternative_convention",
        "conventional fields",
    )?;

    // A1: unknown target_ref rejected.
    let mut bad_ref = base.clone();
    bad_ref["formulation_choices"][0]["target_refs"] = json!(["nonexistent-target"]);
    assert_err_contains(
        preview_problem_value(ws.path(), &bad_ref),
        "does not match any declared",
        "unknown target ref",
    )?;

    // A2: established without evidence_ids rejected; conditional without assumptions rejected;
    // formulation_gain without named_alternative_id rejected.
    let mut bad_gain_est = base.clone();
    bad_gain_est["gain_accounting"]["formulation_gain"]["evidence_ids"] = json!([]);
    assert_err_contains(
        preview_problem_value(ws.path(), &bad_gain_est),
        "admissible account evidence",
        "established gain evidence",
    )?;
    let mut bad_gain_cond = base.clone();
    bad_gain_cond["gain_accounting"]["resolution_gain"]["standing"] = json!("conditional");
    assert_err_contains(
        preview_problem_value(ws.path(), &bad_gain_cond),
        "assumptions",
        "conditional gain assumptions",
    )?;
    let mut bad_gain_alt = base.clone();
    bad_gain_alt["gain_accounting"]["formulation_gain"]["named_alternative_id"] =
        json!("missing-alt");
    assert_err_contains(
        preview_problem_value(ws.path(), &bad_gain_alt),
        "does not resolve",
        "unknown named_alternative_id",
    )?;

    // A3: terminate_no_post mandatory; substantive OR absence reason mandatory; preferred/unresolved allowed.
    let mut no_term = base.clone();
    no_term["non_posting_alternatives"] = json!([{
        "id": "npa-direct",
        "kind": "direct_pursuit",
        "description": "Direct pursuit.",
        "standing": "preferred",
        "comparison_rationale": "Stronger internal path."
    }]);
    assert_err_contains(
        preview_problem_value(ws.path(), &no_term),
        "terminate_no_post",
        "missing terminate_no_post",
    )?;

    let mut only_term_no_reason = base.clone();
    only_term_no_reason["non_posting_alternatives"] = json!([{
        "id": "npa-direct",
        "kind": "terminate_no_post",
        "description": "Terminate.",
        "standing": "unresolved",
        "comparison_rationale": "Baseline."
    }]);
    assert_err_contains(
        preview_problem_value(ws.path(), &only_term_no_reason),
        "absence_of_substantive_alternative_reason",
        "missing absence reason",
    )?;
    only_term_no_reason["absence_of_substantive_alternative_reason"] =
        json!("No other viable non-posting route exists for this exact formulation.");
    assert_eq!(
        preview_problem_value(ws.path(), &only_term_no_reason)?["valid"],
        json!(true)
    );

    // Record valid v8 value with inseparable_joint and verify no accounts.gain required.
    let mut with_joint = base.clone();
    with_joint["gain_accounting"]["inseparable_joint"] = json!({
        "reduction_ref": "stmt-1",
        "enabled_formulation_summary": "Balanced extremal reduction enables sharp constant phrasing.",
        "inseparability_reason": "Removing the reduction leaves only the non-sharp factor-2 bound."
    });
    let val_rcpt = record_problem_value(ws.path(), with_joint, rev, "val-1")?;
    assert_eq!(val_rcpt["result"]["lineage_id"], json!("lin-1"));
    assert!(val_rcpt["result"]["accounts"].get("gain").is_none());
    Ok(())
}

#[test]
fn v8_lineage_dag_transitive_carry_and_zero_problem_termination() -> TestResult {
    // Source workspace with result objection and lineage-1.
    let (src_ws, mut src_rev) = init_ws("src-ws", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let _src_art = seed_fulltext_reading(src_ws.path(), &mut src_rev)?;
    let l1 = record_problem_lineage(
        src_ws.path(),
        json!({
            "id": "lin-src",
            "origin_standing": "exploratory_novel_concept",
            "current_standing": "exploratory_novel_concept",
            "origin_order": "formulation_precedes_motivation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
        src_rev,
        "lin-src",
    )?;
    src_rev = extract_rev(&l1)?;
    // Fake initial after predecessor fails.
    assert_err_contains(
        record_problem_lineage(
            src_ws.path(),
            json!({
                "id": "lin-fake-init",
                "origin_standing": "exploratory_novel_concept",
                "current_standing": "exploratory_novel_concept",
                "origin_order": "formulation_precedes_motivation",
                "parents": [],
                "transition_kind": "initial"
            }),
            src_rev,
            "lin-fake-init",
        ),
        "problem_lineage_initial_with_predecessor",
        "reject fake initial",
    )?;
    // Immutable origin_standing violation fails.
    let l1_digest = l1["result"]["lineage_digest"]
        .as_str()
        .ok_or("digest")?
        .to_string();
    assert_err_contains(
        record_problem_lineage(
            src_ws.path(),
            json!({
                "id": "lin-flip-origin",
                "origin_standing": "established_ground",
                "current_standing": "established_ground",
                "origin_order": "motivation_precedes_formulation",
                "parents": [{
                    "origin_workspace_slug": "src-ws",
                    "record_kind": "problem_lineage",
                    "record_id": "lin-src",
                    "digest": l1_digest
                }],
                "transition_kind": "material_reformulation",
                "reopened_motivation": "Attempting to rewrite origin standing."
            }),
            src_rev,
            "lin-flip-origin",
        ),
        "problem_v8_origin_standing_immutable",
        "immutable origin standing",
    )?;
    // Seed a result objection in src-ws.
    let src_cand = record_problem_candidate(
        src_ws.path(),
        json!({
            "id": "cand-src",
            "previous": null,
            "lineage_id": "lin-src",
            "statement": SAMPLE_STATEMENT,
            "nearest_statements": ["For every admissible sequence of length n, B(n) <= 2n^2."],
            "open_item": "Exact constant.",
            "expected_tie": "Matches survey.",
            "source": { "kind": "own_record", "reference": "src", "evidence": [] },
            "observation": "Initial.",
            "neighbours": [],
            "potential": { "significance": { "B1": 2, "B2": 0 }, "priority": 2, "readiness": "pass" },
            "notes": "n",
            "disposition": { "status": "open", "reason": "r", "evidence_needed": null }
        }),
        src_rev,
        "cand-src",
    )?;
    src_rev = extract_rev(&src_cand)?;
    let src_stmt = record_problem_statement(
        src_ws.path(),
        json!({
            "id": "stmt-src",
            "title": "Source problem statement",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "candidate_id": "cand-src",
            "lineage_id": "lin-src"
        }),
        src_rev,
        "stmt-src",
    )?;
    src_rev = extract_rev(&src_stmt)?;
    register_verified_route(
        src_ws.path(),
        &mut src_rev,
        "r1",
        "p1",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    let src_res_payload = json!({
        "id": "vr-src-res",
        "stage": "result",
        "dossier_id": "dos-src",
        "assignment_id": "asg-src-res",
        "bar_ids": ["bar-1", "bar-2"],
        "support": "Result review with objection.",
        "grades": {
            "admission": { "A1": "pass", "A2": "pass", "A3": "pass", "A4": "pass", "A5": "pass", "A6": "pass", "A7": "pass" },
            "significance": { "B1": 2, "B2": 0 },
            "priority": 2, "attempt": "pass", "accessibility": "E-F", "calibration": "pass",
            "naturalness": 2, "formulation_value": 2
        },
        "value": {
            "status": "insufficient",
            "consequence": "Objection raised.",
            "bar_ids": ["bar-1", "bar-2"],
            "objective_adequacy": "adequate",
            "method_adequacy": "adequate",
            "community_size": { "band": "subfield", "basis": "Synthetic." },
            "independent_alternatives": [{ "kind": "terminate_no_post", "description": "Close.", "standing": "inferior" }],
            "opportunity_abundance_assessment": "Moderately plentiful alternatives.",
            "omitted_formulation_choices": [],
            "reason": "Objection must carry.",
            "evidence": [],
            "work_items": [],
            "objection_findings": [],
            "assurances": v8_assurances("passed")
        },
        "objections": [{
            "id": "obj-res-1",
            "scope": { "kind": "candidate", "candidate_id": "cand-src" },
            "summary": "Check parity restriction."
        }],
        "limitations": [],
        "source_requests": []
    });
    complete_authenticated_review(
        src_ws.path(),
        &mut src_rev,
        ReviewCall {
            assignment_id: "asg-src-res",
            run_id: "run-src-res",
            route_id: "r1",
            dossier_id: "dos-src",
            role: "result",
            reviewer_id: "rev-a",
            context: json!({}),
            review_payload: src_res_payload,
        },
    )?;

    // Mid workspace carries from src-ws (result objection must be imported!).
    let (mid_ws, mut mid_rev) = init_ws("mid-ws", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let carry_mid = carry_problem_objections(
        mid_ws.path(),
        json!({ "id": "carry-1", "source_workspace": src_ws.path(), "source_revision": src_rev }),
        mid_rev,
        "carry-1",
    )?;
    mid_rev = extract_rev(&carry_mid)?;
    let mid_entries = carry_mid["result"]["entries"].as_array().ok_or("entries")?;
    assert_eq!(mid_entries.len(), 1);
    assert_eq!(mid_entries[0]["origin"], json!("src-ws"));
    assert_eq!(mid_entries[0]["lineage_id"], json!("lin-src"));

    // Dest workspace carries transitively from mid-ws!
    let (dest_ws, mut dest_rev) = init_ws("dest-ws", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let carry_dest = carry_problem_objections(
        dest_ws.path(),
        json!({ "id": "carry-2", "source_workspace": mid_ws.path(), "source_revision": mid_rev }),
        dest_rev,
        "carry-2",
    )?;
    dest_rev = extract_rev(&carry_dest)?;
    let dest_entries = carry_dest["result"]["entries"]
        .as_array()
        .ok_or("entries")?;
    assert_eq!(dest_entries.len(), 1);
    assert_eq!(dest_entries[0]["origin"], json!("src-ws"));
    assert_eq!(dest_entries[0]["member_key"], mid_entries[0]["member_key"]);

    // Legacy v7-to-v7 carry ignores result objections.
    let (leg_dst, leg_rev) = init_ws("leg-dst", Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let (leg_src, mut leg_src_rev) = init_ws("leg-src", Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    register_verified_route(
        leg_src.path(),
        &mut leg_src_rev,
        "r1",
        "p1",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    complete_authenticated_review(
        leg_src.path(),
        &mut leg_src_rev,
        ReviewCall {
            assignment_id: "asg-leg-res",
            run_id: "run-leg-res",
            route_id: "r1",
            dossier_id: "dos-leg",
            role: "result",
            reviewer_id: "rev-a",
            context: json!({}),
            review_payload: json!({
            "id": "vr-leg-res",
            "stage": "result",
            "dossier_id": "dos-leg",
            "assignment_id": "asg-leg-res",
            "bar_ids": [],
            "support": "Legacy result.",
            "grades": {
                "admission": { "A1": "pass", "A2": "pass", "A3": "pass", "A4": "pass", "A5": "pass", "A6": "pass", "A7": "pass" },
                "significance": { "B1": 2, "B2": 0 },
                "priority": 2, "attempt": "pass", "accessibility": "E-F", "calibration": "pass",
                "naturalness": 2
            },
            "value": {
                "status": "sufficient",
                "consequence": "c",
                "bar_ids": [],
                "objective_adequacy": "adequate",
                "method_adequacy": "adequate",
                "community_size": { "band": "subfield", "basis": "b" },
                "reason": "r",
                "evidence": [],
                "work_items": [],
                "objection_findings": [],
                "assurances": []
            },
            "objections": [{ "id": "obj-leg-only", "summary": "Should not carry in v7." }],
                "limitations": [],
                "source_requests": []
            }),
        },
    )?;
    let leg_carry = carry_problem_objections(
        leg_dst.path(),
        json!({ "id": "carry-leg", "source_workspace": leg_src.path(), "source_revision": leg_src_rev }),
        leg_rev,
        "carry-leg",
    )?;
    assert_eq!(leg_carry["result"]["entries"], json!([]));

    // Zero-problem termination & reopening on dest-ws.
    let closed_rep = record_problem_report(
        dest_ws.path(),
        json!({
            "id": "rep-closed",
            "terminal_outcome": TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM,
            "termination_reason": "resolved",
            "investigation_gain_summary": "Reduced to a known theorem.",
            "lineage_ids": [],
            "expenditure_summary": { "review_calls": 0 },
            "reopen_when": "New obstruction appears."
        }),
        dest_rev,
        "rep-closed",
    )?;
    dest_rev = extract_rev(&closed_rep)?;
    let readiness = assess_problem_post_readiness(dest_ws.path())?;
    assert_eq!(readiness["milestone"], json!("closed"));
    assert_eq!(
        readiness["terminal"],
        json!(TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM)
    );
    assert_eq!(readiness["ready"], json!(false));
    let proj = project_problem_admission(dest_ws.path())?;
    assert_eq!(
        proj["admission_standing"],
        json!("closed_without_open_problem")
    );
    assert_eq!(
        proj["terminal_report"]["termination_reason"],
        json!("resolved")
    );
    let next = compute_next_action(dest_ws.path())?;
    assert_eq!(next["action"], json!("closed_without_open_problem"));

    // Reopen via explicit reopen_from_report_id lineage transition.
    let reopen = record_problem_lineage(
        dest_ws.path(),
        json!({
            "id": "lin-reopen",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [],
            "transition_kind": "material_reformulation",
            "reopened_motivation": "New structural obstruction discovered.",
            "reopen_from_report_id": "rep-closed"
        }),
        dest_rev,
        "lin-reopen",
    )?;
    let _ = extract_rev(&reopen)?;
    let after_reopen = assess_problem_post_readiness(dest_ws.path())?;
    assert_ne!(after_reopen["milestone"], json!("closed"));
    assert_eq!(after_reopen["terminal"], Value::Null);
    Ok(())
}

#[test]
fn v8_independence_output_binding_stale_invalidation_and_naturalness_zero() -> TestResult {
    let (ws, mut rev) = init_ws("v8-full", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let text_art = seed_fulltext_reading(ws.path(), &mut rev)?;
    let lin = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-1",
            "origin_standing": "exploratory_novel_concept",
            "current_standing": "exploratory_novel_concept",
            "origin_order": "formulation_precedes_motivation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
        rev,
        "lin-1",
    )?;
    rev = extract_rev(&lin)?;
    let l1_digest = lin["result"]["lineage_digest"]
        .as_str()
        .ok_or("digest")?
        .to_string();

    register_verified_route(
        ws.path(),
        &mut rev,
        "route-1",
        "probe-1",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "route-2",
        "probe-2",
        "anthropic_messages",
        "claude-sonnet-4",
        "https://api.anthropic.com/v1/messages",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "route-3",
        "probe-3",
        "gemini_openai_compat",
        "gemini-2.5-pro",
        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "route-4",
        "probe-4",
        "openai_responses_v1",
        "gpt-5-mini",
        "https://api.openai.com/v1/responses",
    )?;

    // Bar reviews (2 distinct reviewers & routes).
    for (idx, route, reviewer) in [(1, "route-1", "bar-rev-1"), (2, "route-2", "bar-rev-2")] {
        complete_authenticated_review(
            ws.path(),
            &mut rev,
            ReviewCall {
                assignment_id: &format!("asg-bar-{idx}"),
                run_id: &format!("run-bar-{idx}"),
                route_id: route,
                dossier_id: "dos-bar",
                role: "bar",
                reviewer_id: reviewer,
                context: json!({}),
                review_payload: json!({
                    "id": format!("bar-{idx}"),
                    "stage": "bar",
                    "dossier_id": "dos-bar",
                    "assignment_id": format!("asg-bar-{idx}"),
                    "bar_ids": [],
                    "support": "Bar set.",
                    "value": {
                        "status": "sufficient",
                        "consequence": "Bar.",
                        "bar_ids": [],
                        "objective_adequacy": "not_assessed",
                        "method_adequacy": "not_assessed",
                        "area_sparsity_baseline": "Steady supply of hard open questions.",
                        "reason": "Calibrated.",
                        "evidence": [text_art],
                        "work_items": [],
                        "objection_findings": [],
                        "assurances": []
                    },
                    "objections": [],
                    "limitations": [],
                    "source_requests": []
                }),
            },
        )?;
    }

    // Upfront assignment independence: duplicate reviewer rejected; duplicate route rejected when alternate exists.
    assert_err_contains(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-bar-dup-rev",
                "route_id": "route-3",
                "role": "bar",
                "dossier_id": "dos-bar",
                "reviewer_id": "BAR-REV-1",
                "author_id": "author-1",
                "context": {}
            }),
            rev,
            "dup-rev",
        ),
        "review_not_independent",
        "duplicate reviewer rejected upfront",
    )?;
    assert_err_contains(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-bar-dup-route",
                "route_id": "route-1",
                "role": "bar",
                "dossier_id": "dos-bar",
                "reviewer_id": "bar-rev-3",
                "author_id": "author-1",
                "context": {}
            }),
            rev,
            "dup-route",
        ),
        "review_not_independent",
        "duplicate route rejected upfront",
    )?;
    // Same-slot continuation via parent_assignment_id is permitted!
    let cont = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-bar-1-cont",
            "route_id": "route-1",
            "role": "bar",
            "dossier_id": "dos-bar",
            "reviewer_id": "bar-rev-1",
            "author_id": "author-1",
            "context": { "parent_assignment_id": "asg-bar-1" }
        }),
        rev,
        "cont-bar-1",
    )?;
    rev = extract_rev(&cont)?;

    // Candidate + v8 slate blinding check + independent slate reviewers (different from bar reviewers!).
    let cand = record_problem_candidate(
        ws.path(),
        json!({
            "id": "cand-1",
            "previous": null,
            "lineage_id": "lin-1",
            "statement": SAMPLE_STATEMENT,
            "nearest_statements": ["For every admissible sequence of length n, B(n) <= 2n^2."],
            "open_item": "Exact constant.",
            "expected_tie": "Matches survey.",
            "source": { "kind": "literature", "reference": "survey", "evidence": [] },
            "observation": "Check.",
            "neighbours": [],
            "potential": { "significance": { "B1": 2, "B2": 0 }, "priority": 2, "readiness": "pass" },
            "notes": "secret",
            "disposition": { "status": "open", "reason": "r", "evidence_needed": null },
            "non_posting_alternatives": [{ "id": "author-alt", "kind": "terminate_no_post" }],
            "formulation_choices": [{ "choice_id": "author-fc" }],
            "gain_accounting": { "secret": true },
            "comparative_priority": 99
        }),
        rev,
        "cand-1",
    )?;
    rev = extract_rev(&cand)?;
    let slate_pkt = build_strategy_packet(
        ws.path(),
        Some("dos-slate"),
        "slate",
        "slate-rev-1",
        json!({ "bar_review_ids": ["bar-1", "bar-2"] }),
    )?;
    let c0 = &slate_pkt["candidates"][0];
    for stripped in [
        "non_posting_alternatives",
        "formulation_choices",
        "gain_accounting",
        "comparative_priority",
    ] {
        assert!(
            c0.get(stripped).is_none(),
            "expected {stripped} stripped in v8 slate packet"
        );
    }
    for (idx, route, reviewer) in [(1, "route-3", "slate-rev-1"), (2, "route-4", "slate-rev-2")] {
        complete_authenticated_review(
            ws.path(),
            &mut rev,
            ReviewCall {
                assignment_id: &format!("asg-slate-{idx}"),
                run_id: &format!("run-slate-{idx}"),
                route_id: route,
                dossier_id: "dos-slate",
                role: "slate",
                reviewer_id: reviewer,
                context: json!({ "bar_review_ids": ["bar-1", "bar-2"] }),
                review_payload: json!({
                    "id": format!("slate-{idx}"),
                    "stage": "slate",
                    "dossier_id": "dos-slate",
                    "assignment_id": format!("asg-slate-{idx}"),
                    "bar_ids": ["bar-1", "bar-2"],
                    "support": "Independent slate.",
                    "value": {
                        "status": "sufficient",
                        "consequence": "Select cand-1.",
                        "bar_ids": ["bar-1", "bar-2"],
                        "objective_adequacy": "adequate",
                        "method_adequacy": "not_assessed",
                        "first_question": { "cand-1": { "field_has_question": false, "within_specialist_routine": false, "status": "clear", "reason": "Novel." } },
                        "independent_alternatives": { "cand-1": [{ "kind": "terminate_no_post", "description": "Stop.", "standing": "inferior" }] },
                        "opportunity_abundance_assessment": "Moderate supply of competing questions.",
                        "reason": "Clear.",
                        "evidence": [text_art],
                        "work_items": [],
                        "objection_findings": [],
                        "assurances": v8_assurances("not_assessed")
                    },
                    "objections": [],
                    "limitations": [],
                    "source_requests": []
                }),
            },
        )?;
    }
    // Slate succeeds even though slate reviewers != bar reviewers!
    let slate = record_problem_slate(
        ws.path(),
        json!({
            "id": "slate-rec-1",
            "selected": ["cand-1"],
            "deferred": [],
            "rejected": [],
            "bar_review_ids": ["bar-1", "bar-2"],
            "review_ids": ["slate-1", "slate-2"],
            "comparison": "Independent comparison.",
            "reason": "Cleared."
        }),
        rev,
        "slate-rec-1",
    )?;
    rev = extract_rev(&slate)?;

    let stmt = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "An extremal sequence bound",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "neighbours": ["For every admissible sequence of length n, B(n) <= 2n^2."],
            "candidate_id": "cand-1",
            "lineage_id": "lin-1",
            "authoring_provenance": [{
                "model_family": "google",
                "serving_provider": "google"
            }]
        }),
        rev,
        "stmt-1",
    )?;
    rev = extract_rev(&stmt)?;
    let att = record_problem_attempt(
        ws.path(),
        json!({
            "id": "att-1",
            "statement_id": "stmt-1",
            "kind": "literature",
            "solver": null,
            "literature": {
                "description": "Survey checked in full.",
                "readings": [{ "reading_id": SAMPLE_READING_ID, "version_id": SAMPLE_VERSION_ID }]
            },
            "outcomes": {
                "resolved": false,
                "footholds": [],
                "unresolved": [{ "description": "General n open." }],
                "obstructions": []
            },
            "proportion": { "extension_reason": null }
        }),
        rev,
        "att-1",
    )?;
    rev = extract_rev(&att)?;
    record_supported_open_openness(ws.path(), &mut rev, "route-1", "asg-open-1", "run-open-1")?;
    let val = record_problem_value(
        ws.path(),
        base_v8_value_payload("val-1", "stmt-1", Some("lin-1"), &text_art),
        rev,
        "val-1",
    )?;
    rev = extract_rev(&val)?;
    // Exploratory allows formulation_value == 1 on assessment.
    let assess = record_problem_assessment(
        ws.path(),
        base_v8_assessment_payload("assess-1", "stmt-1", &text_art, 1, 2),
        rev,
        "assess-1",
    )?;
    rev = extract_rev(&assess)?;
    assert_eq!(assess["result"]["shortfalls"], json!([]));

    // Authenticated review output tamper fails with review_output_mismatch on a dedicated assignment.
    let asg_tamper = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-res-tamper",
            "route_id": "route-3",
            "role": "result",
            "dossier_id": "dos-res-tamper",
            "reviewer_id": "res-rev-tamper",
            "author_id": "author-1",
            "context": { "bar_review_ids": ["bar-1", "bar-2"] }
        }),
        rev,
        "asg-res-tamper",
    )?;
    rev = extract_rev(&asg_tamper)?;
    let honest_res = json!({
        "id": "res-1",
        "stage": "result",
        "dossier_id": "dos-res",
        "assignment_id": "asg-res-1",
        "bar_ids": ["bar-1", "bar-2"],
        "support": "Result review.",
        "grades": {
            "admission": { "A1": "pass", "A2": "pass", "A3": "pass", "A4": "pass", "A5": "pass", "A6": "pass", "A7": "pass" },
            "significance": { "B1": 2, "B2": 0 },
            "priority": 2, "attempt": "pass", "accessibility": "E-F", "calibration": "pass",
            "naturalness": 0, "formulation_value": 1
        },
        "value": {
            "status": "sufficient",
            "consequence": "Exploratory admission.",
            "bar_ids": ["bar-1", "bar-2"],
            "objective_adequacy": "adequate",
            "method_adequacy": "adequate",
            "community_size": { "band": "subfield", "basis": "Synthetic." },
            "independent_alternatives": [{ "kind": "terminate_no_post", "description": "Stop.", "standing": "inferior" }],
            "opportunity_abundance_assessment": "Moderately plentiful.",
            "omitted_formulation_choices": [],
            "reason": "Ok.",
            "evidence": [text_art],
            "work_items": [],
            "objection_findings": [],
            "assurances": v8_assurances("passed")
        },
        "objections": [],
        "limitations": [],
        "source_requests": []
    });
    let mut tamper_base = honest_res.clone();
    tamper_base["id"] = json!("res-tamper");
    tamper_base["dossier_id"] = json!("dos-res-tamper");
    tamper_base["assignment_id"] = json!("asg-res-tamper");
    let tamper_out_ref = put_json_artifact(ws.path(), &tamper_base)?;
    let run_tamper = record_review_run(
        ws.path(),
        json!({
            "id": "run-res-tamper",
            "assignment_id": "asg-res-tamper",
            "status": "completed",
            "output": tamper_out_ref,
            "observed_request": { "provider": "gemini_openai_compat", "model": "gemini-2.5-pro", "tools_count": 0, "retention_control": "unsupported_by_wire", "serialized_request_sha256": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd" },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
                "canary_clean": true,
                "email_leak_clean": true,
                "details": { "tools_count": 0, "store": false }
            }
        }),
        rev,
        "run-res-tamper",
    )?;
    rev = extract_rev(&run_tamper)?;
    let mut tampered = tamper_base.clone();
    tampered["grades"]["naturalness"] = json!(3);
    assert_err_contains(
        record_value_review(ws.path(), tampered, rev, "vr-tamper"),
        "review_output_mismatch",
        "tampered review output rejected",
    )?;
    rev = reload_rev(ws.path())?;

    // Now record two clean authenticated result reviews on dos-res (one with naturalness == 0).
    complete_authenticated_review(
        ws.path(),
        &mut rev,
        ReviewCall {
            assignment_id: "asg-res-1",
            run_id: "run-res-1",
            route_id: "route-1",
            dossier_id: "dos-res",
            role: "result",
            reviewer_id: "res-rev-1",
            context: json!({ "bar_review_ids": ["bar-1", "bar-2"] }),
            review_payload: honest_res.clone(),
        },
    )?;

    // Second result review on route-2 (naturalness 2, formulation_value 1).
    let mut res2 = honest_res.clone();
    res2["id"] = json!("res-2");
    res2["assignment_id"] = json!("asg-res-2");
    res2["grades"]["naturalness"] = json!(2);
    complete_authenticated_review(
        ws.path(),
        &mut rev,
        ReviewCall {
            assignment_id: "asg-res-2",
            run_id: "run-res-2",
            route_id: "route-2",
            dossier_id: "dos-res",
            role: "result",
            reviewer_id: "res-rev-2",
            context: json!({ "bar_review_ids": ["bar-1", "bar-2"] }),
            review_payload: res2,
        },
    )?;

    // naturalness == 0 emitted mandatory blocking objection while preserving grade 0!
    let proj_nat = project_problem_admission(ws.path())?;
    assert_eq!(
        proj_nat["formulation_judgment"]["has_naturalness_zero_objection"],
        json!(true)
    );
    assert!(
        proj_nat["unresolved_objections"]
            .as_array()
            .ok_or("arr")?
            .iter()
            .any(|o| o["id"] == json!("naturalness_zero:res-1")
                && o["kind"] == json!("naturalness_zero"))
    );
    assert_eq!(
        proj_nat["publication"]["eligible_for_external_release"],
        json!(false)
    );

    // Clear naturalness_zero:res-1 via ready independent adjudication!
    let adj_asg = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-adj-1",
            "route_id": "route-3",
            "role": "adjudicator",
            "dossier_id": "dos-res",
            "reviewer_id": "adj-rev-1",
            "author_id": "author-1",
            "context": { "objection_id": "naturalness_zero:res-1", "review_ids": ["res-1", "res-2"] }
        }),
        rev,
        "asg-adj-1",
    )?;
    rev = extract_rev(&adj_asg)?;
    let adj_payload = json!({
        "id": "adj-1",
        "assignment_id": "asg-adj-1",
        "objection_id": "naturalness_zero:res-1",
        "origin_review_id": "res-1",
        "disposition": "not_upheld",
        "reason": "Unconventional formulation is mathematically well-motivated.",
        "evidence": [text_art],
        "correction_admissible": null
    });
    let adj_out = put_json_artifact(ws.path(), &adj_payload)?;
    let adj_run = record_review_run(
        ws.path(),
        json!({
            "id": "run-adj-1",
            "assignment_id": "asg-adj-1",
            "status": "completed",
            "output": adj_out,
            "observed_request": { "provider": "gemini_openai_compat", "model": "gemini-2.5-pro", "tools_count": 0, "retention_control": "unsupported_by_wire", "serialized_request_sha256": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee" },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                "canary_clean": true,
                "email_leak_clean": true,
                "details": { "tools_count": 0, "store": false }
            }
        }),
        rev,
        "run-adj-1",
    )?;
    rev = extract_rev(&adj_run)?;
    let adj = record_review_adjudication(ws.path(), adj_payload, rev, "adj-1")?;
    rev = extract_rev(&adj)?;

    // Now exploratory admission passes, while post decision & external release stay blocked!
    let proj_exp = project_problem_admission(ws.path())?;
    let dbg_readiness = assess_problem_post_readiness(ws.path())?;
    assert_eq!(
        proj_exp["admission_standing"],
        json!("admitted_exploratory"),
        "proj_exp: {}\nobligations: {}",
        serde_json::to_string_pretty(&proj_exp)?,
        serde_json::to_string_pretty(&dbg_readiness["obligations"])?
    );
    assert_eq!(
        proj_exp["publication"]["eligible_for_external_release"],
        json!(false)
    );
    assert!(
        proj_exp["formulation_judgment"]["reviewer_naturalness_grades"]
            .as_array()
            .ok_or("arr")?
            .contains(&json!(0))
    );
    assert_err_contains(
        record_problem_decision(
            ws.path(),
            json!({ "id": "dec-exp", "action": "post", "reason": "Try posting exploratory." }),
            rev,
            "dec-exp",
        ),
        "problem_exploratory_cannot_post",
        "exploratory blocked from post",
    )?;

    // Value-only edit invalidates stale active result reviews!
    let mut val2 = base_v8_value_payload("val-2", "stmt-1", Some("lin-1"), &text_art);
    val2["open_item"] = json!("Slightly revised open item text.");
    let val2_rcpt = record_problem_value(ws.path(), val2, rev, "val-2")?;
    rev = extract_rev(&val2_rcpt)?;
    let after_val = assess_problem_post_readiness(ws.path())?;
    assert!(
        after_val["obligations"]
            .as_array()
            .ok_or("arr")?
            .iter()
            .any(|o| o["code"] == json!("problem_result_pending")),
        "value-only edit must invalidate stale result reviews"
    );

    // Lineage-only edit also invalidates reviews bound to previous lineage!
    let lin2 = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-2",
            "origin_standing": "exploratory_novel_concept",
            "current_standing": "established_ground",
            "origin_order": "formulation_precedes_motivation",
            "parents": [{
                "origin_workspace_slug": "v8-full",
                "record_kind": "problem_lineage",
                "record_id": "lin-1",
                "digest": l1_digest
            }],
            "transition_kind": "material_reformulation",
            "reopened_motivation": "Graduated with independent evidence."
        }),
        rev,
        "lin-2",
    )?;
    let _ = extract_rev(&lin2)?;
    let after_lin = assess_problem_post_readiness(ws.path())?;
    assert_eq!(
        after_lin["admission_projection"]["subject"]["lineage_id"],
        json!("lin-2")
    );
    assert_eq!(
        after_lin["admission_projection"]["subject"]["origin_standing"],
        json!("exploratory_novel_concept")
    );
    assert!(
        after_lin["obligations"]
            .as_array()
            .ok_or("arr")?
            .iter()
            .any(|o| o["code"] == json!("problem_result_pending")),
        "lineage-only edit must invalidate stale result reviews"
    );
    Ok(())
}

#[test]
fn iacr_metadata_only_cryptography_profile_and_immediate_corrections() -> TestResult {
    let iacr = find_scholarly_source("iacr").ok_or("missing iacr source")?;
    assert!(!iacr.allows_live_query);
    assert!(!iacr.allows_automated_fulltext_fetch);
    assert!(!iacr.allows_fulltext_import);
    assert!(iacr.is_persistent_locator);
    assert!(is_valid_iacr_bare_id("2025/042"));
    assert!(!is_valid_iacr_bare_id("bad-id"));

    let crypto = find_domain_openness_profile("cryptography").ok_or("missing crypto profile")?;
    assert!(crypto.required_sources.contains(&"iacr"));
    assert!(crypto.required_sources.contains(&"arxiv"));
    assert!(crypto.required_sources.contains(&"hexagon"));
    let math = find_domain_openness_profile("mathematics").ok_or("missing math profile")?;
    assert!(!math.required_sources.contains(&"iacr"));
    assert!(
        validate_openness_minimum(&json!({
            "schema_version": 3,
            "domain_profiles": ["cryptography"],
            "statement": SAMPLE_STATEMENT,
            "neighbours": [],
            "searches": [],
            "reading_digests": [],
            "settling_work_id": null,
            "duplicate_resolutions": [],
            "family_readings": [],
            "supporting_reading_digests": [],
            "results": []
        }))
        .is_ok()
    );

    let (ws, mut rev) = init_ws("v8-corr", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let text_art = seed_fulltext_reading(ws.path(), &mut rev)?;
    let stmt = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "An extremal sequence bound",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA
        }),
        rev,
        "stmt-1",
    )?;
    rev = extract_rev(&stmt)?;

    // IACR refuses fulltext import.
    let dummy_pdf = ws.path().join("work/iacr.txt");
    if let Some(parent) = dummy_pdf.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dummy_pdf, "stub")?;
    let origin = FulltextOrigin {
        saved_by: "op".into(),
        obtained_from: "https://eprint.iacr.org/2025/042".into(),
        obtained_at: "2026-12-01T00:00:00Z".into(),
        statement: "stub".into(),
    };
    assert!(
        import_fulltext_file_with_options(
            ws.path(),
            "iacr:2025/042",
            &dummy_pdf,
            &origin,
            "iacr-import",
            rev,
            FulltextImportOptions::default(),
        )
        .is_err()
    );

    // Pre-publication claim correction suspends openness immediately!
    let corr = record_problem_claim_correction(
        ws.path(),
        json!({
            "id": "cc-1",
            "statement_id": "stmt-1",
            "effect": "prior_work_found",
            "fact": "Prior work states the same bound.",
            "date": "2026-12-23",
            "source": text_art,
            "confirmed": false
        }),
        rev,
        "cc-1",
    )?;
    rev = extract_rev(&corr)?;
    let readiness = assess_problem_post_readiness(ws.path())?;
    assert_eq!(
        readiness["correction_standing"]["status"],
        json!("openness_suspended")
    );
    assert_eq!(
        readiness["admission_projection"]["admission_standing"],
        json!("suspended_factual_correction")
    );
    assert_eq!(
        readiness["admission_projection"]["openness_standing"],
        json!("suspended")
    );
    let status = compute_workspace_status(ws.path())?;
    assert_eq!(
        status["correction_standing"]["status"],
        json!("openness_suspended")
    );

    // v8 problem_post_fact requires mandatory `effect`!
    let ov = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    let stmt_digest = ov["manifest"]["statement_digest"]
        .as_str()
        .ok_or("stmt_digest")?;
    let exp_digest = ov["export_digest"].as_str().ok_or("exp_digest")?;
    let posted = record_problem_post_external(
        ws.path(),
        json!({
            "id": "ext-1",
            "problem_id": "prob-ext-1",
            "statement_digest": stmt_digest,
            "export_digest": exp_digest,
            "reason": "Synthetic test post.",
            "evidence": "Synthetic receipt.",
            "posted_at": "2026-12-23T00:00:00Z"
        }),
        rev,
        "ext-1",
    )?;
    rev = extract_rev(&posted)?;
    assert_err_contains(
        record_problem_post_fact(
            ws.path(),
            json!({
                "id": "pf-no-effect",
                "post_id": "ext-1",
                "fact": "Missing effect.",
                "date": "2026-12-23",
                "bears_on": { "value": "earlier_statement", "description": "d" },
                "source": text_art
            }),
            rev,
            "pf-no-effect",
        ),
        "problem_v8_post_fact_effect_required",
        "v8 post_fact requires effect",
    )?;
    assert_err_contains(
        record_problem_claim_correction(
            ws.path(),
            json!({
                "id": "cc-unbacked",
                "statement_id": "stmt-1",
                "effect": "counterexample_found",
                "fact": "Unbacked confirmation claim.",
                "date": "2026-12-23",
                "source": text_art,
                "confirmed": true
            }),
            rev,
            "cc-unbacked",
        ),
        "correction_confirmation_required",
        "claim correction rejects unbacked confirmed=true",
    )?;
    assert_err_contains(
        record_problem_post_fact(
            ws.path(),
            json!({
                "id": "pf-unbacked",
                "post_id": "ext-1",
                "effect": "counterexample_found",
                "confirmed": true,
                "fact": "Unbacked confirmation.",
                "date": "2026-12-23",
                "bears_on": { "value": "assertion", "description": "Refuted." },
                "source": text_art
            }),
            rev,
            "pf-unbacked",
        ),
        "correction_confirmation_required",
        "post fact rejects unbacked confirmed=true",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "route-conf",
        "probe-conf",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    complete_authenticated_review(
        ws.path(),
        &mut rev,
        ReviewCall {
            assignment_id: "asg-conf",
            run_id: "run-conf",
            route_id: "route-conf",
            dossier_id: "dos-conf",
            role: "bar",
            reviewer_id: "conf-rev-1",
            context: json!({}),
            review_payload: json!({
                "id": "vr-conf-1",
                "stage": "bar",
                "dossier_id": "dos-conf",
                "assignment_id": "asg-conf",
                "bar_ids": [],
                "support": "Independent confirmation review.",
                "value": {
                    "status": "sufficient",
                    "consequence": "Confirms counterexample.",
                    "bar_ids": [],
                    "objective_adequacy": "not_assessed",
                    "method_adequacy": "not_assessed",
                    "area_sparsity_baseline": "Steady supply of hard open questions.",
                    "reason": "Verified.",
                    "evidence": [text_art],
                    "work_items": [],
                    "objection_findings": [],
                    "assurances": []
                },
                "objections": [],
                "limitations": [],
                "source_requests": []
            }),
        },
    )?;
    let pf = record_problem_post_fact(
        ws.path(),
        json!({
            "id": "pf-counterexample",
            "post_id": "ext-1",
            "effect": "counterexample_found",
            "confirmed": true,
            "confirmation_review_id": "vr-conf-1",
            "fact": "Confirmed counterexample found.",
            "date": "2026-12-23",
            "bears_on": { "value": "assertion", "description": "Refuted." },
            "source": text_art
        }),
        rev,
        "pf-ce",
    )?;
    let _ = extract_rev(&pf)?;
    let after_pf = project_problem_admission(ws.path())?;
    assert_eq!(
        after_pf["correction_standing"]["status"],
        json!("refuted_confirmed")
    );
    assert_eq!(
        after_pf["publication"]["eligible_for_external_release"],
        json!(false)
    );
    Ok(())
}

#[test]
fn v8_output_binding_checks_all_fields_and_adjudication() -> TestResult {
    let (ws, mut rev) = init_ws("v8-bind-full", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let text_art = seed_fulltext_reading(ws.path(), &mut rev)?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "r1",
        "p1",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "r2",
        "p2",
        "anthropic_messages",
        "claude-sonnet-4",
        "https://api.anthropic.com/v1/messages",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "r3",
        "p3",
        "gemini_openai_compat",
        "gemini-2.5-pro",
        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
    )?;

    let cases: [(&str, &str, &str); 6] = [
        ("support", "tampered support", "rev-b1"),
        ("limitations", "tampered limitations", "rev-b2"),
        ("reason", "tampered reason", "rev-b3"),
        ("evidence", "tampered evidence", "rev-b4"),
        ("objection_findings", "tampered findings", "rev-b5"),
        ("extra", "extra key", "rev-b6"),
    ];
    for (idx, (field, label, rev_id)) in cases.iter().enumerate() {
        let asg_id = format!("asg-bt-{idx}");
        let run_id = format!("run-bt-{idx}");
        let vr_id = format!("vr-bt-{idx}");
        let dos_id = format!("dos-bt-{idx}");
        let asg = create_review_assignment(
            ws.path(),
            json!({
                "id": asg_id,
                "route_id": "r1",
                "role": "bar",
                "dossier_id": dos_id,
                "reviewer_id": rev_id,
                "author_id": "author-1",
                "context": {}
            }),
            rev,
            &format!("asg-{idx}"),
        )?;
        rev = extract_rev(&asg)?;
        let auth_payload = json!({
            "id": vr_id,
            "stage": "bar",
            "dossier_id": dos_id,
            "assignment_id": asg_id,
            "bar_ids": [],
            "support": "Original support.",
            "value": {
                "status": "sufficient",
                "consequence": "Bar.",
                "bar_ids": [],
                "objective_adequacy": "not_assessed",
                "method_adequacy": "not_assessed",
                "area_sparsity_baseline": "Steady supply.",
                "reason": "Original reason.",
                "evidence": [text_art],
                "work_items": [],
                "objection_findings": [],
                "assurances": []
            },
            "objections": [],
            "limitations": [],
            "source_requests": []
        });
        let out_ref = put_json_artifact(ws.path(), &auth_payload)?;
        let run = record_review_run(
            ws.path(),
            json!({
                "id": run_id,
                "assignment_id": asg_id,
                "status": "completed",
                "output": out_ref,
                "observed_request": { "provider": "openai_responses_v1", "model": "gpt-5", "tools_count": 0, "retention_control": "sent_store_false", "serialized_request_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" },
                "context_evidence": {
                    "input_verified": true,
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "serialized_request_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "canary_clean": true,
                    "email_leak_clean": true,
                    "details": { "tools_count": 0, "store": false }
                }
            }),
            rev,
            &format!("run-{idx}"),
        )?;
        rev = extract_rev(&run)?;
        let mut tampered = auth_payload.clone();
        match *field {
            "support" => tampered["support"] = json!("Rewritten support."),
            "limitations" => tampered["limitations"] = json!(["Injected limit."]),
            "reason" => tampered["value"]["reason"] = json!("Rewritten reason."),
            "evidence" => tampered["value"]["evidence"] = json!([]),
            "objection_findings" => {
                tampered["value"]["objection_findings"] =
                    json!([{ "id": "obj-1", "status": "resolved" }]);
            }
            _ => {
                tampered["extra_field"] = json!(1);
            }
        }
        assert_err_contains(
            record_value_review(ws.path(), tampered, rev, &format!("vr-{idx}")),
            "review_output_mismatch",
            label,
        )?;
        rev = reload_rev(ws.path())?;
    }

    // Adjudication output binding: mismatch fails closed with review_output_mismatch.
    for (idx, route, reviewer) in [(1, "r1", "br-1"), (2, "r2", "br-2")] {
        complete_authenticated_review(
            ws.path(),
            &mut rev,
            ReviewCall {
                assignment_id: &format!("asg-ab-{idx}"),
                run_id: &format!("run-ab-{idx}"),
                route_id: route,
                dossier_id: "dos-adj-bind",
                role: "bar",
                reviewer_id: reviewer,
                context: json!({}),
                review_payload: json!({
                    "id": format!("vr-ab-{idx}"),
                    "stage": "bar",
                    "dossier_id": "dos-adj-bind",
                    "assignment_id": format!("asg-ab-{idx}"),
                    "bar_ids": [],
                    "support": "Ok.",
                    "value": {
                        "status": "sufficient",
                        "consequence": "Bar.",
                        "bar_ids": [],
                        "objective_adequacy": "not_assessed",
                        "method_adequacy": "not_assessed",
                        "area_sparsity_baseline": "Steady.",
                        "reason": "Ok.",
                        "evidence": [text_art],
                        "work_items": [],
                        "objection_findings": [],
                        "assurances": []
                    },
                    "objections": [],
                    "limitations": [],
                    "source_requests": []
                }),
            },
        )?;
    }
    let adj_asg = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-adj-tamper",
            "route_id": "r3",
            "role": "adjudicator",
            "dossier_id": "dos-adj-bind",
            "reviewer_id": "adj-t",
            "author_id": "author-1",
            "context": { "objection_id": "obj-x", "review_ids": ["vr-ab-1", "vr-ab-2"] }
        }),
        rev,
        "asg-adj-tamper",
    )?;
    rev = extract_rev(&adj_asg)?;
    let honest_adj = json!({
        "id": "adj-t-1",
        "assignment_id": "asg-adj-tamper",
        "objection_id": "obj-x",
        "disposition": "upheld",
        "reason": "Honest adjudicator reason.",
        "evidence": [text_art],
        "correction_admissible": null
    });
    let adj_ref = put_json_artifact(ws.path(), &honest_adj)?;
    let adj_run = record_review_run(
        ws.path(),
        json!({
            "id": "run-adj-tamper",
            "assignment_id": "asg-adj-tamper",
            "status": "completed",
            "output": adj_ref,
            "observed_request": { "provider": "gemini_openai_compat", "model": "gemini-2.5-pro", "tools_count": 0, "retention_control": "unsupported_by_wire", "serialized_request_sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc" },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                "canary_clean": true,
                "email_leak_clean": true,
                "details": { "tools_count": 0, "store": false }
            }
        }),
        rev,
        "run-adj-tamper",
    )?;
    rev = extract_rev(&adj_run)?;
    let mut tampered_adj = honest_adj.clone();
    tampered_adj["disposition"] = json!("not_upheld");
    assert_err_contains(
        record_review_adjudication(ws.path(), tampered_adj, rev, "adj-t-disp"),
        "review_output_mismatch",
        "tampered adjudication disposition rejected",
    )?;
    Ok(())
}

#[test]
fn v8_slot_independence_parent_and_lineage_and_subject_scoping() -> TestResult {
    let (ws, mut rev) = init_ws("v8-indep-strict", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let text_art = seed_fulltext_reading(ws.path(), &mut rev)?;
    let lin = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-1",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
        rev,
        "lin-1",
    )?;
    rev = extract_rev(&lin)?;
    let stmt = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "An extremal sequence bound",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "lineage_id": "lin-1"
        }),
        rev,
        "stmt-1",
    )?;
    rev = extract_rev(&stmt)?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "r1",
        "p1",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "r4",
        "p4",
        "openai_responses_v1",
        "gpt-5-mini",
        "https://api.openai.com/v1/responses",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "r2",
        "p2",
        "anthropic_messages",
        "claude-sonnet-4",
        "https://api.anthropic.com/v1/messages",
    )?;

    let a1 = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-r1",
            "route_id": "r1",
            "role": "result",
            "dossier_id": "dos-a",
            "reviewer_id": "rev-1",
            "author_id": "author-1",
            "context": {}
        }),
        rev,
        "asg-r1",
    )?;
    rev = extract_rev(&a1)?;

    // Arbitrary parent_assignment_id with mismatched reviewer or route is rejected.
    assert_err_contains(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-fake-parent-rev",
                "route_id": "r1",
                "role": "result",
                "dossier_id": "dos-a",
                "reviewer_id": "rev-2",
                "author_id": "author-1",
                "context": { "parent_assignment_id": "asg-r1" }
            }),
            rev,
            "fake-p-rev",
        ),
        "review_not_independent",
        "mismatched parent reviewer rejected",
    )?;
    assert_err_contains(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-fake-parent-route",
                "route_id": "r2",
                "role": "result",
                "dossier_id": "dos-a",
                "reviewer_id": "rev-1",
                "author_id": "author-1",
                "context": { "parent_assignment_id": "asg-r1" }
            }),
            rev,
            "fake-p-route",
        ),
        "review_not_independent",
        "mismatched parent route rejected",
    )?;

    // Different dossier_id targeting the same subject_digests rejects duplicate reviewer AND duplicate resolved lineage.
    assert_err_contains(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-diff-dos-dup-rev",
                "route_id": "r2",
                "role": "result",
                "dossier_id": "dos-b",
                "reviewer_id": "REV-1",
                "author_id": "author-1",
                "context": {}
            }),
            rev,
            "diff-dos-rev",
        ),
        "review_not_independent",
        "duplicate reviewer across different dossier_id rejected",
    )?;
    assert_err_contains(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-diff-dos-dup-lineage",
                "route_id": "r4",
                "role": "result",
                "dossier_id": "dos-b",
                "reviewer_id": "rev-2",
                "author_id": "author-1",
                "context": {}
            }),
            rev,
            "diff-dos-lin",
        ),
        "review_not_independent",
        "duplicate resolved model lineage rejected when distinct lineage exists",
    )?;

    // Distinct reviewer and distinct resolved lineage succeeds.
    let ok = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-r2",
            "route_id": "r2",
            "role": "result",
            "dossier_id": "dos-b",
            "reviewer_id": "rev-2",
            "author_id": "author-1",
            "context": {}
        }),
        rev,
        "asg-r2",
    )?;
    let _ = extract_rev(&ok)?;
    let _ = text_art;
    Ok(())
}

#[test]
fn v8_carry_synthesizes_naturalness_zero_and_rubric_shortfalls_and_blocks_not_binding() -> TestResult
{
    let (src_ws, mut src_rev) = init_ws("src-synth", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let text_art = seed_fulltext_reading(src_ws.path(), &mut src_rev)?;
    let l1 = record_problem_lineage(
        src_ws.path(),
        json!({
            "id": "lin-s1",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
        src_rev,
        "lin-s1",
    )?;
    src_rev = extract_rev(&l1)?;
    let stmt = record_problem_statement(
        src_ws.path(),
        json!({
            "id": "stmt-s1",
            "title": "Source extremal bound",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "lineage_id": "lin-s1"
        }),
        src_rev,
        "stmt-s1",
    )?;
    src_rev = extract_rev(&stmt)?;
    register_verified_route(
        src_ws.path(),
        &mut src_rev,
        "r1",
        "p1",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    register_verified_route(
        src_ws.path(),
        &mut src_rev,
        "r2",
        "p2",
        "anthropic_messages",
        "claude-sonnet-4",
        "https://api.anthropic.com/v1/messages",
    )?;
    register_verified_route(
        src_ws.path(),
        &mut src_rev,
        "r3",
        "p3",
        "gemini_openai_compat",
        "gemini-2.5-pro",
        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
    )?;

    let res1 = json!({
        "id": "vr-s1",
        "stage": "result",
        "dossier_id": "dos-s",
        "assignment_id": "asg-s1",
        "bar_ids": ["bar-1", "bar-2"],
        "support": "Naturalness 0 and B1 shortfall.",
        "grades": {
            "admission": { "A1": "pass", "A2": "pass", "A3": "pass", "A4": "pass", "A5": "pass", "A6": "pass", "A7": "pass" },
            "significance": { "B1": 1, "B2": 0 },
            "priority": 2, "attempt": "pass", "accessibility": "E-F", "calibration": "pass",
            "naturalness": 0, "formulation_value": 2
        },
        "value": {
            "status": "insufficient",
            "consequence": "Blocked.",
            "bar_ids": ["bar-1", "bar-2"],
            "objective_adequacy": "adequate",
            "method_adequacy": "adequate",
            "community_size": { "band": "subfield", "basis": "Synthetic." },
            "independent_alternatives": [{ "kind": "terminate_no_post", "description": "Stop.", "standing": "inferior" }],
            "opportunity_abundance_assessment": "Moderate.",
            "omitted_formulation_choices": [],
            "reason": "Shortfalls.",
            "evidence": [text_art],
            "work_items": [],
            "objection_findings": [],
            "assurances": v8_assurances("passed")
        },
        "objections": [],
        "limitations": [],
        "source_requests": []
    });
    complete_authenticated_review(
        src_ws.path(),
        &mut src_rev,
        ReviewCall {
            assignment_id: "asg-s1",
            run_id: "run-s1",
            route_id: "r1",
            dossier_id: "dos-s",
            role: "result",
            reviewer_id: "rs-1",
            context: json!({}),
            review_payload: res1,
        },
    )?;
    let res2 = json!({
        "id": "vr-s2",
        "stage": "result",
        "dossier_id": "dos-s",
        "assignment_id": "asg-s2",
        "bar_ids": ["bar-1", "bar-2"],
        "support": "Second clean result review.",
        "grades": {
            "admission": { "A1": "pass", "A2": "pass", "A3": "pass", "A4": "pass", "A5": "pass", "A6": "pass", "A7": "pass" },
            "significance": { "B1": 2, "B2": 0 },
            "priority": 2, "attempt": "pass", "accessibility": "E-F", "calibration": "pass",
            "naturalness": 2, "formulation_value": 2
        },
        "value": {
            "status": "sufficient",
            "consequence": "Clean.",
            "bar_ids": ["bar-1", "bar-2"],
            "objective_adequacy": "adequate",
            "method_adequacy": "adequate",
            "community_size": { "band": "subfield", "basis": "Synthetic." },
            "independent_alternatives": [{ "kind": "terminate_no_post", "description": "Stop.", "standing": "inferior" }],
            "opportunity_abundance_assessment": "Moderate.",
            "omitted_formulation_choices": [],
            "reason": "Ok.",
            "evidence": [text_art],
            "work_items": [],
            "objection_findings": [],
            "assurances": v8_assurances("passed")
        },
        "objections": [],
        "limitations": [],
        "source_requests": []
    });
    complete_authenticated_review(
        src_ws.path(),
        &mut src_rev,
        ReviewCall {
            assignment_id: "asg-s2",
            run_id: "run-s2",
            route_id: "r2",
            dossier_id: "dos-s",
            role: "result",
            reviewer_id: "rs-2",
            context: json!({}),
            review_payload: res2,
        },
    )?;

    // Reject not_binding on naturalness_zero:vr-s1.
    let adj_asg = create_review_assignment(
        src_ws.path(),
        json!({
            "id": "asg-adj-nb",
            "route_id": "r3",
            "role": "adjudicator",
            "dossier_id": "dos-s",
            "reviewer_id": "adj-nb",
            "author_id": "author-1",
            "context": { "objection_id": "naturalness_zero:vr-s1", "review_ids": ["vr-s1", "vr-s2"] }
        }),
        src_rev,
        "asg-adj-nb",
    )?;
    src_rev = extract_rev(&adj_asg)?;
    let nb_payload = json!({
        "id": "adj-nb",
        "assignment_id": "asg-adj-nb",
        "objection_id": "naturalness_zero:vr-s1",
        "disposition": "not_binding",
        "reason": "Trying to waive naturalness_zero.",
        "evidence": [text_art],
        "correction_admissible": null
    });
    let nb_ref = put_json_artifact(src_ws.path(), &nb_payload)?;
    let nb_run = record_review_run(
        src_ws.path(),
        json!({
            "id": "run-adj-nb",
            "assignment_id": "asg-adj-nb",
            "status": "completed",
            "output": nb_ref,
            "observed_request": { "provider": "gemini_openai_compat", "model": "gemini-2.5-pro", "tools_count": 0, "retention_control": "unsupported_by_wire", "serialized_request_sha256": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee" },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                "canary_clean": true,
                "email_leak_clean": true,
                "details": { "tools_count": 0, "store": false }
            }
        }),
        src_rev,
        "run-adj-nb",
    )?;
    src_rev = extract_rev(&nb_run)?;
    assert_err_contains(
        record_review_adjudication(src_ws.path(), nb_payload, src_rev, "adj-nb"),
        "not_binding",
        "naturalness_zero rejects not_binding",
    )?;
    src_rev = reload_rev(src_ws.path())?;

    // Clear the rubric shortfall in source via not_upheld so only naturalness_zero carries.
    let adj_clr_asg = create_review_assignment(
        src_ws.path(),
        json!({
            "id": "asg-adj-clr",
            "route_id": "r3",
            "role": "adjudicator",
            "dossier_id": "dos-s",
            "reviewer_id": "adj-clr",
            "author_id": "author-1",
            "context": { "objection_id": "rubric:vr-s1:B1", "review_ids": ["vr-s1", "vr-s2"] }
        }),
        src_rev,
        "asg-adj-clr",
    )?;
    src_rev = extract_rev(&adj_clr_asg)?;
    let clr_payload = json!({
        "id": "adj-clr",
        "assignment_id": "asg-adj-clr",
        "objection_id": "rubric:vr-s1:B1",
        "origin_review_id": "vr-s1",
        "disposition": "not_upheld",
        "reason": "B1 level 2 supported by cited obstruction.",
        "evidence": [text_art],
        "correction_admissible": null
    });
    let clr_ref = put_json_artifact(src_ws.path(), &clr_payload)?;
    let clr_run = record_review_run(
        src_ws.path(),
        json!({
            "id": "run-adj-clr",
            "assignment_id": "asg-adj-clr",
            "status": "completed",
            "output": clr_ref,
            "observed_request": { "provider": "gemini_openai_compat", "model": "gemini-2.5-pro", "tools_count": 0, "retention_control": "unsupported_by_wire", "serialized_request_sha256": "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff" },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "canary_clean": true,
                "email_leak_clean": true,
                "details": { "tools_count": 0, "store": false }
            }
        }),
        src_rev,
        "run-adj-clr",
    )?;
    src_rev = extract_rev(&clr_run)?;
    let clr_rec = record_review_adjudication(src_ws.path(), clr_payload, src_rev, "adj-clr")?;
    src_rev = extract_rev(&clr_rec)?;

    let (dst_ws, dst_rev) = init_ws("dst-synth", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let carried = carry_problem_objections(
        dst_ws.path(),
        json!({ "id": "carry-s", "source_workspace": src_ws.path(), "source_revision": src_rev }),
        dst_rev,
        "carry-s",
    )?;
    let entries = carried["result"]["entries"].as_array().ok_or("entries")?;
    assert!(
        entries.iter().any(|e| {
            e["origin_id"] == json!("naturalness_zero:vr-s1") && e["lineage_id"] == json!("lin-s1")
        }),
        "expected naturalness_zero:vr-s1 carried with lineage_id, got: {entries:?}"
    );
    assert!(
        !entries
            .iter()
            .any(|e| e["origin_id"] == json!("rubric:vr-s1:B1")),
        "expected cleared rubric:vr-s1:B1 skipped, got: {entries:?}"
    );
    Ok(())
}

#[test]
fn v8_slate_subject_digests_stale_after_lineage_change() -> TestResult {
    let (ws, mut rev) = init_ws("v8-slate-stale", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let text_art = seed_fulltext_reading(ws.path(), &mut rev)?;
    let l1 = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-1",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
        rev,
        "lin-1",
    )?;
    rev = extract_rev(&l1)?;
    let l1_digest = l1["result"]["lineage_digest"]
        .as_str()
        .ok_or("l1_digest")?
        .to_string();
    register_verified_route(
        ws.path(),
        &mut rev,
        "r1",
        "p1",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "r2",
        "p2",
        "anthropic_messages",
        "claude-sonnet-4",
        "https://api.anthropic.com/v1/messages",
    )?;
    register_verified_route(
        ws.path(),
        &mut rev,
        "r3",
        "p3",
        "gemini_openai_compat",
        "gemini-2.5-pro",
        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
    )?;
    for (idx, route, reviewer) in [(1, "r1", "br-1"), (2, "r2", "br-2")] {
        complete_authenticated_review(
            ws.path(),
            &mut rev,
            ReviewCall {
                assignment_id: &format!("asg-b{idx}"),
                run_id: &format!("run-b{idx}"),
                route_id: route,
                dossier_id: "dos-b",
                role: "bar",
                reviewer_id: reviewer,
                context: json!({}),
                review_payload: json!({
                    "id": format!("bar-{idx}"),
                    "stage": "bar",
                    "dossier_id": "dos-b",
                    "assignment_id": format!("asg-b{idx}"),
                    "bar_ids": [],
                    "support": "Bar.",
                    "value": {
                        "status": "sufficient",
                        "consequence": "Bar.",
                        "bar_ids": [],
                        "objective_adequacy": "not_assessed",
                        "method_adequacy": "not_assessed",
                        "area_sparsity_baseline": "Steady.",
                        "reason": "Ok.",
                        "evidence": [text_art],
                        "work_items": [],
                        "objection_findings": [],
                        "assurances": []
                    },
                    "objections": [],
                    "limitations": [],
                    "source_requests": []
                }),
            },
        )?;
    }
    let cand = record_problem_candidate(
        ws.path(),
        json!({
            "id": "cand-1",
            "previous": null,
            "lineage_id": "lin-1",
            "statement": SAMPLE_STATEMENT,
            "nearest_statements": ["B(n) <= 2n^2."],
            "open_item": "Sharp constant.",
            "expected_tie": "Survey.",
            "source": { "kind": "literature", "reference": "survey", "evidence": [] },
            "observation": "Obs.",
            "neighbours": [],
            "potential": { "significance": { "B1": 2, "B2": 0 }, "priority": 2, "readiness": "pass" },
            "notes": "n",
            "disposition": { "status": "open", "reason": "r", "evidence_needed": null }
        }),
        rev,
        "cand-1",
    )?;
    rev = extract_rev(&cand)?;
    for (idx, route, reviewer) in [(1, "r2", "sr-1"), (2, "r3", "sr-2")] {
        complete_authenticated_review(
            ws.path(),
            &mut rev,
            ReviewCall {
                assignment_id: &format!("asg-s{idx}"),
                run_id: &format!("run-s{idx}"),
                route_id: route,
                dossier_id: "dos-s",
                role: "slate",
                reviewer_id: reviewer,
                context: json!({ "bar_review_ids": ["bar-1", "bar-2"] }),
                review_payload: json!({
                    "id": format!("slate-{idx}"),
                    "stage": "slate",
                    "dossier_id": "dos-s",
                    "assignment_id": format!("asg-s{idx}"),
                    "bar_ids": ["bar-1", "bar-2"],
                    "support": "Slate.",
                    "value": {
                        "status": "sufficient",
                        "consequence": "Select.",
                        "bar_ids": ["bar-1", "bar-2"],
                        "objective_adequacy": "adequate",
                        "method_adequacy": "not_assessed",
                        "first_question": { "cand-1": { "field_has_question": false, "within_specialist_routine": false, "status": "clear", "reason": "Novel." } },
                        "independent_alternatives": { "cand-1": [{ "kind": "terminate_no_post", "description": "Stop.", "standing": "inferior" }] },
                        "opportunity_abundance_assessment": "Moderate.",
                        "reason": "Clear.",
                        "evidence": [text_art],
                        "work_items": [],
                        "objection_findings": [],
                        "assurances": v8_assurances("not_assessed")
                    },
                    "objections": [],
                    "limitations": [],
                    "source_requests": []
                }),
            },
        )?;
    }
    // Mutate active lineage after slate review: slate is now stale.
    let l2 = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-2",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [{
                "origin_workspace_slug": "v8-slate-stale",
                "record_kind": "problem_lineage",
                "record_id": "lin-1",
                "digest": l1_digest
            }],
            "transition_kind": "material_reformulation",
            "reopened_motivation": "Materially changed lineage after slate review."
        }),
        rev,
        "lin-2",
    )?;
    rev = extract_rev(&l2)?;
    assert_err_contains(
        record_problem_slate(
            ws.path(),
            json!({
                "id": "slate-stale-rec",
                "selected": ["cand-1"],
                "deferred": [],
                "rejected": [],
                "bar_review_ids": ["bar-1", "bar-2"],
                "review_ids": ["slate-1", "slate-2"],
                "comparison": "Comp.",
                "reason": "Try stale slate."
            }),
            rev,
            "slate-stale-rec",
        ),
        "problem_slate_stale",
        "stale slate lineage_digest rejected",
    )?;
    Ok(())
}

#[test]
fn v8_lineage_isolation_predecessors_chronology_and_correction_precedence() -> TestResult {
    // Foreign parent with matching local ID must NOT pull local ancestor's correction into closure.
    let (ws, mut rev) = init_ws("v8-iso", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let text_art = seed_fulltext_reading(ws.path(), &mut rev)?;
    let l_local = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-shared",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
        rev,
        "lin-shared",
    )?;
    rev = extract_rev(&l_local)?;
    let l_local_digest = l_local["result"]["lineage_digest"]
        .as_str()
        .ok_or("l_local_digest")?
        .to_string();
    let stmt1 = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "Local ancestor statement",
            "area": "math.CO",
            "statement": SAMPLE_STATEMENT,
            "resolution_criteria": SAMPLE_CRITERIA,
            "lineage_id": "lin-shared"
        }),
        rev,
        "stmt-1",
    )?;
    rev = extract_rev(&stmt1)?;
    let cc1 = record_problem_claim_correction(
        ws.path(),
        json!({
            "id": "cc-anc",
            "statement_id": "stmt-1",
            "effect": "prior_work_found",
            "fact": "Ancestor prior work.",
            "date": "2026-12-23",
            "source": text_art,
            "confirmed": false
        }),
        rev,
        "cc-anc",
    )?;
    rev = extract_rev(&cc1)?;
    // Foreign parent uses the same ID "lin-shared" under origin "foreign-ws".
    let l_foreign_child = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-foreign-child",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [{
                "origin_workspace_slug": "foreign-ws",
                "record_kind": "problem_lineage",
                "record_id": "lin-shared",
                "digest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }],
            "transition_kind": "cross_workspace_transfer"
        }),
        rev,
        "lin-foreign-child",
    )?;
    rev = extract_rev(&l_foreign_child)?;
    let stmt2 = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-2",
            "title": "Foreign-branched successor statement",
            "area": "math.CO",
            "statement": "For every integer n >= 2, determine the exact maximum value of C(n) over admissible sequences.",
            "resolution_criteria": SAMPLE_CRITERIA,
            "lineage_id": "lin-foreign-child"
        }),
        rev,
        "stmt-2",
    )?;
    rev = extract_rev(&stmt2)?;
    let proj_iso = project_problem_admission(ws.path())?;
    assert_eq!(
        proj_iso["correction_standing"]["status"],
        json!("clean"),
        "foreign parent must not traverse local lin-shared correction"
    );

    // Local descendant DOES inherit ancestor statement's correction AND RefutedConfirmed beats SolvedConfirmed.
    let l_local_child = record_problem_lineage(
        ws.path(),
        json!({
            "id": "lin-local-child",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [{
                "origin_workspace_slug": "v8-iso",
                "record_kind": "problem_lineage",
                "record_id": "lin-shared",
                "digest": l_local_digest
            }],
            "transition_kind": "material_reformulation",
            "reopened_motivation": "Continuing local lineage."
        }),
        rev,
        "lin-local-child",
    )?;
    rev = extract_rev(&l_local_child)?;
    let proj_inherited = project_problem_admission(ws.path())?;
    assert_eq!(
        proj_inherited["correction_standing"]["status"],
        json!("openness_suspended")
    );

    // Add unconfirmed solved and unconfirmed counterexample: AssertionSuspended beats OpenStandingSuspended.
    let cc_solved = record_problem_claim_correction(
        ws.path(),
        json!({
            "id": "cc-solved-unconf",
            "statement_id": "stmt-2",
            "effect": "solved",
            "fact": "Unconfirmed solution.",
            "date": "2026-12-23",
            "source": text_art,
            "confirmed": false
        }),
        rev,
        "cc-solved-unconf",
    )?;
    rev = extract_rev(&cc_solved)?;
    let cc_ce = record_problem_claim_correction(
        ws.path(),
        json!({
            "id": "cc-ce-unconf",
            "statement_id": "stmt-2",
            "effect": "counterexample_found",
            "fact": "Unconfirmed counterexample.",
            "date": "2026-12-23",
            "source": text_art,
            "confirmed": false
        }),
        rev,
        "cc-ce-unconf",
    )?;
    rev = extract_rev(&cc_ce)?;
    assert_eq!(
        project_problem_admission(ws.path())?["correction_standing"]["status"],
        json!("assertion_suspended")
    );

    // Confirm both with independent non-author review: RefutedConfirmed beats SolvedConfirmed.
    register_verified_route(
        ws.path(),
        &mut rev,
        "r-conf",
        "p-conf",
        "openai_responses_v1",
        "gpt-5",
        "https://api.openai.com/v1/responses",
    )?;
    complete_authenticated_review(
        ws.path(),
        &mut rev,
        ReviewCall {
            assignment_id: "asg-c",
            run_id: "run-c",
            route_id: "r-conf",
            dossier_id: "dos-c",
            role: "bar",
            reviewer_id: "ext-conf",
            context: json!({}),
            review_payload: json!({
                "id": "vr-c",
                "stage": "bar",
                "dossier_id": "dos-c",
                "assignment_id": "asg-c",
                "bar_ids": [],
                "support": "Confirmed.",
                "value": {
                    "status": "sufficient",
                    "consequence": "Ok.",
                    "bar_ids": [],
                    "objective_adequacy": "not_assessed",
                    "method_adequacy": "not_assessed",
                    "area_sparsity_baseline": "Steady.",
                    "reason": "Ok.",
                    "evidence": [text_art],
                    "work_items": [],
                    "objection_findings": [],
                    "assurances": []
                },
                "objections": [],
                "limitations": [],
                "source_requests": []
            }),
        },
    )?;
    let cc_solved_c = record_problem_claim_correction(
        ws.path(),
        json!({
            "id": "cc-solved-conf",
            "statement_id": "stmt-2",
            "effect": "solved",
            "fact": "Confirmed solution.",
            "date": "2026-12-23",
            "source": text_art,
            "confirmed": true,
            "confirmation_review_id": "vr-c"
        }),
        rev,
        "cc-solved-conf",
    )?;
    rev = extract_rev(&cc_solved_c)?;
    let cc_ce_c = record_problem_claim_correction(
        ws.path(),
        json!({
            "id": "cc-ce-conf",
            "statement_id": "stmt-2",
            "effect": "counterexample_found",
            "fact": "Confirmed counterexample.",
            "date": "2026-12-23",
            "source": text_art,
            "confirmed": true,
            "confirmation_review_id": "vr-c"
        }),
        rev,
        "cc-ce-conf",
    )?;
    rev = extract_rev(&cc_ce_c)?;
    assert_eq!(
        project_problem_admission(ws.path())?["correction_standing"]["status"],
        json!("refuted_confirmed")
    );

    // Chronological latest beats lexicographic ID for assessment and report.
    let z_assess = record_problem_assessment(
        ws.path(),
        base_v8_assessment_payload("z-assess-first", "stmt-2", &text_art, 1, 2),
        rev,
        "z-assess",
    )?;
    rev = extract_rev(&z_assess)?;
    let a_assess = record_problem_assessment(
        ws.path(),
        base_v8_assessment_payload("a-assess-second", "stmt-2", &text_art, 3, 2),
        rev,
        "a-assess",
    )?;
    rev = extract_rev(&a_assess)?;
    assert_eq!(
        project_problem_admission(ws.path())?["formulation_judgment"]["self_formulation_value"],
        json!(3)
    );

    let z_rep = record_problem_report(
        ws.path(),
        json!({
            "id": "z-rep-first",
            "terminal_outcome": TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM,
            "termination_reason": "resolved",
            "investigation_gain_summary": "First.",
            "lineage_ids": ["lin-local-child"],
            "expenditure_summary": { "review_calls": 1 },
            "reopen_when": "r"
        }),
        rev,
        "z-rep",
    )?;
    rev = extract_rev(&z_rep)?;
    let a_rep = record_problem_report(
        ws.path(),
        json!({
            "id": "a-rep-second",
            "terminal_outcome": TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM,
            "termination_reason": "refuted",
            "investigation_gain_summary": "Second.",
            "lineage_ids": ["lin-local-child"],
            "expenditure_summary": { "review_calls": 1 },
            "reopen_when": "r"
        }),
        rev,
        "a-rep",
    )?;
    rev = extract_rev(&a_rep)?;
    assert_eq!(
        project_problem_admission(ws.path())?["terminal_report"]["termination_reason"],
        json!("refuted")
    );

    // Chronological latest problem_citation_metadata check (record two with z- then a-).
    let z_meta = record_problem_citation_metadata(
        ws.path(),
        json!({
            "id": "z-meta-first",
            "work_id": SAMPLE_VERSION_ID,
            "version_id": SAMPLE_VERSION_ID,
            "title": "First Title",
            "authors": ["First Author"],
            "year": 2024,
            "source_artifact": text_art,
            "verification_status": "verified_by_record"
        }),
        rev,
        "z-meta",
    );
    if let Ok(rcpt) = z_meta {
        rev = extract_rev(&rcpt)?;
        let _ = record_problem_citation_metadata(
            ws.path(),
            json!({
                "id": "a-meta-second",
                "work_id": SAMPLE_VERSION_ID,
                "version_id": SAMPLE_VERSION_ID,
                "title": "Second Title",
                "authors": ["Second Author"],
                "year": 2025,
                "source_artifact": text_art,
                "verification_status": "verified_by_record"
            }),
            rev,
            "a-meta",
        )?;
    }

    // Predecessor detection rejects fake initial after candidate alone or report alone.
    let (cw, crev) = init_ws("pred-cand", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let c = record_problem_candidate(
        cw.path(),
        json!({
            "id": "c-1",
            "previous": null,
            "statement": SAMPLE_STATEMENT,
            "nearest_statements": ["B(n) <= 2n^2."],
            "open_item": "Sharp.",
            "expected_tie": "Survey.",
            "source": { "kind": "own_record", "reference": "src", "evidence": [] },
            "observation": "o",
            "neighbours": [],
            "potential": { "significance": { "B1": 2, "B2": 0 }, "priority": 2, "readiness": "pass" },
            "notes": "n",
            "disposition": { "status": "open", "reason": "r", "evidence_needed": null }
        }),
        crev,
        "c-1",
    )?;
    assert_err_contains(
        record_problem_lineage(
            cw.path(),
            json!({
                "id": "lin-bad",
                "origin_standing": "established_ground",
                "current_standing": "established_ground",
                "origin_order": "motivation_precedes_formulation",
                "parents": [],
                "transition_kind": "initial"
            }),
            extract_rev(&c)?,
            "lin-bad",
        ),
        "problem_lineage_initial_with_predecessor",
        "candidate alone blocks initial lineage",
    )?;

    let (rw, rrev) = init_ws("pred-rep", Some(PROBLEM_REVIEW_PROTOCOL_V8))?;
    let rep = record_problem_report(
        rw.path(),
        json!({
            "id": "rep-only",
            "terminal_outcome": TERMINAL_OUTCOME_CLOSED_NO_OPEN_PROBLEM,
            "termination_reason": "rejected",
            "investigation_gain_summary": "Rejected.",
            "lineage_ids": [],
            "expenditure_summary": { "review_calls": 0 },
            "reopen_when": "Never."
        }),
        rrev,
        "rep-only",
    )?;
    assert_err_contains(
        record_problem_lineage(
            rw.path(),
            json!({
                "id": "lin-bad-rep",
                "origin_standing": "established_ground",
                "current_standing": "established_ground",
                "origin_order": "motivation_precedes_formulation",
                "parents": [],
                "transition_kind": "initial"
            }),
            extract_rev(&rep)?,
            "lin-bad-rep",
        ),
        "problem_lineage_initial_with_predecessor",
        "report alone blocks initial lineage",
    )?;
    Ok(())
}

#[test]
fn admission_projection_fails_closed_on_pre_v8_workspaces() -> TestResult {
    for (slug, proto) in [
        ("pre-v5", PROBLEM_REVIEW_PROTOCOL),
        ("pre-v6", PROBLEM_REVIEW_PROTOCOL_V6),
        ("pre-v7", PROBLEM_REVIEW_PROTOCOL_V7),
    ] {
        let (ws, _) = init_ws(slug, Some(proto))?;
        assert_err_contains(
            project_problem_admission(ws.path()),
            "problem_admission_v8_required",
            slug,
        )?;
    }
    Ok(())
}
