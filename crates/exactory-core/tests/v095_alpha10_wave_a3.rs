use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{LiveQueryRequest, execute_live_source_query};
use exactory_core::derive::{DerivationCounts, DerivationReport, DerivationStepResult};
use exactory_core::error::CoreError;
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::math_search::STANDING_LOCAL_UNATTESTED_REVIEW;
use exactory_core::openness::{
    BETA_VENUE_DEFERRAL_REASON_KIND, BETA_VENUE_DEFERRED_TAG, BETA_VENUE_RECHECK_OBLIGATION,
    assess_openness, export_openness_packet, export_openness_packet_with_options,
    record_problem_openness, validate_openness_minimum,
};
use exactory_core::problem::{
    ADMISSION_ITEMS, NON_ADMISSION_ITEMS, PROBLEM_CHECKS, assess_problem_post_readiness,
    export_problem_bundle_with_kind, init_problem_workspace, preview_problem_value,
    record_form_outcome, record_forming_call, record_problem_assessment, record_problem_attempt,
    record_problem_candidate, record_problem_decision, record_problem_slate,
    record_problem_statement, record_problem_value,
};
use exactory_core::problem_v7::{
    AuxiliaryClaim, ClaimLinkInput, ClassicalContrast, CommunitySize, OriginMode,
    PROBLEM_CHECKS_V7, PROBLEM_REVIEW_PROTOCOL_V7, PublicationMode, RUBRIC_CONTRACTS_V7,
    ScarcityGround, stage_claim_links, validate_auxiliary_claims, validate_classical_contrast,
    validate_community_size, validate_optional_origin_mode, validate_scarcity_ground,
    verify_claim_links_against_github_links,
};
use exactory_core::research::record_literature_search;
use exactory_core::review::{
    EXCLUDED_SOURCES, PROBLEM_REVIEW_PROTOCOL, PROBLEM_REVIEW_PROTOCOL_V6, build_strategy_packet,
    create_review_assignment, record_review_run, record_route_probe, record_value_review,
    register_review_route,
};
use exactory_core::sources::{
    HEXAGON_WORKS_TEXT_FILTER_KEYS, find_scholarly_source, validate_filter_byte_limits,
};
use exactory_core::store::{ArtifactRef, ResearchStore};
use serde_json::{Map, Value, json};
use tempfile::{TempDir, tempdir};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

type TestResult = Result<(), Box<dyn Error>>;

const SAMPLE_STATEMENT: &str = "For every integer n >= 1, determine the exact maximum value of B(n) over admissible sequences.";
const SAMPLE_CRITERIA: &str = "Provide a complete proof establishing the exact maximum value of B(n) for every integer n >= 1, or construct a counterexample.";
const SAMPLE_COMMIT_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const SAMPLE_VERSION_ID: &str = "arxiv:2501.00001v1";
const SAMPLE_READING_ID: &str = "full-reading-1";
const SAMPLE_RENDERED_CONTRAST: &str = "Unlike the naive bound B(n) <= n^2 / 2, which fails at n = 2 on the balanced sequence, this problem asks for the exact maximum of B(n).";
const SLATE_BLINDED_FIELDS: &[&str] = &[
    "notes",
    "disposition",
    "potential",
    "readiness",
    "expected_tie",
    "nearest_statements",
    "source",
];

struct RouteSpec<'a> {
    route_id: &'a str,
    probe_id: &'a str,
    adapter: &'a str,
    model: &'a str,
    endpoint: &'a str,
    retention_control: &'a str,
    include_store_false: bool,
}

struct AssignmentSpec<'a> {
    assignment_id: &'a str,
    run_id: &'a str,
    route_id: &'a str,
    dossier_id: &'a str,
    role: &'a str,
    reviewer_id: &'a str,
    context: Value,
}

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

fn assert_err_contains<T>(res: Result<T, CoreError>, fragment: &str, label: &str) -> TestResult {
    let err = res
        .err()
        .ok_or_else(|| format!("expected error containing '{fragment}' for {label}"))?;
    let message = err.to_string();
    assert!(
        message.contains(fragment),
        "expected error containing '{fragment}' for {label}, got: {message}"
    );
    Ok(())
}

fn has_obligation_code(readiness: &Value, code: &str) -> Result<bool, Box<dyn Error>> {
    let obligations = readiness["obligations"]
        .as_array()
        .ok_or("missing obligations array")?;
    Ok(obligations
        .iter()
        .any(|entry| entry.get("code").and_then(Value::as_str) == Some(code)))
}

fn build_verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire"
    })
}

fn build_openai_route_spec() -> RouteSpec<'static> {
    RouteSpec {
        route_id: "route-openai",
        probe_id: "probe-openai",
        adapter: "openai_responses_v1",
        model: "gpt-6-astra",
        endpoint: "https://api.openai.com/v1/responses",
        retention_control: "sent_store_false",
        include_store_false: true,
    }
}

fn register_verified_route(
    workspace: &Path,
    spec: &RouteSpec<'_>,
    rev: u64,
) -> Result<u64, Box<dyn Error>> {
    let next_rev = extract_rev(&register_review_route(
        workspace,
        json!({
            "id": spec.route_id,
            "adapter": spec.adapter,
            "model": spec.model,
            "endpoint": spec.endpoint,
            "configuration": {}
        }),
        rev,
        &format!("req-route-{}", spec.route_id),
    )?)?;
    let mut request_obj = json!({
        "tools": [],
        "retention_control": spec.retention_control
    });
    if spec.include_store_false
        && let Some(map) = request_obj.as_object_mut()
    {
        map.insert("store".into(), json!(false));
    }
    extract_rev(&record_route_probe(
        workspace,
        json!({
            "id": spec.probe_id,
            "route_id": spec.route_id,
            "status": "completed",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "observed_text": "allow-1 evid-1",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": request_obj,
            "context_evidence": build_verified_context_evidence()
        }),
        next_rev,
        &format!("req-probe-{}", spec.probe_id),
    )?)
}

fn init_workspace(protocol: Option<&str>) -> Result<(TempDir, Value, u64), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut payload = json!({
        "slug": "wave-a3-fixture",
        "area": "math.CO",
        "field": "extremal sequence bounds",
        "authors": ["author-1"]
    });
    if let (Some(proto), Some(map)) = (protocol, payload.as_object_mut()) {
        map.insert("review_protocol".into(), json!(proto));
    }
    let receipt = init_problem_workspace(ws.path(), payload, 0, "req-init")?;
    let rev = extract_rev(&receipt)?;
    Ok((ws, receipt, rev))
}

fn init_workspace_with_openai_route(
    protocol: Option<&str>,
) -> Result<(TempDir, ArtifactRef, u64), Box<dyn Error>> {
    let (ws, _, mut rev) = init_workspace(protocol)?;
    rev = register_verified_route(ws.path(), &build_openai_route_spec(), rev)?;
    let out_ref = ResearchStore::open(ws.path(), false)?
        .build_artifact_store()
        .put_bytes(b"review output fixture", "text/plain")?;
    Ok((ws, out_ref, rev))
}

fn seed_fulltext_reading(workspace: &Path, rev: u64, req_id: &str) -> Result<u64, Box<dyn Error>> {
    let store = ResearchStore::open(workspace, false)?;
    let receipt = store.mutate("test.seed_reading", json!({}), rev, req_id, |tx| {
        tx.put_record(
            "reading",
            SAMPLE_READING_ID,
            json!({
                "id": SAMPLE_READING_ID,
                "version_id": SAMPLE_VERSION_ID,
                "depth": "fulltext",
                "title": "Finite sequence bounds"
            }),
        )?;
        Ok(json!({}))
    })?;
    extract_rev(&receipt)
}

fn record_statement(
    workspace: &Path,
    statement_id: &str,
    candidate_id: Option<&str>,
    authoring_provenance: Option<Value>,
    rev: u64,
) -> Result<u64, Box<dyn Error>> {
    let mut payload = json!({
        "id": statement_id,
        "title": "Sharp extremal sequence bound",
        "area": "math.CO",
        "statement": SAMPLE_STATEMENT,
        "resolution_criteria": SAMPLE_CRITERIA,
        "neighbours": []
    });
    if let Some(map) = payload.as_object_mut() {
        if let Some(cid) = candidate_id {
            map.insert("candidate_id".into(), json!(cid));
        }
        if let Some(prov) = authoring_provenance {
            map.insert("authoring_provenance".into(), prov);
        }
    }
    extract_rev(&record_problem_statement(
        workspace,
        payload,
        rev,
        &format!("req-stmt-{statement_id}"),
    )?)
}

fn put_derivation_report_cas_ref(workspace: &Path) -> Result<Value, Box<dyn Error>> {
    let report = DerivationReport {
        version: 1,
        checked_at: "2026-12-10T00:00:00Z".into(),
        steps: vec![DerivationStepResult {
            label: "balanced_n2".into(),
            status: "verified".into(),
            witness: Some(json!({"n": 2, "value": 4})),
            detail: "Balanced construction matches n^2 at n = 2.".into(),
        }],
        counts: DerivationCounts {
            verified: 1,
            consistent: 0,
            invalid: 0,
            unparseable: 0,
        },
        invalid: 0,
    };
    let bytes = serde_json::to_vec(&report)?;
    let artifact_ref = ResearchStore::open(workspace, false)?
        .build_artifact_store()
        .put_bytes(&bytes, "application/json")?;
    Ok(json!({
        "kind": "cas_artifact",
        "sha256": artifact_ref.sha256,
        "path": artifact_ref.path,
        "size": artifact_ref.size,
        "media_type": artifact_ref.media_type
    }))
}

fn build_reading_evidence() -> Value {
    json!([{
        "kind": "reading",
        "version_id": SAMPLE_VERSION_ID,
        "reading_id": SAMPLE_READING_ID
    }])
}

fn build_base_accounts(refuted_conjectures: Value, replacement: Value) -> Value {
    let reading_ev = build_reading_evidence();
    json!({
        "answer": {
            "id": "answer",
            "status": "none",
            "text": null,
            "evidence_ids": []
        },
        "answer_evidence": [{
            "id": "answer-ev-1",
            "direction": "for",
            "kind": {
                "kind": "structural_heuristic",
                "description": "Small-length enumerations match the quadratic constant."
            },
            "fact": "The cited survey verifies B(n) <= n^2 for tested small lengths.",
            "scope": "Tested finite lengths.",
            "date": "unknown",
            "evidence": reading_ev.clone(),
            "evidence_ids": []
        }],
        "boundaries": [{
            "id": "boundary-constant",
            "fact": "Balanced sequences attain B(n) = n^2 for every n >= 1.",
            "scope": "All lengths n >= 1.",
            "date": "unknown",
            "evidence": reading_ev.clone(),
            "evidence_ids": []
        }],
        "explanatory_use": [{
            "id": "use",
            "fact": "The survey establishes the bound only for its finite constructions.",
            "scope": "Finite constructions only.",
            "date": "unknown",
            "evidence": reading_ev.clone(),
            "evidence_ids": [],
            "answer_argument": null
        }],
        "alternatives": [],
        "strength": [
            {
                "id": "strength-range",
                "head": "range_of_instances",
                "description": "Every admissible sequence of length n >= 1.",
                "alternative_ids": [],
                "no_alternative_reason": "No narrower range neighbour is declared."
            },
            {
                "id": "strength-constants",
                "head": "constants",
                "description": "Exact leading constant 1.",
                "alternative_ids": [],
                "no_alternative_reason": "No weaker constant neighbour is declared."
            },
            {
                "id": "strength-exponents",
                "head": "exponents",
                "description": "Exact exponent 2 on n.",
                "alternative_ids": [],
                "no_alternative_reason": "No other exponent neighbour is declared."
            },
            {
                "id": "strength-exactness",
                "head": "exactness",
                "description": "Exact value for every n without error term.",
                "alternative_ids": [],
                "no_alternative_reason": "No asymptotic neighbour is declared."
            }
        ],
        "relations": [],
        "refuted_conjectures": refuted_conjectures,
        "replacement": replacement,
        "places": [{
            "id": "place-source",
            "fact": "The survey records the general-n maximum of B(n) as an open question.",
            "scope": "All lengths n >= 1.",
            "role": {
                "kind": "stated",
                "description": "Explicit open question in the source."
            },
            "relation_ids": [],
            "date": "unknown",
            "evidence": reading_ev,
            "evidence_ids": []
        }]
    })
}

fn build_v6_problem_value(value_id: &str, statement_id: &str, accounts: Value) -> Value {
    let section_ev = json!([
        {"kind": "account", "id": "place-source"},
        {"kind": "account", "id": "boundary-constant"}
    ]);
    json!({
        "id": value_id,
        "statement_id": statement_id,
        "accounts_version": 2,
        "open_item": "Exact maximum B(n) over all admissible sequences.",
        "tie": "Directly tracks the open question in full-reading-1.",
        "change_at_item": "Fixes the sharp quadratic value across all sequence lengths.",
        "attempt_entry": "Reduction to balanced constructions on small lengths.",
        "why_unasked": "The survey records the question while leaving general n open.",
        "compared_with": "The naive bound B(n) <= n^2 / 2 refuted at n = 2.",
        "accounts": accounts,
        "motivation": [{
            "text": "The cited survey proves the quadratic sequence bound for its finite constructions and asks whether the exact maximum matches for every positive integer length.",
            "evidence": section_ev.clone()
        }],
        "current_state": [{
            "text": "The exact value of B(n) is established only on the finite balanced constructions recorded in the survey, leaving the general bound for arbitrary length unresolved.",
            "evidence": section_ev.clone()
        }],
        "changes_if_resolved": [{
            "text": "A proof determines the exact maximum value of B(n) for every admissible sequence of length at least one, while a disproof produces an explicit counterexample sequence.",
            "evidence": section_ev
        }]
    })
}

fn build_v7_problem_value(
    value_id: &str,
    accounts: Value,
    auxiliary_claims: Value,
    forming_call_ids: Value,
) -> Result<Value, Box<dyn Error>> {
    let mut payload = build_v6_problem_value(value_id, "stmt-1", accounts);
    let map = payload
        .as_object_mut()
        .ok_or("problem value payload must be an object")?;
    map.insert("forming_call_ids".into(), forming_call_ids);
    map.insert(
        "scarcity_ground".into(),
        json!({
            "kind": "sharpens_decisive_threshold",
            "evidence_ids": ["boundary-constant"]
        }),
    );
    map.insert(
        "community_size".into(),
        json!({
            "band": "subfield",
            "basis": "Observed across the extremal-sequence author groups cited in full-reading-1."
        }),
    );
    map.insert(
        "classical_contrast".into(),
        json!({
            "account_id": "boundary-constant",
            "difference_and_instance": "Replaces the naive constant 1/2 with 1; at n = 2, the balanced sequence attains B(2) = 4.",
            "witness_ref": {
                "kind": "reading",
                "reading_id": SAMPLE_READING_ID,
                "version_id": SAMPLE_VERSION_ID,
                "locator": "Proposition 1.2"
            },
            "rendered_sentence": SAMPLE_RENDERED_CONTRAST
        }),
    );
    map.insert("auxiliary_claims".into(), auxiliary_claims);
    Ok(payload)
}

fn build_strong_local_claim(
    claim_id: &str,
    cas_ref: &Value,
    standing: &str,
    performer_independence: &str,
    probe_results: &[&str],
    declared_outcome: &str,
) -> Value {
    let claim_text = "For every integer n >= 2, the balanced sequence attains B(n) = n^2.";
    let checks: Vec<Value> = probe_results
        .iter()
        .enumerate()
        .map(|(idx, result)| {
            json!({
                "probe_kind": "boundary",
                "description": format!("Boundary probe {idx} on balanced sequences."),
                "artifact_ref": cas_ref.clone(),
                "result": result
            })
        })
        .collect();
    json!({
        "id": claim_id,
        "statement": claim_text,
        "strength_class": "strong_local",
        "weakest_sufficient": {
            "statement": claim_text,
            "surplus_justification": null
        },
        "support_ref": {
            "kind": "reading",
            "reading_id": SAMPLE_READING_ID,
            "version_id": SAMPLE_VERSION_ID,
            "locator": "Proposition 1.2"
        },
        "verification_standing": standing,
        "falsification_audit": {
            "reverse_direction_check": "Balanced sequences achieve the lower bound; the matching upper bound remains open.",
            "checks": checks,
            "performer_independence": performer_independence,
            "outcome": declared_outcome
        }
    })
}

fn build_candidate_payload(candidate_id: &str) -> Value {
    json!({
        "id": candidate_id,
        "previous": null,
        "statement": format!("Candidate statement for {candidate_id} on exact values of B(n)."),
        "nearest_statements": ["For every admissible sequence of length n, B(n) <= 2n^2."],
        "open_item": format!("Exact threshold for {candidate_id}."),
        "expected_tie": "Settles the open gap stated in full-reading-1.",
        "source": {
            "kind": "literature",
            "reference": "Open question listed in full-reading-1.",
            "evidence": build_reading_evidence()
        },
        "observation": "Verified on balanced small-length sequences.",
        "neighbours": ["For every admissible sequence of length n, B(n) <= 2n^2."],
        "potential": {
            "significance": {"B1": 2, "B2": 1},
            "priority": 2,
            "readiness": "pass"
        },
        "notes": "Private candidate selection note that must remain blinded.",
        "disposition": {
            "status": "open",
            "reason": "Included in the evaluated candidate slate.",
            "evidence_needed": null
        }
    })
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
            "route_id": spec.route_id,
            "dossier_id": spec.dossier_id,
            "role": spec.role,
            "reviewer_id": spec.reviewer_id,
            "author_id": "author-1",
            "context": spec.context
        }),
        rev,
        &format!("req-{}", spec.assignment_id),
    )?)?;
    extract_rev(&record_review_run(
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
    )?)
}

fn build_bar_review(
    review_id: &str,
    assignment_id: &str,
    area_sparsity_baseline: Option<&str>,
) -> Value {
    let mut value_obj = Map::new();
    value_obj.insert("status".into(), json!("sufficient"));
    value_obj.insert("objective_adequacy".into(), json!("not_assessed"));
    value_obj.insert("method_adequacy".into(), json!("not_assessed"));
    value_obj.insert("assurances".into(), json!([]));
    if let Some(baseline) = area_sparsity_baseline {
        value_obj.insert("area_sparsity_baseline".into(), json!(baseline));
    }
    json!({
        "id": review_id,
        "dossier_id": "stmt-1",
        "assignment_id": assignment_id,
        "stage": "bar",
        "bar_ids": [],
        "support": "Calibrated against the delivered math.CO survey.",
        "value": Value::Object(value_obj),
        "objections": [],
        "limitations": []
    })
}

fn build_slate_review(
    review_id: &str,
    assignment_id: &str,
    bar_ids: &[&str],
    first_question: Value,
) -> Value {
    let assurances: Vec<Value> = PROBLEM_CHECKS_V7
        .iter()
        .map(|check| json!({"check": check, "status": "not_assessed"}))
        .collect();
    json!({
        "id": review_id,
        "dossier_id": "stmt-1",
        "assignment_id": assignment_id,
        "stage": "slate",
        "bar_ids": bar_ids,
        "support": "Evaluated full candidate slate against delivered bars.",
        "value": {
            "status": "sufficient",
            "bar_ids": bar_ids,
            "objective_adequacy": "adequate",
            "method_adequacy": "not_assessed",
            "first_question": first_question,
            "assurances": assurances
        },
        "objections": [],
        "limitations": []
    })
}

fn build_v6_grades() -> Value {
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
        "significance": {"B1": 2, "B2": 1},
        "priority": 2,
        "attempt": "pass",
        "accessibility": "E-F",
        "calibration": "pass"
    })
}

fn build_v7_grades(naturalness: u64) -> Value {
    let mut grades = build_v6_grades();
    if let Some(map) = grades.as_object_mut() {
        map.insert("naturalness".into(), json!(naturalness));
    }
    grades
}

fn build_v7_result_review(
    review_id: &str,
    assignment_id: &str,
    naturalness: u64,
    community_band: &str,
    include_aux_check: bool,
) -> Value {
    let checks: &[&str] = if include_aux_check {
        PROBLEM_CHECKS_V7
    } else {
        PROBLEM_CHECKS
    };
    let assurances: Vec<Value> = checks
        .iter()
        .map(|check| json!({"check": check, "status": "passed"}))
        .collect();
    json!({
        "id": review_id,
        "dossier_id": "stmt-1",
        "assignment_id": assignment_id,
        "stage": "result",
        "support": "Verified statement, openness record, and value account.",
        "grades": build_v7_grades(naturalness),
        "value": {
            "status": "sufficient",
            "objective_adequacy": "adequate",
            "method_adequacy": "adequate",
            "community_size": {
                "band": community_band,
                "basis": "Documented active groups in full-reading-1."
            },
            "assurances": assurances
        },
        "objections": [],
        "limitations": []
    })
}

fn build_v7_assessment_payload(assessment_id: &str, naturalness: u64) -> Value {
    let mut items = Map::new();
    for key in ADMISSION_ITEMS.iter().chain(NON_ADMISSION_ITEMS.iter()) {
        items.insert(
            (*key).to_string(),
            json!({
                "note": "Evidence recorded in full-reading-1 supports this grade.",
                "evidence": build_reading_evidence()
            }),
        );
    }
    json!({
        "id": assessment_id,
        "statement_id": "stmt-1",
        "grades": build_v7_grades(naturalness),
        "items": Value::Object(items),
        "primary": {"ground": "B1", "criterion": "V3"}
    })
}

fn record_search_with_coverage(
    workspace: &Path,
    search_id: &str,
    registry: &str,
    query: &str,
    rev: u64,
) -> Result<Value, Box<dyn Error>> {
    Ok(record_literature_search(
        workspace,
        json!({
            "id": search_id,
            "profile": "openness-profile",
            "purpose": "direct",
            "registry": registry,
            "source": registry,
            "question": query,
            "queries": [query],
            "responses": [{"query": query, "results": []}],
            "coverage": [{"query": query, "kind": "complete", "inspected_count": 0}],
            "captured_at": "2026-12-01T00:00:00Z",
            "found_work_ids": [],
            "verdict": "novel-confirmed",
            "cited_work_ids": [],
            "impact": "No prior settling result identified in this registry.",
            "gaps": [],
            "dispositions": {}
        }),
        rev,
        &format!("req-search-{search_id}"),
    )?)
}

fn build_hexagon_request(
    provider: &str,
    endpoint: &str,
    q: &str,
    base_url: &str,
    search_id: &str,
) -> LiveQueryRequest {
    LiveQueryRequest {
        provider: provider.into(),
        endpoint: endpoint.into(),
        q: Some(q.into()),
        title: None,
        author: None,
        r#abstract: None,
        sponsor: None,
        identifier: None,
        tool: None,
        msc: None,
        limit: Some(10),
        cursor: None,
        search_id: search_id.into(),
        question: "Which Hexagon works cover extremal sequence bounds?".into(),
        base_url_override: Some(base_url.into()),
        pace_ms_override: Some(0),
    }
}

fn build_replacement_entry(
    entry_id: &str,
    refuted_id: Option<&str>,
    form_id: Option<&str>,
) -> Value {
    let mut map = Map::new();
    map.insert("id".into(), json!(entry_id));
    if let Some(rid) = refuted_id {
        map.insert("refuted_id".into(), json!(rid));
    }
    if let Some(fid) = form_id {
        map.insert("form_id".into(), json!(fid));
    }
    map.insert(
        "all_objects".into(),
        json!("Applies to every admissible sequence, including balanced counterexamples."),
    );
    map.insert(
        "no_restored_clause".into(),
        json!("Does not restrict the domain to restore the refuted inequality."),
    );
    map.insert(
        "threshold_ground".into(),
        json!("Matches the sharp balanced construction value B(n) = n^2."),
    );
    map.insert("evidence".into(), build_reading_evidence());
    map.insert("evidence_ids".into(), json!([]));
    Value::Object(map)
}

fn record_bar_pair(
    workspace: &Path,
    route_id: &str,
    out_ref: &ArtifactRef,
    mut rev: u64,
) -> Result<u64, Box<dyn Error>> {
    for (idx, reviewer_id) in [(1, "rev-1"), (2, "rev-2")] {
        let asg_id = format!("asg-bar-{idx}");
        let run_id = format!("run-bar-{idx}");
        let bar_id = format!("bar-{idx}");
        rev = record_completed_assignment(
            workspace,
            AssignmentSpec {
                assignment_id: &asg_id,
                run_id: &run_id,
                route_id,
                dossier_id: "stmt-1",
                role: "bar",
                reviewer_id,
                context: json!({}),
            },
            out_ref,
            rev,
        )?;
        let payload = build_bar_review(
            &bar_id,
            &asg_id,
            Some("Two active math.CO author groups track exact sequence bounds."),
        );
        rev = extract_rev(&record_value_review(
            workspace,
            payload,
            rev,
            &format!("req-{bar_id}"),
        )?)?;
    }
    Ok(rev)
}

fn record_native_openness_run(
    workspace: &Path,
    assignment_id: &str,
    reviewer_id: &str,
    packet_artifact: &Value,
    outcome: &str,
    reason: &str,
    rev: u64,
) -> Result<u64, Box<dyn Error>> {
    let output_bytes = serde_json::to_vec(&json!({
        "schema_version": 3,
        "findings": {
            "openness": {
                "outcome": outcome,
                "reason": reason
            }
        }
    }))?;
    let out_ref = ResearchStore::open(workspace, false)?
        .build_artifact_store()
        .put_bytes(&output_bytes, "application/json")?;
    record_completed_assignment(
        workspace,
        AssignmentSpec {
            assignment_id,
            run_id: &format!("run-{assignment_id}"),
            route_id: "route-openai",
            dossier_id: "stmt-1",
            role: "native_math",
            reviewer_id,
            context: json!({"native_packet": packet_artifact}),
        },
        &out_ref,
        rev,
    )
}

fn put_typed_claim_approval_output(
    workspace: &Path,
    claims: &[(&str, &str, Value)],
) -> Result<ArtifactRef, Box<dyn Error>> {
    let entries: Vec<Value> = claims
        .iter()
        .map(|(cid, stmt, support_ref)| {
            json!({
                "claim_id": cid,
                "decision": "approve",
                "statement": stmt,
                "support_ref": support_ref,
                "blocking_objections": []
            })
        })
        .collect();
    let bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "blocking_objections": [],
        "claims": entries
    }))?;
    Ok(ResearchStore::open(workspace, false)?
        .build_artifact_store()
        .put_bytes(&bytes, "application/json")?)
}

fn default_google_authoring_provenance() -> Value {
    json!([{
        "model_family": "google",
        "serving_provider": "google",
        "model": "gemini-3.5-pro",
        "adapter": "google_gemini_v1"
    }])
}

#[test]
fn v7_strong_local_requires_weakest_sufficient_and_consistent_falsification_audit() -> TestResult {
    let (ws, out_ref, mut rev) =
        init_workspace_with_openai_route(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = record_statement(
        root,
        "stmt-1",
        None,
        Some(default_google_authoring_provenance()),
        rev,
    )?;
    let reading_support = json!({
        "kind": "reading",
        "reading_id": SAMPLE_READING_ID,
        "version_id": SAMPLE_VERSION_ID,
        "locator": "Proposition 1.2"
    });
    let strong_stmt = "For every integer n >= 2, the balanced sequence attains B(n) = n^2.";
    let claim_review_ref = put_typed_claim_approval_output(
        root,
        &[
            ("aux-mismatch", strong_stmt, reading_support.clone()),
            ("aux-surplus", strong_stmt, reading_support.clone()),
            ("pv-inconclusive", strong_stmt, reading_support.clone()),
            ("pv-refuted", strong_stmt, reading_support.clone()),
            ("aux-survived", strong_stmt, reading_support),
        ],
    )?;
    rev = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-aux-reading",
            run_id: "run-aux-reading",
            route_id: "route-openai",
            dossier_id: "stmt-1",
            role: "result",
            reviewer_id: "rev-aux-reading",
            context: json!({"reading_id": SAMPLE_READING_ID}),
        },
        &claim_review_ref,
        rev,
    )?;
    let cas_ref = put_derivation_report_cas_ref(root)?;
    let empty_accounts = build_base_accounts(json!([]), json!([]));

    let mismatched_claim = build_strong_local_claim(
        "aux-mismatch",
        &cas_ref,
        "cross_family_attested",
        "independent_route",
        &["survived", "refuted"],
        "survived",
    );
    let mismatch_value = build_v7_problem_value(
        "pv-mismatch",
        empty_accounts.clone(),
        json!([mismatched_claim]),
        json!([]),
    )?;
    assert_err_contains(
        record_problem_value(root, mismatch_value, rev, "req-pv-mismatch"),
        "falsification_audit_outcome_mismatch",
        "contradictory audit outcome",
    )?;

    let mut surplus_claim = build_strong_local_claim(
        "aux-surplus",
        &cas_ref,
        "cross_family_attested",
        "independent_route",
        &["survived"],
        "survived",
    );
    surplus_claim["weakest_sufficient"]["statement"] =
        json!("For every integer n >= 2, there exists an admissible sequence with B(n) >= n^2.");
    let surplus_missing = build_v7_problem_value(
        "pv-surplus-missing",
        empty_accounts.clone(),
        json!([surplus_claim.clone()]),
        json!([]),
    )?;
    assert_err_contains(
        record_problem_value(root, surplus_missing, rev, "req-pv-surplus-missing"),
        "surplus_justification",
        "weakest_sufficient differing without surplus_justification",
    )?;
    surplus_claim["weakest_sufficient"]["surplus_justification"] =
        json!("Exact equality fixes the sharpness constant 1 in classical_contrast.");
    let surplus_ok = build_v7_problem_value(
        "pv-surplus-ok",
        empty_accounts.clone(),
        json!([surplus_claim]),
        json!([]),
    )?;
    assert_eq!(
        preview_problem_value(root, &surplus_ok)?["valid"],
        json!(true)
    );

    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let att_dir = root.join("alpha10-att");
    let step_dir = att_dir.join("main/deterministic/step-lean");
    fs::create_dir_all(att_dir.join(".search"))?;
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"step_check\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n",
    )?;
    fs::write(
        step_dir.join("Main.lean"),
        "theorem verified_prop : ∀ n : Nat, n ≥ 2 → n * n ≥ n * n := by\n  intro n _\n  exact Nat.le_refl (n * n)\n",
    )?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main\n#print axioms verified_prop\n",
    )?;
    let alpha10_ft = json!({
        "outcome": "proof",
        "module": "Main",
        "declaration": "verified_prop",
        "proposition": "∀ n : Nat, n ≥ 2 → n * n ≥ n * n",
        "claim_statement": "∀ n : Nat, n ≥ 2 → n * n ≥ n * n",
        "assumption_ids": []
    });
    fs::write(
        step_dir.join(exactory_core::math_search::LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&alpha10_ft)?,
    )?;
    let att_owned = att_dir.clone();
    let vdir_owned = verifier_dir.clone();
    let run_res: Result<(), String> = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(
            exactory_core::math_search::verify_attack_step_in_verifier_dir(
                &att_owned,
                "main",
                "step-lean",
                exactory_core::math_search::StepVerifyKind::Lean,
                Some(&vdir_owned),
            ),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
    .join()
    .map_err(|_| "verifier thread panicked".to_string())?;
    run_res.map_err(std::io::Error::other)?;
    let att_canon_root = fs::canonicalize(&att_dir)?.to_string_lossy().into_owned();
    let att_res_bytes = fs::read(step_dir.join("result.json"))?;
    let att_res_sha = exactory_core::fs_atomic::compute_sha256_hex(&att_res_bytes);
    let att_res_doc: Value = serde_json::from_slice(&att_res_bytes)?;
    let att_rcpt = att_res_doc["receipt_sha256"]
        .as_str()
        .ok_or("receipt_sha256")?
        .to_string();
    let att_ax = att_res_doc["axiom_check_status"]
        .as_str()
        .ok_or("axiom_check_status")?
        .to_string();
    let mut att_step_rec: Value = serde_json::from_slice(&fs::read(
        att_dir
            .join(".search/verified-steps")
            .join(format!("{att_rcpt}.json")),
    )?)?;
    if let Some(obj) = att_step_rec.as_object_mut() {
        obj.insert("attack_root".into(), json!(att_canon_root));
        obj.insert("objective_id".into(), json!("obj-alpha10"));
    }

    let store = ResearchStore::open(root, false)?;
    let artifacts_a3 = store.build_artifact_store();
    let att_claim_obj_pre = json!({
        "statement": "∀ n : Nat, n ≥ 2 → n * n ≥ n * n",
        "quantifiers": [],
        "assumption_ids": [],
        "proof_policy": "lean-kernel",
        "scope": {"kind": "named", "name": "alpha10_lean"}
    });
    let att_contract_pre = json!({
        "root_obligation": "obligation-000001",
        "proof_policy": "lean-kernel",
        "original_claim": att_claim_obj_pre
    });
    let att_contract_dig = exactory_core::store::compute_canonical_digest(&att_contract_pre)?;
    let att_claim_id_pre = exactory_core::math_search::compute_claim_identity(&att_claim_obj_pre)?;
    let att_cand_pre = json!({
        "outcome": "proof",
        "claim_identity": att_claim_id_pre,
        "classification": "analytical",
        "standard": "lean-kernel",
        "dependency_ids": [],
        "formal_target": att_res_doc["formal_target"]
    });
    let att_cdig_pre = exactory_core::store::compute_canonical_digest(&att_cand_pre)?;
    let att_pkt_obj = json!({
        "id": "checkpoint-attested",
        "obligation_id": "obligation-000001",
        "kind": "proof",
        "claim": att_claim_obj_pre,
        "result_candidate": att_cand_pre
    });
    let att_ck_sha_pre = exactory_core::store::compute_canonical_digest(&att_pkt_obj)?;
    let att_out_doc = json!({
        "decision": "approve",
        "objective_id": "obj-alpha10",
        "contract_digest": att_contract_dig,
        "target_id": "checkpoint-attested",
        "packet_sha256": att_ck_sha_pre,
        "checkpoint_sha256": att_ck_sha_pre,
        "reviewer_id": "rev-alpha10",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let att_out_ref = artifacts_a3.put_bytes(
        exactory_core::store::encode_canonical_json(&att_out_doc)?.as_bytes(),
        "application/json",
    )?;
    rev = extract_rev(&exactory_core::review::register_review_route(
        root,
        json!({
            "id": "route-openai-a3",
            "adapter": "openai_responses_v1",
            "model": "gpt-6.3-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "req-route-a3",
    )?)?;
    rev = extract_rev(&exactory_core::review::set_review_budget(
        root,
        Some(32),
        "alpha10 budget",
        rev,
        "req-bud-a3",
    )?)?;
    rev = extract_rev(&exactory_core::review::record_route_probe(
        root,
        json!({
            "id": "probe-openai-a3",
            "route_id": "route-openai-a3",
            "status": "completed",
            "allowed_control": "allow-a3",
            "evidence_control": "evid-a3",
            "observed_text": "allow-a3 evid-a3",
            "excluded_sources_checked": exactory_core::review::EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": {
                "input_verified": true,
                "context_provenance": "harness_constructed_http_wire",
                "excluded_sources": exactory_core::review::EXCLUDED_SOURCES,
                "tool_calls_count": 0,
                "compaction_detected": false,
                "canary_clean": true,
                "email_leak_clean": true,
                "isolation_assurance_tier": "harness_constructed_http_wire"
            }
        }),
        rev,
        "req-probe-a3",
    )?)?;
    rev = extract_rev(&exactory_core::review::create_review_assignment(
        root,
        json!({
            "id": "asg-alpha10",
            "dossier_id": "checkpoint-attested",
            "role": "result",
            "route_id": "route-openai-a3",
            "reviewer_id": "rev-alpha10",
            "author_id": "author-1",
            "context": {
                "objective_id": "obj-alpha10",
                "contract_digest": att_contract_dig,
                "target_id": "checkpoint-attested",
                "packet_sha256": att_ck_sha_pre,
                "checkpoint_sha256": att_ck_sha_pre,
                "native_packet": att_pkt_obj
            }
        }),
        rev,
        "req-asg-a3",
    )?)?;
    rev = extract_rev(&exactory_core::review::record_review_run(
        root,
        json!({
            "id": "run-alpha10",
            "assignment_id": "asg-alpha10",
            "route_id": "route-openai-a3",
            "status": "completed",
            "output": att_out_ref,
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": {
                "input_verified": true,
                "context_provenance": "harness_constructed_http_wire",
                "excluded_sources": exactory_core::review::EXCLUDED_SOURCES,
                "tool_calls_count": 0,
                "compaction_detected": false,
                "canary_clean": true,
                "email_leak_clean": true,
                "isolation_assurance_tier": "harness_constructed_http_wire"
            }
        }),
        rev,
        "req-run-a3",
    )?)?;
    rev = extract_rev(&store.mutate(
        "test.seed_native_attempts",
        json!({}),
        rev,
        "req-seed-native",
        |tx| {
            let na_unatt_doc = json!({
                "id": "na-unattested",
                "attack_root": "/tmp/alpha10-unattested",
                "objective_id": "obj-unattested",
                "standing": STANDING_LOCAL_UNATTESTED_REVIEW,
                "acceptances": [{
                    "id": "acc-unattested",
                    "status": "accepted",
                    "standard": "lean-kernel",
                    "outcome": "proof",
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "independence_standing": "cross_family_attested",
                    "axiom_check_status": "passed_zero_axioms"
                }]
            });
            let na_unatt_dig = exactory_core::store::compute_canonical_digest(&na_unatt_doc)?;
            let na_unatt_cur_key = exactory_core::store::compute_canonical_digest(&json!({
                "attack_root": "/tmp/alpha10-unattested",
                "objective_id": "obj-unattested"
            }))?;
            tx.put_record("native_attempt", &na_unatt_dig, na_unatt_doc)?;
            tx.put_record(
                "native_attempt_current",
                &na_unatt_cur_key,
                json!({
                    "attack_root": "/tmp/alpha10-unattested",
                    "objective_id": "obj-unattested",
                    "native_attempt_digest": na_unatt_dig,
                    "summary_policy_version": 2
                }),
            )?;
            let na_dis_doc = json!({
                "id": "na-disallowed-axiom",
                "attack_root": "/tmp/alpha10-disallowed",
                "objective_id": "obj-disallowed",
                "acceptances": [{
                    "id": "acc-disallowed",
                    "status": "accepted",
                    "standard": "lean-kernel",
                    "outcome": "proof",
                    "isolation_assurance_tier": "harness_constructed_http_wire",
                    "independence_standing": "cross_family_attested",
                    "axiom_check_status": "disallowed_axiom"
                }]
            });
            let na_dis_dig = exactory_core::store::compute_canonical_digest(&na_dis_doc)?;
            let na_dis_cur_key = exactory_core::store::compute_canonical_digest(&json!({
                "attack_root": "/tmp/alpha10-disallowed",
                "objective_id": "obj-disallowed"
            }))?;
            tx.put_record("native_attempt", &na_dis_dig, na_dis_doc)?;
            tx.put_record(
                "native_attempt_current",
                &na_dis_cur_key,
                json!({
                    "attack_root": "/tmp/alpha10-disallowed",
                    "objective_id": "obj-disallowed",
                    "native_attempt_digest": na_dis_dig,
                    "summary_policy_version": 2
                }),
            )?;
            let sv_key = exactory_core::store::compute_canonical_digest(&json!({
                "attack_root": att_canon_root,
                "objective_id": "obj-alpha10",
                "receipt_sha256": att_rcpt
            }))?;
            tx.put_record("native_step_verification", &sv_key, att_step_rec.clone())?;
            let att_acc = json!({
                "id": "acc-attested",
                "obligation_id": "obligation-000001",
                "checkpoint_id": "checkpoint-attested",
                "status": "accepted",
                "standard": "lean-kernel",
                "classification": "analytical",
                "outcome": "proof",
                "witness_eligible": true,
                "dependency_ids": [],
                "claim": att_claim_obj_pre,
                "claim_identity": att_claim_id_pre,
                "checkpoint_sha256": att_ck_sha_pre,
                "result_candidate_digest": att_cdig_pre,
                "review_assignment_id": "asg-alpha10",
                "acceptance_policy_version": 2,
                "attestation_invocation_id": "run-alpha10",
                "attestation_output_digest": att_out_ref.sha256,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "independence_standing": "cross_family_attested",
                "axiom_check_status": att_ax,
                "formal_target": att_res_doc["formal_target"],
                "formal_semantics": att_res_doc["formal_semantics"],
                "verified_step_evidence": {
                    "schema_version": 1,
                    "entries": [{
                        "step": "step-lean",
                        "kind": "lean",
                        "status": "pass",
                        "exit_code": 0,
                        "result_sha256": att_res_sha,
                        "receipt_sha256": att_rcpt,
                        "axiom_check_status": att_ax
                    }]
                }
            });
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
                if let Some(val) = att_acc.get(key)
                    && !val.is_null()
                {
                    deliv_proj.insert(key.to_string(), val.clone());
                }
            }
            let att_deliv_dig =
                exactory_core::store::compute_canonical_digest(&Value::Object(deliv_proj))?;
            let att_link_key = exactory_core::store::compute_canonical_digest(&json!({
                "attack_root": att_canon_root,
                "objective_id": "obj-alpha10",
                "acceptance_id": "acc-attested"
            }))?;
            tx.put_record(
                "native_acceptance_review",
                &att_link_key,
                json!({
                    "attack_root": att_canon_root,
                    "objective_id": "obj-alpha10",
                    "acceptance_id": "acc-attested",
                    "checkpoint_id": "checkpoint-attested",
                    "delivered_acceptance_digest": att_deliv_dig,
                    "review": {
                        "assignment_id": "asg-alpha10",
                        "invocation_id": "run-alpha10",
                        "output_digest": att_out_ref.sha256,
                        "reviewer_id": "rev-alpha10",
                        "checkpoint_sha256": att_ck_sha_pre,
                        "contract_digest": att_contract_dig,
                        "strict_envelope": true,
                        "acceptance_policy_version": 2,
                        "summary_policy_version": 2
                    }
                }),
            )?;
            let na_attested_doc = json!({
                "id": "na-attested",
                "schema_version": 1,
                "summary_policy_version": 2,
                "attack_root": att_canon_root,
                "objective_id": "obj-alpha10",
                "contract": att_contract_pre,
                "state": {
                    "proof_status": "proved",
                    "execution_status": "resolved",
                    "witness_mode": "strict_v2",
                    "root_resolution_eligible": true,
                    "root_resolution_outcome": "proof",
                    "root_witness_kind": "direct_proof",
                    "root_witness_acceptance_ids": ["acc-attested"],
                    "root_witness_route_ids": []
                },
                "obligations": [{
                    "id": "obligation-000001",
                    "status": "accepted",
                    "proof_policy": "lean-kernel",
                    "claim": att_claim_obj_pre
                }],
                "routes": [],
                "checkpoints": [{
                    "id": "checkpoint-attested",
                    "obligation_id": "obligation-000001",
                    "kind": "proof",
                    "claim": att_claim_obj_pre,
                    "claim_identity": att_claim_id_pre,
                    "checkpoint_sha256": att_ck_sha_pre,
                    "result_candidate": att_cand_pre,
                    "result_candidate_digest": att_cdig_pre
                }],
                "acceptances": [att_acc]
            });
            let na_attested_dig = exactory_core::store::compute_canonical_digest(&na_attested_doc)?;
            let na_attested_cur_key = exactory_core::store::compute_canonical_digest(&json!({
                "attack_root": att_canon_root,
                "objective_id": "obj-alpha10"
            }))?;
            tx.put_record("native_attempt", &na_attested_dig, na_attested_doc)?;
            tx.put_record(
                "native_attempt_current",
                &na_attested_cur_key,
                json!({
                    "attack_root": att_canon_root,
                    "objective_id": "obj-alpha10",
                    "native_attempt_digest": na_attested_dig,
                    "summary_policy_version": 2
                }),
            )?;
            Ok(json!({"na_attested_dig": na_attested_dig}))
        },
    )?)?;
    let snap_a3_na = store.load_snapshot()?;
    let find_na_key = |id_val: &str| -> Result<String, Box<dyn std::error::Error>> {
        snap_a3_na
            .list_kind("native_attempt")
            .into_iter()
            .find(|(_, v)| v.get("id").and_then(Value::as_str) == Some(id_val))
            .map(|(k, _)| k)
            .ok_or_else(|| format!("missing native_attempt '{id_val}'").into())
    };
    let na_unatt_dig = find_na_key("na-unattested")?;
    let na_dis_dig = find_na_key("na-disallowed-axiom")?;
    let na_attested_dig = find_na_key("na-attested")?;
    for (native_id, expected_err) in [
        (na_unatt_dig.as_str(), Some("disallowed standing")),
        (na_dis_dig.as_str(), Some("disallowed axiom_check_status")),
        (na_attested_dig.as_str(), None),
    ] {
        let formal_claim = json!({
            "id": format!("aux-{native_id}"),
            "statement": "∀ n : Nat, n ≥ 2 → n * n ≥ n * n",
            "strength_class": "strong_local",
            "weakest_sufficient": {
                "statement": "∀ n : Nat, n ≥ 2 → n * n ≥ n * n",
                "surplus_justification": null
            },
            "support_ref": {"kind": "result", "id": native_id},
            "verification_standing": "formally_checked",
            "falsification_audit": null
        });
        let value_payload = build_v7_problem_value(
            &format!("pv-{native_id}"),
            empty_accounts.clone(),
            json!([formal_claim]),
            json!([]),
        )?;
        let res = exactory_core::problem::preview_problem_value_in_verifier_dir(
            root,
            &value_payload,
            Some(&verifier_dir),
        );
        if let Some(fragment) = expected_err {
            assert_err_contains(res, fragment, native_id)?;
        } else {
            assert_eq!(res?["valid"], json!(true));
        }
    }

    let session_claim = build_strong_local_claim(
        "aux-session",
        &cas_ref,
        "unrefereed_session_only",
        "session_only",
        &["survived"],
        "survived",
    );
    let session_value = build_v7_problem_value(
        "pv-session",
        empty_accounts.clone(),
        json!([session_claim]),
        json!([]),
    )?;
    rev = extract_rev(&record_problem_value(
        root,
        session_value,
        rev,
        "req-pv-session",
    )?)?;
    let session_readiness = assess_problem_post_readiness(root)?;
    assert!(has_obligation_code(
        &session_readiness,
        "problem_auxiliary_claim_session_only"
    )?);
    assert!(!has_obligation_code(
        &session_readiness,
        "problem_auxiliary_claim_audit_unsurvived"
    )?);
    assert_eq!(
        session_readiness["auxiliary_claim_standing"],
        json!("unrefereed_session_only")
    );
    let override_export = export_problem_bundle_with_kind(root, None, "problem-override")?;
    assert_eq!(override_export["manifest"]["gate"], json!("bypassed"));
    assert_eq!(
        override_export["manifest"]["auxiliary_claim_standing"],
        json!("unrefereed_session_only")
    );

    for (value_id, probes, outcome) in [
        (
            "pv-inconclusive",
            &["survived", "inconclusive"][..],
            "inconclusive",
        ),
        ("pv-refuted", &["survived", "refuted"][..], "refuted"),
    ] {
        let claim = build_strong_local_claim(
            value_id,
            &cas_ref,
            "cross_family_attested",
            "independent_route",
            probes,
            outcome,
        );
        let payload =
            build_v7_problem_value(value_id, empty_accounts.clone(), json!([claim]), json!([]))?;
        rev = extract_rev(&record_problem_value(
            root,
            payload,
            rev,
            &format!("req-{value_id}"),
        )?)?;
        let readiness = assess_problem_post_readiness(root)?;
        assert!(has_obligation_code(
            &readiness,
            "problem_auxiliary_claim_audit_unsurvived"
        )?);
        assert!(!has_obligation_code(
            &readiness,
            "problem_auxiliary_claim_session_only"
        )?);
    }

    let survived_claim = build_strong_local_claim(
        "aux-survived",
        &cas_ref,
        "cross_family_attested",
        "independent_route",
        &["survived"],
        "survived",
    );
    let survived_value = build_v7_problem_value(
        "pv-survived",
        empty_accounts,
        json!([survived_claim]),
        json!([]),
    )?;
    rev = extract_rev(&record_problem_value(
        root,
        survived_value,
        rev,
        "req-pv-survived",
    )?)?;
    for (prefix, include_aux) in [("no-aux", false), ("with-aux", true)] {
        for (idx, reviewer_id) in [(1, "rev-1"), (2, "rev-2")] {
            let asg_id = format!("asg-{prefix}-{idx}");
            let review_id = format!("vr-{prefix}-{idx}");
            rev = record_completed_assignment(
                root,
                AssignmentSpec {
                    assignment_id: &asg_id,
                    run_id: &format!("run-{prefix}-{idx}"),
                    route_id: "route-openai",
                    dossier_id: "stmt-1",
                    role: "result",
                    reviewer_id,
                    context: json!({}),
                },
                &out_ref,
                rev,
            )?;
            let review = build_v7_result_review(&review_id, &asg_id, 2, "subfield", include_aux);
            rev = extract_rev(&record_value_review(
                root,
                review,
                rev,
                &format!("req-{review_id}"),
            )?)?;
        }
        let readiness = assess_problem_post_readiness(root)?;
        assert_eq!(
            has_obligation_code(&readiness, "problem_checks_incomplete")?,
            !include_aux
        );
        assert!(!has_obligation_code(
            &readiness,
            "problem_auxiliary_claim_audit_unsurvived"
        )?);
        assert!(!has_obligation_code(
            &readiness,
            "problem_auxiliary_claim_session_only"
        )?);
    }
    Ok(())
}

#[tokio::test]
async fn v7_stage_claim_links_writes_default_sidecar_with_null_downgraded_and_sha256() -> TestResult
{
    let (ws, _out_ref, mut rev) =
        init_workspace_with_openai_route(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = record_statement(
        root,
        "stmt-1",
        None,
        Some(default_google_authoring_provenance()),
        rev,
    )?;
    let reading_support = json!({
        "kind": "reading",
        "reading_id": SAMPLE_READING_ID,
        "version_id": SAMPLE_VERSION_ID,
        "locator": "Proposition 1.2"
    });
    let strong_stmt = "For every integer n >= 2, the balanced sequence attains B(n) = n^2.";
    let claim_review_ref = put_typed_claim_approval_output(
        root,
        &[
            ("c-omit", strong_stmt, reading_support.clone()),
            ("c-down", strong_stmt, reading_support.clone()),
            ("c-gh", strong_stmt, reading_support),
        ],
    )?;
    rev = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-links-reading",
            run_id: "run-links-reading",
            route_id: "route-openai",
            dossier_id: "stmt-1",
            role: "result",
            reviewer_id: "rev-links-reading",
            context: json!({"reading_id": SAMPLE_READING_ID}),
        },
        &claim_review_ref,
        rev,
    )?;
    let cas_ref = put_derivation_report_cas_ref(root)?;
    let claims = json!([
        build_strong_local_claim(
            "c-omit",
            &cas_ref,
            "cross_family_attested",
            "independent_route",
            &["survived"],
            "survived"
        ),
        build_strong_local_claim(
            "c-down",
            &cas_ref,
            "cross_family_attested",
            "independent_route",
            &["survived"],
            "survived"
        ),
        build_strong_local_claim(
            "c-gh",
            &cas_ref,
            "cross_family_attested",
            "independent_route",
            &["survived"],
            "survived"
        )
    ]);
    let pv = build_v7_problem_value(
        "pv-links",
        build_base_accounts(json!([]), json!([])),
        claims,
        json!([]),
    )?;
    let _ = record_problem_value(root, pv, rev, "req-pv-links")?;
    let exported = export_problem_bundle_with_kind(root, None, "problem-override")?;
    let export_dir = Path::new(
        exported["destination"]
            .as_str()
            .ok_or("missing export destination")?,
    );
    let sidecar_path = export_dir.join("public-claim-links.json");
    assert!(!sidecar_path.exists());

    let fixture_dir = tempdir()?;
    let proof_bytes = b"theorem aux_lemma : True := trivial\n";
    let proof_path = fixture_dir.path().join("aux_lemma.lean");
    fs::write(&proof_path, proof_bytes)?;
    let pinned_url = format!(
        "https://github.com/example-org/proof-repo/blob/{SAMPLE_COMMIT_SHA}/proofs/aux_lemma.lean"
    );
    let links_path = fixture_dir.path().join("links-input.json");
    fs::write(
        &links_path,
        serde_json::to_vec(&json!([
            {"claim_id": "c-omit", "publication_mode": "omitted"},
            {
                "claim_id": "c-down",
                "publication_mode": "downgraded_unproved",
                "public_locator": null,
                "local_path": null
            },
            {
                "claim_id": "c-gh",
                "publication_mode": "linked_github",
                "public_locator": pinned_url,
                "local_path": proof_path
            }
        ]))?,
    )?;

    let raw_path = format!("/example-org/proof-repo/{SAMPLE_COMMIT_SHA}/proofs/aux_lemma.lean");
    let matching_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(raw_path.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(proof_bytes.to_vec()))
        .mount(&matching_server)
        .await;
    let matching_uri = matching_server.uri();
    let summary = stage_claim_links(
        export_dir,
        &links_path,
        None,
        true,
        Some(matching_uri.as_str()),
    )
    .await?;
    assert_eq!(summary["count"], json!(3));
    assert!(sidecar_path.is_file());

    let staged: Value = serde_json::from_slice(&fs::read(&sidecar_path)?)?;
    assert_eq!(staged[0]["claim_id"], json!("c-omit"));
    assert_eq!(staged[0]["public_locator"], Value::Null);
    assert_eq!(staged[0]["sha256"], Value::Null);
    assert_eq!(staged[1]["claim_id"], json!("c-down"));
    assert_eq!(staged[1]["public_locator"], Value::Null);
    assert_eq!(staged[1]["sha256"], Value::Null);
    assert_eq!(staged[2]["claim_id"], json!("c-gh"));
    assert_eq!(staged[2]["public_locator"], json!(pinned_url));
    assert_eq!(staged[2]["sha256"], json!(compute_sha256_hex(proof_bytes)));

    let mismatch_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(raw_path.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"modified proof\n".to_vec()))
        .mount(&mismatch_server)
        .await;
    let mismatch_uri = mismatch_server.uri();
    assert_err_contains(
        stage_claim_links(
            export_dir,
            &links_path,
            None,
            true,
            Some(mismatch_uri.as_str()),
        )
        .await,
        "claim_link_remote_mismatch",
        "mismatched remote raw bytes",
    )?;
    Ok(())
}

#[test]
fn post_problem_claim_links_checks_matching_pinned_github_link() -> TestResult {
    let dir = tempdir()?;
    let pinned_url = format!(
        "https://github.com/example-org/proof-repo/blob/{SAMPLE_COMMIT_SHA}/proofs/aux_lemma.lean"
    );
    let unpinned_url = "https://github.com/example-org/proof-repo/blob/main/proofs/aux_lemma.lean";
    let digest_hex = "a".repeat(64);
    let staged_path = dir.path().join("public-claim-links.json");
    fs::write(
        &staged_path,
        serde_json::to_vec(&json!([
            {
                "claim_id": "c-gh",
                "publication_mode": "linked_github",
                "public_locator": pinned_url,
                "sha256": digest_hex
            },
            {
                "claim_id": "c-omit",
                "publication_mode": "omitted",
                "public_locator": null,
                "sha256": null
            }
        ]))?,
    )?;

    let verified_count =
        verify_claim_links_against_github_links(&staged_path, &[json!({"url": pinned_url})])?;
    assert_eq!(verified_count, 2);

    assert_err_contains(
        verify_claim_links_against_github_links(&staged_path, &[]),
        "missing from github_links",
        "missing github link",
    )?;
    assert_err_contains(
        verify_claim_links_against_github_links(&staged_path, &[json!({"url": unpinned_url})]),
        "missing from github_links",
        "unpinned github link against pinned sidecar",
    )?;

    let unpinned_staged_path = dir.path().join("unpinned-claim-links.json");
    fs::write(
        &unpinned_staged_path,
        serde_json::to_vec(&json!([{
            "claim_id": "c-gh",
            "publication_mode": "linked_github",
            "public_locator": unpinned_url,
            "sha256": digest_hex
        }]))?,
    )?;
    assert!(
        verify_claim_links_against_github_links(
            &unpinned_staged_path,
            &[json!({"url": unpinned_url})]
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn v5_and_v6_workspaces_replay_and_evaluate_unchanged() -> TestResult {
    let (_default_ws, default_rcpt, _) = init_workspace(None)?;
    assert_eq!(
        default_rcpt["result"]["review_protocol"],
        json!(exactory_core::problem::PROBLEM_REVIEW_PROTOCOL_V8)
    );

    let (v5_ws, v5_rcpt, v5_rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL))?;
    assert_eq!(
        v5_rcpt["result"]["review_protocol"],
        json!("exactory-problem-review-v5")
    );
    let _ = record_statement(v5_ws.path(), "stmt-1", None, None, v5_rev)?;
    let v5_readiness = assess_problem_post_readiness(v5_ws.path())?;
    assert!(!has_obligation_code(
        &v5_readiness,
        "problem_auxiliary_claim_audit_unsurvived"
    )?);
    assert!(!has_obligation_code(
        &v5_readiness,
        "problem_auxiliary_claim_session_only"
    )?);

    let (v6_ws, v6_rcpt, mut v6_rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL_V6))?;
    let v6_root = v6_ws.path();
    assert_eq!(
        v6_rcpt["result"]["review_protocol"],
        json!("exactory-problem-review-v6")
    );
    v6_rev = register_verified_route(v6_root, &build_openai_route_spec(), v6_rev)?;
    let out_ref = ResearchStore::open(v6_root, false)?
        .build_artifact_store()
        .put_bytes(b"v6 review fixture", "text/plain")?;
    v6_rev = record_statement(v6_root, "stmt-1", None, None, v6_rev)?;
    let v6_value =
        build_v6_problem_value("pv-v6", "stmt-1", build_base_accounts(json!([]), json!([])));
    v6_rev = extract_rev(&record_problem_value(
        v6_root,
        v6_value,
        v6_rev,
        "req-pv-v6",
    )?)?;

    let v6_assurances: Vec<Value> = PROBLEM_CHECKS
        .iter()
        .map(|check| json!({"check": check, "status": "passed"}))
        .collect();
    for (idx, reviewer_id) in [(1, "rev-1"), (2, "rev-2")] {
        let asg_id = format!("asg-v6-{idx}");
        let rev_id = format!("vr-v6-{idx}");
        v6_rev = record_completed_assignment(
            v6_root,
            AssignmentSpec {
                assignment_id: &asg_id,
                run_id: &format!("run-v6-{idx}"),
                route_id: "route-openai",
                dossier_id: "stmt-1",
                role: "result",
                reviewer_id,
                context: json!({}),
            },
            &out_ref,
            v6_rev,
        )?;
        v6_rev = extract_rev(&record_value_review(
            v6_root,
            json!({
                "id": rev_id,
                "dossier_id": "stmt-1",
                "assignment_id": asg_id,
                "stage": "result",
                "support": "Sufficient under v6 protocol.",
                "grades": build_v6_grades(),
                "value": {
                    "status": "sufficient",
                    "objective_adequacy": "adequate",
                    "method_adequacy": "adequate",
                    "assurances": v6_assurances
                },
                "objections": [],
                "limitations": []
            }),
            v6_rev,
            &format!("req-{rev_id}"),
        )?)?;
    }
    let v6_readiness = assess_problem_post_readiness(v6_root)?;
    for forbidden in [
        "problem_checks_incomplete",
        "problem_rubric_review_required",
        "problem_rubric_shortfall",
        "problem_auxiliary_claim_audit_unsurvived",
    ] {
        assert!(!has_obligation_code(&v6_readiness, forbidden)?);
    }
    let v6_export = export_problem_bundle_with_kind(v6_root, None, "problem-override")?;
    let v6_dest = Path::new(
        v6_export["destination"]
            .as_str()
            .ok_or("missing v6 export destination")?,
    );
    assert!(!v6_dest.join("classical-contrast.md").exists());
    assert!(v6_export["manifest"].get("classical_contrast").is_none());
    assert!(v6_export["manifest"].get("gate").is_none());
    Ok(())
}

#[test]
fn v7_export_writes_classical_contrast_without_mutating_statement_md() -> TestResult {
    let (ws, _, mut rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = record_statement(root, "stmt-1", None, None, rev)?;
    let pv = build_v7_problem_value(
        "pv-contrast",
        build_base_accounts(json!([]), json!([])),
        json!([]),
        json!([]),
    )?;
    let _ = record_problem_value(root, pv, rev, "req-pv-contrast")?;

    let exported = export_problem_bundle_with_kind(root, None, "problem-override")?;
    let export_dir = Path::new(
        exported["destination"]
            .as_str()
            .ok_or("missing export destination")?,
    );
    assert_eq!(
        fs::read(export_dir.join("statement.md"))?,
        SAMPLE_STATEMENT.as_bytes()
    );
    let contrast_bytes = fs::read(export_dir.join("classical-contrast.md"))?;
    let expected_bytes = format!("{SAMPLE_RENDERED_CONTRAST}\n");
    assert_eq!(contrast_bytes, expected_bytes.as_bytes());
    let expected_sha = compute_sha256_hex(&contrast_bytes);
    assert_eq!(
        exported["manifest"]["classical_contrast"],
        json!({"path": "classical-contrast.md", "sha256": expected_sha})
    );
    assert_eq!(
        exported["manifest"]["files"]["classical-contrast.md"],
        json!(expected_sha)
    );
    Ok(())
}

#[test]
fn v7_rubric_accepts_narrow_specialist_and_low_naturalness_while_requiring_scarcity_ground()
-> TestResult {
    let (ws, out_ref, mut rev) =
        init_workspace_with_openai_route(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = record_statement(root, "stmt-1", None, None, rev)?;

    rev = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-bar-1",
            run_id: "run-bar-1",
            route_id: "route-openai",
            dossier_id: "stmt-1",
            role: "bar",
            reviewer_id: "rev-1",
            context: json!({}),
        },
        &out_ref,
        rev,
    )?;
    assert_err_contains(
        record_value_review(
            root,
            build_bar_review("bar-missing", "asg-bar-1", None),
            rev,
            "req-bar-missing",
        ),
        "area_sparsity_baseline",
        "v7 bar missing area_sparsity_baseline",
    )?;
    rev = reload_rev(root)?;
    rev = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-bar-2",
            run_id: "run-bar-2",
            route_id: "route-openai",
            dossier_id: "stmt-1",
            role: "bar",
            reviewer_id: "rev-2",
            context: json!({}),
        },
        &out_ref,
        rev,
    )?;
    rev = extract_rev(&record_value_review(
        root,
        build_bar_review(
            "bar-ok",
            "asg-bar-2",
            Some("Narrow subfield with few open sharp-constant problems."),
        ),
        rev,
        "req-bar-ok",
    )?)?;

    let mut missing_scarcity = build_v7_problem_value(
        "pv-no-scarcity",
        build_base_accounts(json!([]), json!([])),
        json!([]),
        json!([]),
    )?;
    missing_scarcity
        .as_object_mut()
        .ok_or("value payload map")?
        .remove("scarcity_ground");
    assert_err_contains(
        record_problem_value(root, missing_scarcity, rev, "req-pv-no-scarcity"),
        "problem_v7_field_missing",
        "v7 problem_value missing scarcity_ground",
    )?;

    let mut narrow_value = build_v7_problem_value(
        "pv-narrow",
        build_base_accounts(json!([]), json!([])),
        json!([]),
        json!([]),
    )?;
    narrow_value["community_size"] = json!({
        "band": "narrow_specialist",
        "basis": "Two specialist research groups identified in full-reading-1."
    });
    narrow_value["origin_mode"] = json!("post_proof_boundary");
    let pv_rcpt = record_problem_value(root, narrow_value, rev, "req-pv-narrow")?;
    assert_eq!(
        pv_rcpt["result"]["origin_mode"],
        json!("post_proof_boundary")
    );
    assert_eq!(
        pv_rcpt["result"]["community_size"]["band"],
        json!("narrow_specialist")
    );
    rev = extract_rev(&pv_rcpt)?;

    let assess_rcpt = record_problem_assessment(
        root,
        build_v7_assessment_payload("pa-1", 0),
        rev,
        "req-pa-1",
    )?;
    assert_eq!(assess_rcpt["result"]["shortfalls"], json!([]));
    rev = extract_rev(&assess_rcpt)?;

    for (idx, reviewer_id) in [(1, "rev-1"), (2, "rev-2")] {
        let asg_id = format!("asg-res-{idx}");
        let rev_id = format!("vr-res-{idx}");
        rev = record_completed_assignment(
            root,
            AssignmentSpec {
                assignment_id: &asg_id,
                run_id: &format!("run-res-{idx}"),
                route_id: "route-openai",
                dossier_id: "stmt-1",
                role: "result",
                reviewer_id,
                context: json!({}),
            },
            &out_ref,
            rev,
        )?;
        let review = build_v7_result_review(&rev_id, &asg_id, 0, "narrow_specialist", true);
        rev = extract_rev(&record_value_review(
            root,
            review,
            rev,
            &format!("req-{rev_id}"),
        )?)?;
    }
    let readiness = assess_problem_post_readiness(root)?;
    for forbidden in [
        "problem_rubric_shortfall",
        "problem_assessment_shortfall",
        "problem_rubric_regrade_required",
        "problem_checks_incomplete",
    ] {
        assert!(!has_obligation_code(&readiness, forbidden)?);
    }
    Ok(())
}

#[test]
fn v7_slate_requires_candidate_keyed_value_first_question_for_full_partition() -> TestResult {
    let (ws, out_ref, mut rev) =
        init_workspace_with_openai_route(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    for cid in ["cand-1", "cand-2", "cand-3"] {
        rev = extract_rev(&record_problem_candidate(
            root,
            build_candidate_payload(cid),
            rev,
            &format!("req-{cid}"),
        )?)?;
    }
    rev = record_bar_pair(root, "route-openai", &out_ref, rev)?;

    let clear = json!({
        "field_has_question": false,
        "within_specialist_routine": false,
        "status": "clear"
    });
    let cases = [
        (
            "missing",
            json!({"cand-1": clear.clone(), "cand-2": clear.clone()}),
            false,
        ),
        (
            "extra",
            json!({
                "cand-1": clear.clone(),
                "cand-2": clear.clone(),
                "cand-3": clear.clone(),
                "cand-extra": clear.clone()
            }),
            false,
        ),
        (
            "full",
            json!({
                "cand-1": clear,
                "cand-2": {
                    "field_has_question": true,
                    "within_specialist_routine": false,
                    "status": "field_has_question"
                },
                "cand-3": {
                    "field_has_question": false,
                    "within_specialist_routine": true,
                    "status": "within_specialist_routine"
                }
            }),
            true,
        ),
    ];
    for (label, first_question, should_succeed) in cases {
        let mut review_ids = Vec::new();
        for (idx, reviewer_id) in [(1, "rev-1"), (2, "rev-2")] {
            let asg_id = format!("asg-slate-{label}-{idx}");
            let review_id = format!("vr-slate-{label}-{idx}");
            rev = record_completed_assignment(
                root,
                AssignmentSpec {
                    assignment_id: &asg_id,
                    run_id: &format!("run-slate-{label}-{idx}"),
                    route_id: "route-openai",
                    dossier_id: "stmt-1",
                    role: "slate",
                    reviewer_id,
                    context: json!({"bar_review_ids": ["bar-1", "bar-2"]}),
                },
                &out_ref,
                rev,
            )?;
            let review = build_slate_review(
                &review_id,
                &asg_id,
                &["bar-1", "bar-2"],
                first_question.clone(),
            );
            rev = extract_rev(&record_value_review(
                root,
                review,
                rev,
                &format!("req-{review_id}"),
            )?)?;
            review_ids.push(review_id);
        }
        let slate_payload = json!({
            "id": format!("slate-{label}"),
            "selected": ["cand-1"],
            "deferred": [{"candidate_id": "cand-2", "evidence_needed": "Recent citation check."}],
            "rejected": [{"candidate_id": "cand-3", "reason": "Routine consequence of known work."}],
            "bar_review_ids": ["bar-1", "bar-2"],
            "review_ids": review_ids,
            "comparison": "cand-1 is cleared while cand-2 and cand-3 are deferred or rejected.",
            "reason": "Select cand-1 as the strongest cleared candidate."
        });
        let res = record_problem_slate(root, slate_payload, rev, &format!("req-slate-{label}"));
        if should_succeed {
            rev = extract_rev(&res?)?;
        } else {
            assert_err_contains(
                res,
                "problem_slate_first_question_partition_mismatch",
                label,
            )?;
        }
    }
    Ok(())
}

#[test]
fn v7_value_requires_explicit_forming_call_ids_without_sweeping_all_calls() -> TestResult {
    let (ws, _, mut rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = record_statement(root, "stmt-1", None, None, rev)?;
    let artifacts = ResearchStore::open(root, false)?.build_artifact_store();
    let art_one = artifacts.put_bytes(b"forming artifact one", "text/plain")?;
    let art_two = artifacts.put_bytes(b"forming artifact two", "text/plain")?;

    for (fc_id, artifact_ref) in [("fc-1", &art_one), ("fc-2", &art_two)] {
        rev = extract_rev(&record_forming_call(
            root,
            json!({
                "id": fc_id,
                "move": {"kind": "exploration", "description": "Explore extremal candidates."},
                "amounts": {"candidates": 1},
                "performer": {"kind": "session"},
                "inputs": [artifact_ref],
                "stopping_reason": "Completed bounded candidate step."
            }),
            rev,
            &format!("req-{fc_id}"),
        )?)?;
    }

    let mut omitted = build_v7_problem_value(
        "pv-omitted",
        build_base_accounts(json!([]), json!([])),
        json!([]),
        json!([]),
    )?;
    omitted
        .as_object_mut()
        .ok_or("value payload map")?
        .remove("forming_call_ids");
    assert_err_contains(
        record_problem_value(root, omitted, rev, "req-pv-omitted"),
        "problem_value_forming_call_ids_required",
        "omitted forming_call_ids",
    )?;

    let pv_one = build_v7_problem_value(
        "pv-one",
        build_base_accounts(json!([]), json!([])),
        json!([]),
        json!(["fc-1"]),
    )?;
    rev = extract_rev(&record_problem_value(root, pv_one, rev, "req-pv-one")?)?;
    let export_one = export_problem_bundle_with_kind(root, None, "problem-override")?;
    assert_eq!(
        export_one["manifest"]["forming_evidence"]["digests"],
        json!([art_one.sha256])
    );

    let pv_empty = build_v7_problem_value(
        "pv-empty",
        build_base_accounts(json!([]), json!([])),
        json!([]),
        json!([]),
    )?;
    let _ = record_problem_value(root, pv_empty, rev, "req-pv-empty")?;
    let export_empty = export_problem_bundle_with_kind(root, None, "problem-override")?;
    assert_eq!(
        export_empty["manifest"]["forming_evidence"]["digests"],
        json!([])
    );
    Ok(())
}

#[test]
fn v7_replacement_enforces_bijection_over_refuted_conjectures_and_expected_statement_forms()
-> TestResult {
    let (ws, _, mut rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = record_statement(root, "stmt-1", None, None, rev)?;
    rev = extract_rev(&record_forming_call(
        root,
        json!({
            "id": "fc-forms",
            "move": {"kind": "exploration", "description": "Propose expected statement form."},
            "amounts": {"forms": 1},
            "performer": {"kind": "session"},
            "forms": [{"id": "form-ref-1", "purpose": {"kind": "expected_statement"}}],
            "stopping_reason": "Form recorded for evaluation."
        }),
        rev,
        "req-fc-forms",
    )?)?;
    rev = extract_rev(&record_form_outcome(
        root,
        json!({
            "id": "fo-ref-1",
            "form_id": "form-ref-1",
            "target": {"kind": "form", "id": "form-ref-1"},
            "standing": "refuted",
            "disposition": "superseded",
            "reason": "Counterexample recorded in full-reading-1.",
            "evidence": build_reading_evidence()
        }),
        rev,
        "req-fo-ref-1",
    )?)?;

    let refuted_conjectures = json!([{
        "id": "ref-conj-1",
        "statement": "Naive bound B(n) <= n^2 / 2 for every n >= 1.",
        "counterexample": "Balanced sequence attains B(2) = 4.",
        "evidence": build_reading_evidence(),
        "evidence_ids": []
    }]);
    let r_conj = |id: &str| build_replacement_entry(id, Some("ref-conj-1"), None);
    let r_form = |id: &str| build_replacement_entry(id, None, Some("form-ref-1"));

    for (label, replacements) in [
        (
            "both_targets_on_one_entry",
            json!([build_replacement_entry(
                "r-both",
                Some("ref-conj-1"),
                Some("form-ref-1")
            )]),
        ),
        ("missing_form_id", json!([r_conj("r-1")])),
        ("missing_refuted_id", json!([r_form("r-2")])),
        (
            "duplicate_refuted_id",
            json!([r_conj("r-1"), r_conj("r-1-dup"), r_form("r-2")]),
        ),
        (
            "duplicate_form_id",
            json!([r_conj("r-1"), r_form("r-2"), r_form("r-2-dup")]),
        ),
        (
            "extra_refuted_id",
            json!([
                r_conj("r-1"),
                build_replacement_entry("r-extra", Some("ref-extra"), None),
                r_form("r-2")
            ]),
        ),
        (
            "extra_form_id",
            json!([
                r_conj("r-1"),
                r_form("r-2"),
                build_replacement_entry("r-extra", None, Some("form-extra"))
            ]),
        ),
    ] {
        let accounts = build_base_accounts(refuted_conjectures.clone(), replacements);
        let payload =
            build_v7_problem_value(&format!("pv-{label}"), accounts, json!([]), json!([]))?;
        assert_err_contains(
            preview_problem_value(root, &payload),
            "problem_replacement_bijection_invalid",
            label,
        )?;
    }

    let valid_accounts =
        build_base_accounts(refuted_conjectures, json!([r_conj("r-1"), r_form("r-2")]));
    let valid_payload =
        build_v7_problem_value("pv-bijection", valid_accounts, json!([]), json!([]))?;
    let _ = record_problem_value(root, valid_payload, rev, "req-pv-bijection")?;
    Ok(())
}

#[test]
fn v7_packets_stamp_rubric_contracts_and_refuted_predecessor_ids() -> TestResult {
    let (ws, _, mut rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = record_statement(root, "stmt-1", None, None, rev)?;
    rev = extract_rev(&record_forming_call(
        root,
        json!({
            "id": "fc-ref",
            "move": {"kind": "exploration", "description": "Record candidate predecessor form."},
            "amounts": {"forms": 1},
            "performer": {"kind": "session"},
            "forms": [{"id": "form-ref-source", "purpose": {"kind": "expected_statement"}}],
            "stopping_reason": "Form registered."
        }),
        rev,
        "req-fc-ref",
    )?)?;
    rev = extract_rev(&record_form_outcome(
        root,
        json!({
            "id": "fo-ref",
            "form_id": "form-ref-source",
            "target": {"kind": "form", "id": "form-ref-source"},
            "standing": "refuted",
            "disposition": "superseded",
            "reason": "Refuted by balanced witness.",
            "evidence": build_reading_evidence()
        }),
        rev,
        "req-fo-ref",
    )?)?;

    let mut cand = build_candidate_payload("cand-1");
    cand["refuted_predecessor_ids"] = json!(["ref-conj-1"]);
    cand["source"]["form_id"] = json!("form-ref-source");
    let _ = record_problem_candidate(root, cand, rev, "req-cand-1")?;

    assert_eq!(RUBRIC_CONTRACTS_V7.len(), 7);
    for role in ["bar", "slate", "result"] {
        let packet = build_strategy_packet(root, Some("stmt-1"), role, "rev-1", json!({}))?;
        assert_eq!(packet["protocol"], json!(PROBLEM_REVIEW_PROTOCOL_V7));
        assert_eq!(
            packet["scientific_context"]["rubric_contracts"],
            json!(RUBRIC_CONTRACTS_V7)
        );
        if role == "slate" {
            let expected_refuted = json!(["form-ref-source", "ref-conj-1"]);
            assert_eq!(packet["refuted_predecessor_ids"], expected_refuted);
            let candidates = packet["candidates"]
                .as_array()
                .ok_or("missing slate candidates array")?;
            let blinded = candidates
                .iter()
                .find(|entry| entry.get("id").and_then(Value::as_str) == Some("cand-1"))
                .ok_or("missing cand-1 in slate packet")?;
            assert_eq!(blinded["refuted_predecessor_ids"], expected_refuted);
            for hidden_field in SLATE_BLINDED_FIELDS {
                assert!(
                    blinded.get(*hidden_field).is_none(),
                    "blinded field '{hidden_field}' leaked into slate packet"
                );
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn hexagon_query_rejects_51_byte_utf8_filter_before_http_call() -> TestResult {
    let ws = tempdir()?;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let base_url = server.uri();

    let ascii_51 = "a".repeat(51);
    assert_eq!(ascii_51.len(), 51);
    assert_err_contains(
        execute_live_source_query(
            ws.path(),
            build_hexagon_request("hexagon", "works", &ascii_51, &base_url, "q-ascii-51"),
            0,
            "req-ascii-51",
        )
        .await,
        "filter_value_too_long",
        "51-byte ASCII works filter",
    )?;

    let multibyte_51 = format!("{}é", "a".repeat(49));
    assert_eq!(multibyte_51.chars().count(), 50);
    assert_eq!(multibyte_51.len(), 51);
    assert_err_contains(
        execute_live_source_query(
            ws.path(),
            build_hexagon_request("hexagon", "works", &multibyte_51, &base_url, "q-utf8-51"),
            0,
            "req-utf8-51",
        )
        .await,
        "filter_value_too_long",
        "51-byte multibyte UTF-8 works filter",
    )?;

    let atom_overlong = format!("short AND {}", "b".repeat(51));
    assert_err_contains(
        execute_live_source_query(
            ws.path(),
            build_hexagon_request("hexagon", "atom", &atom_overlong, &base_url, "q-atom-51"),
            0,
            "req-atom-51",
        )
        .await,
        "filter_value_too_long",
        "overlong atom search_query term",
    )?;

    assert_err_contains(
        execute_live_source_query(
            ws.path(),
            build_hexagon_request("pubmed", "works", "graphs", &base_url, "q-pubmed"),
            0,
            "req-pubmed",
        )
        .await,
        "live_query_unsupported",
        "unsupported pubmed live query",
    )?;
    Ok(())
}

#[tokio::test]
async fn research_query_archives_raw_bytes_and_records_cli_captured_provenance() -> TestResult {
    let (ws, _, mut rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    let server = MockServer::start().await;
    let works_raw = br#"{"data":[{"id":"https://hexagonmath.org/abs/2604.00010v1","title":"Sharp Bound"},{"hexagon_id":"hexagon:2604.00020v2","title":"Balanced Sequence"}]}"#;
    let atom_raw = br#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>https://hexagonmath.org/abs/2604.00030v1</id>
    <title>Atom Fixture Work</title>
  </entry>
</feed>
"#;
    Mock::given(method("GET"))
        .and(path("/api/v1/works"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(works_raw.to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(atom_raw.to_vec()))
        .mount(&server)
        .await;
    let base_url = server.uri();

    rev = extract_rev(
        &execute_live_source_query(
            root,
            build_hexagon_request("hexagon", "works", "sequence", &base_url, "hex-works-1"),
            rev,
            "req-hex-works-1",
        )
        .await?,
    )?;
    let store = ResearchStore::open(root, false)?;
    let artifacts = store.build_artifact_store();
    let snap = store.load_snapshot()?;
    let works_rec = snap
        .get_record("literature_search", "hex-works-1")
        .ok_or("missing hex-works-1 record")?;
    assert_eq!(works_rec["registry"], json!("hexagon"));
    assert_eq!(works_rec["provenance"], json!("cli_captured"));
    assert_eq!(works_rec["http_status"], json!(200));
    assert!(
        works_rec["captured_at_utc"]
            .as_str()
            .is_some_and(|ts| ts.ends_with('Z') && !ts.is_empty())
    );
    assert_eq!(
        works_rec["captured_work_ids"],
        json!(["hexagon:2604.00010v1", "hexagon:2604.00020v2"])
    );
    let works_ref: ArtifactRef = serde_json::from_value(works_rec["capture_artifact_ref"].clone())?;
    assert_eq!(works_ref.media_type, "application/json");
    assert_eq!(works_ref.sha256, compute_sha256_hex(works_raw));
    assert_eq!(artifacts.read_verified(&works_ref)?, works_raw);

    rev = extract_rev(
        &execute_live_source_query(
            root,
            build_hexagon_request("hexagon", "atom", "sequence", &base_url, "hex-atom-1"),
            rev,
            "req-hex-atom-1",
        )
        .await?,
    )?;
    let snap_after_atom = store.load_snapshot()?;
    let atom_rec = snap_after_atom
        .get_record("literature_search", "hex-atom-1")
        .ok_or("missing hex-atom-1 record")?;
    assert_eq!(atom_rec["registry"], json!("hexagon"));
    assert_eq!(atom_rec["provenance"], json!("cli_captured"));
    assert_eq!(atom_rec["http_status"], json!(200));
    assert_eq!(
        atom_rec["captured_work_ids"],
        json!(["hexagon:2604.00030v1"])
    );
    let atom_ref: ArtifactRef = serde_json::from_value(atom_rec["capture_artifact_ref"].clone())?;
    assert_eq!(atom_ref.media_type, "application/atom+xml");
    assert_eq!(artifacts.read_verified(&atom_ref)?, atom_raw);

    let err_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/works"))
        .respond_with(ResponseTemplate::new(503).set_body_string("service unavailable"))
        .mount(&err_server)
        .await;
    let err = execute_live_source_query(
        root,
        build_hexagon_request(
            "hexagon",
            "works",
            "sequence",
            &err_server.uri(),
            "hex-err-1",
        ),
        rev,
        "req-hex-err-1",
    )
    .await
    .err()
    .ok_or("expected HTTP 503 failure")?;
    assert!(matches!(err, CoreError::Http { status: 503, .. }));
    assert_eq!(reload_rev(root)?, rev);
    assert!(
        store
            .load_snapshot()?
            .get_record("literature_search", "hex-err-1")
            .is_none()
    );
    Ok(())
}

#[test]
fn openness_minimum_v3_requires_mathematics_hexagon_and_reads_v2() -> TestResult {
    let (ws, _, mut rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = record_statement(root, "stmt-1", None, None, rev)?;
    rev = extract_rev(&record_search_with_coverage(
        root,
        "s-arxiv",
        "arxiv",
        SAMPLE_STATEMENT,
        rev,
    )?)?;
    rev = extract_rev(&record_search_with_coverage(
        root,
        "s-openalex",
        "openalex",
        SAMPLE_STATEMENT,
        rev,
    )?)?;

    let missing_hex_spec = json!({
        "assignment_id": "asg-open-1",
        "reviewer_id": "open-rev-1",
        "minimum": {
            "schema_version": 3,
            "domain_profiles": ["mathematics"],
            "searches": [
                {"formulation": SAMPLE_STATEMENT, "search_id": "s-arxiv"},
                {"formulation": SAMPLE_STATEMENT, "search_id": "s-openalex"}
            ]
        }
    });
    assert_err_contains(
        export_openness_packet(root, missing_hex_spec.clone(), None, false),
        "openness_profile_source_missing",
        "schema v3 openness missing hexagon",
    )?;

    let preview = export_openness_packet_with_options(root, missing_hex_spec, None, true, true)?;
    assert_eq!(preview["preview"], json!(true));
    let gaps = preview["minimum_gaps"]
        .as_array()
        .ok_or("missing minimum_gaps array in preview")?;
    assert!(gaps.iter().any(|gap| {
        gap["code"] == json!("openness_profile_source_missing")
            && gap["profile_id"] == json!("mathematics")
            && gap["source"] == json!("hexagon")
            && gap["deferrable_beta"] == json!(true)
    }));

    let zbmath_rcpt =
        record_search_with_coverage(root, "s-zbmath", "zbmath", SAMPLE_STATEMENT, rev)?;
    assert_eq!(zbmath_rcpt["result"]["registry"], json!("zbmath"));
    rev = extract_rev(&zbmath_rcpt)?;
    let _ = record_search_with_coverage(root, "s-hexagon", "hexagon", SAMPLE_STATEMENT, rev)?;

    let complete_v3_spec = json!({
        "assignment_id": "asg-open-2",
        "reviewer_id": "open-rev-1",
        "minimum": {
            "schema_version": 3,
            "domain_profiles": ["mathematics"],
            "searches": [
                {"formulation": SAMPLE_STATEMENT, "search_id": "s-arxiv"},
                {"formulation": SAMPLE_STATEMENT, "search_id": "s-hexagon"},
                {"formulation": SAMPLE_STATEMENT, "search_id": "s-openalex"}
            ]
        }
    });
    let exported_v3 = export_openness_packet(root, complete_v3_spec, None, false)?;
    let profile_gaps: Vec<&Value> = exported_v3["minimum_gaps"]
        .as_array()
        .ok_or("missing minimum_gaps array")?
        .iter()
        .filter(|gap| gap["code"] == "openness_profile_source_missing")
        .collect();
    assert!(
        profile_gaps.is_empty(),
        "expected no profile source gaps once arxiv, hexagon, and openalex are bound: {profile_gaps:?}"
    );

    let v2_spec = json!({
        "assignment_id": "asg-open-v2",
        "reviewer_id": "open-rev-1",
        "minimum": {
            "schema_version": 2,
            "searches": [
                {"formulation": SAMPLE_STATEMENT, "search_id": "s-arxiv"}
            ]
        }
    });
    let exported_v2 = export_openness_packet(root, v2_spec, None, false)?;
    let v2_profile_gaps: Vec<&Value> = exported_v2["minimum_gaps"]
        .as_array()
        .ok_or("missing v2 minimum_gaps array")?
        .iter()
        .filter(|gap| gap["code"] == "openness_profile_source_missing")
        .collect();
    assert!(
        v2_profile_gaps.is_empty(),
        "expected schema_version 2 not to require v3 domain profiles: {v2_profile_gaps:?}"
    );
    Ok(())
}

#[test]
fn openness_minimum_v3_beta_deferral_sets_tag_and_recheck_obligation() -> TestResult {
    let (ws, _, mut rev) = init_workspace_with_openai_route(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = record_statement(root, "stmt-1", None, None, rev)?;
    rev = extract_rev(&record_search_with_coverage(
        root,
        "s-arxiv",
        "arxiv",
        SAMPLE_STATEMENT,
        rev,
    )?)?;
    rev = extract_rev(&record_search_with_coverage(
        root,
        "s-openalex",
        "openalex",
        SAMPLE_STATEMENT,
        rev,
    )?)?;
    let store = ResearchStore::open(root, false)?;
    rev = extract_rev(&store.mutate(
        "test.seed_beta_deferral",
        json!({}),
        rev,
        "req-seed-deferral",
        |tx| {
            tx.put_record(
                "source",
                "src-hex-503",
                json!({
                    "id": "src-hex-503",
                    "provider": "hexagon",
                    "status": "failed",
                    "http_status": 503
                }),
            )?;
            tx.put_record(
                "source_deferral",
                "def-hex-1",
                json!({
                    "id": "def-hex-1",
                    "status": "active",
                    "reason_kind": BETA_VENUE_DEFERRAL_REASON_KIND,
                    "source": "hexagon",
                    "source_id": "src-hex-503"
                }),
            )?;
            Ok(json!({}))
        },
    )?)?;

    let build_spec = |assignment_id: &str, reviewer_id: &str| {
        json!({
            "assignment_id": assignment_id,
            "reviewer_id": reviewer_id,
            "minimum": {
                "schema_version": 3,
                "domain_profiles": ["mathematics"],
                "searches": [
                    {"formulation": SAMPLE_STATEMENT, "search_id": "s-arxiv"},
                    {"formulation": SAMPLE_STATEMENT, "search_id": "s-openalex"}
                ]
            }
        })
    };
    let exported_pkt = export_openness_packet(
        root,
        build_spec("asg-open-supported", "open-rev-1"),
        None,
        false,
    )?;
    let sci_ctx = &exported_pkt["packet"]["scientific_context"];
    assert_eq!(sci_ctx["beta_venue_deferred"], json!(true));
    assert_eq!(sci_ctx["deferral_tags"], json!([BETA_VENUE_DEFERRED_TAG]));
    let recheck = sci_ctx["recheck_obligations"]
        .as_array()
        .ok_or("missing recheck_obligations")?;
    assert!(recheck.iter().any(|entry| {
        entry["code"] == json!(BETA_VENUE_RECHECK_OBLIGATION)
            && entry["source"] == json!("hexagon")
            && entry["deferral_id"] == json!("def-hex-1")
    }));

    rev = record_native_openness_run(
        root,
        "asg-open-supported",
        "open-rev-1",
        &exported_pkt["artifact"],
        "supported_open",
        "No settling work seen in arXiv or OpenAlex.",
        rev,
    )?;
    assert_err_contains(
        record_problem_openness(root, "asg-open-supported", rev, "req-open-supported"),
        "openness_beta_venue_deferred",
        "supported_open with deferred beta venue",
    )?;
    rev = reload_rev(root)?;

    let unresolved_pkt = export_openness_packet(
        root,
        build_spec("asg-open-unresolved", "open-rev-2"),
        None,
        false,
    )?;
    rev = record_native_openness_run(
        root,
        "asg-open-unresolved",
        "open-rev-2",
        &unresolved_pkt["artifact"],
        "unresolved",
        "Hexagon beta venue unavailable; deferred pending recheck.",
        rev,
    )?;
    let _ = record_problem_openness(root, "asg-open-unresolved", rev, "req-open-unresolved")?;
    let openness_obs = assess_openness(&store.load_snapshot()?)
        .into_iter()
        .any(|entry| entry["code"] == json!(BETA_VENUE_RECHECK_OBLIGATION));
    assert!(openness_obs);

    let bundle = export_problem_bundle_with_kind(root, None, "problem-override")?;
    assert_eq!(bundle["manifest"]["beta_venue_deferred"], json!(true));
    assert_eq!(
        bundle["manifest"]["deferral_tags"],
        json!([BETA_VENUE_DEFERRED_TAG])
    );
    let export_dir = Path::new(
        bundle["destination"]
            .as_str()
            .ok_or("missing override export destination")?,
    );
    let exported_readiness: Value =
        serde_json::from_slice(&fs::read(export_dir.join("readiness.json"))?)?;
    assert_eq!(exported_readiness["beta_venue_deferred"], json!(true));
    assert!(has_obligation_code(
        &exported_readiness,
        BETA_VENUE_RECHECK_OBLIGATION
    )?);
    Ok(())
}

#[test]
fn v7_readiness_requires_cross_family_attested_by_default_and_degraded_decision_contract()
-> TestResult {
    let (ws, _, mut rev) = init_workspace(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    let anthropic_spec = RouteSpec {
        route_id: "route-anthropic",
        probe_id: "probe-anthropic",
        adapter: "anthropic_messages",
        model: "claude-sonnet-4-6",
        endpoint: "https://api.anthropic.com/v1/messages",
        retention_control: "stateless_by_protocol",
        include_store_false: false,
    };
    let gemini_spec = RouteSpec {
        route_id: "route-gemini",
        probe_id: "probe-gemini",
        adapter: "gemini_openai_compat",
        model: "gemini-2.5-pro",
        endpoint: "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
        retention_control: "unsupported_by_wire",
        include_store_false: false,
    };
    for spec in [&build_openai_route_spec(), &anthropic_spec, &gemini_spec] {
        rev = register_verified_route(root, spec, rev)?;
    }
    let out_ref = ResearchStore::open(root, false)?
        .build_artifact_store()
        .put_bytes(b"cross-family review output", "text/plain")?;
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = extract_rev(&record_problem_candidate(
        root,
        build_candidate_payload("cand-1"),
        rev,
        "req-cand-1",
    )?)?;
    rev = record_bar_pair(root, "route-openai", &out_ref, rev)?;
    let fq_clear = json!({
        "cand-1": {
            "field_has_question": false,
            "within_specialist_routine": false,
            "status": "clear"
        }
    });
    for (idx, reviewer_id) in [(1, "rev-1"), (2, "rev-2")] {
        let asg_id = format!("asg-slate-{idx}");
        let rev_id = format!("slate-{idx}");
        rev = record_completed_assignment(
            root,
            AssignmentSpec {
                assignment_id: &asg_id,
                run_id: &format!("run-slate-{idx}"),
                route_id: "route-openai",
                dossier_id: "stmt-1",
                role: "slate",
                reviewer_id,
                context: json!({"bar_review_ids": ["bar-1", "bar-2"]}),
            },
            &out_ref,
            rev,
        )?;
        let review = build_slate_review(&rev_id, &asg_id, &["bar-1", "bar-2"], fq_clear.clone());
        rev = extract_rev(&record_value_review(
            root,
            review,
            rev,
            &format!("req-{rev_id}"),
        )?)?;
    }
    rev = extract_rev(&record_problem_slate(
        root,
        json!({
            "id": "ps-1",
            "selected": ["cand-1"],
            "deferred": [],
            "rejected": [],
            "bar_review_ids": ["bar-1", "bar-2"],
            "review_ids": ["slate-1", "slate-2"],
            "comparison": "Single candidate meets both bars.",
            "reason": "Select cand-1."
        }),
        rev,
        "req-ps-1",
    )?)?;
    rev = record_statement(
        root,
        "stmt-1",
        Some("cand-1"),
        Some(json!([{"model_family": "openai", "serving_provider": "openai"}])),
        rev,
    )?;
    rev = extract_rev(&record_problem_attempt(
        root,
        json!({
            "id": "att-1",
            "statement_id": "stmt-1",
            "kind": "literature",
            "solver": null,
            "literature": {
                "description": "Checked anchor full-text survey.",
                "readings": [{"reading_id": SAMPLE_READING_ID, "version_id": SAMPLE_VERSION_ID}]
            },
            "outcomes": {
                "resolved": false,
                "footholds": [],
                "unresolved": [{"description": "General-n bound remains open."}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        rev,
        "req-att-1",
    )?)?;
    for (sid, registry) in [
        ("s-arxiv", "arxiv"),
        ("s-hexagon", "hexagon"),
        ("s-openalex", "openalex"),
    ] {
        rev = extract_rev(&record_search_with_coverage(
            root,
            sid,
            registry,
            SAMPLE_STATEMENT,
            rev,
        )?)?;
    }
    let open_pkt = export_openness_packet(
        root,
        json!({
            "assignment_id": "asg-open-1",
            "reviewer_id": "open-rev-1",
            "minimum": {
                "schema_version": 3,
                "domain_profiles": ["mathematics"],
                "searches": [
                    {"formulation": SAMPLE_STATEMENT, "search_id": "s-arxiv"},
                    {"formulation": SAMPLE_STATEMENT, "search_id": "s-hexagon"},
                    {"formulation": SAMPLE_STATEMENT, "search_id": "s-openalex"}
                ]
            }
        }),
        None,
        false,
    )?;
    rev = record_native_openness_run(
        root,
        "asg-open-1",
        "open-rev-1",
        &open_pkt["artifact"],
        "supported_open",
        "All three required mathematics profile registries are clear.",
        rev,
    )?;
    rev = extract_rev(&record_problem_openness(
        root,
        "asg-open-1",
        rev,
        "req-open-1",
    )?)?;
    let pv = build_v7_problem_value(
        "pv-1",
        build_base_accounts(json!([]), json!([])),
        json!([]),
        json!([]),
    )?;
    rev = extract_rev(&record_problem_value(root, pv, rev, "req-pv-1")?)?;
    rev = extract_rev(&record_problem_assessment(
        root,
        build_v7_assessment_payload("pa-1", 1),
        rev,
        "req-pa-1",
    )?)?;

    for (idx, reviewer_id) in [(1, "rev-1"), (2, "rev-2")] {
        let asg_id = format!("asg-single-{idx}");
        let rev_id = format!("res-single-{idx}");
        rev = record_completed_assignment(
            root,
            AssignmentSpec {
                assignment_id: &asg_id,
                run_id: &format!("run-single-{idx}"),
                route_id: "route-openai",
                dossier_id: "stmt-1",
                role: "result",
                reviewer_id,
                context: json!({}),
            },
            &out_ref,
            rev,
        )?;
        let review = build_v7_result_review(&rev_id, &asg_id, 1, "subfield", true);
        rev = extract_rev(&record_value_review(
            root,
            review,
            rev,
            &format!("req-{rev_id}"),
        )?)?;
    }

    let single_readiness = assess_problem_post_readiness(root)?;
    assert_eq!(single_readiness["ready"], json!(false));
    assert_eq!(
        single_readiness["independence_standing"],
        json!("single_family_degraded")
    );
    assert!(has_obligation_code(
        &single_readiness,
        "problem_cross_family_review_required"
    )?);

    assert_err_contains(
        record_problem_decision(
            root,
            json!({
                "id": "dec-unjustified",
                "action": "post",
                "review_ids": ["res-single-1", "res-single-2"],
                "bar_review_ids": ["bar-1", "bar-2"],
                "reason": "Attempt to post without degraded justification."
            }),
            rev,
            "req-dec-unjustified",
        ),
        "problem_degraded_decision_justification_required",
        "single-family decision without degraded justification",
    )?;
    assert_err_contains(
        record_problem_decision(
            root,
            json!({
                "id": "dec-partial-overlap",
                "action": "post",
                "review_ids": ["res-single-1", "res-single-2"],
                "bar_review_ids": ["bar-1", "bar-2"],
                "reason": "Attempt with partial author family overlap note.",
                "degraded_reason": "Single family reviewed.",
                "author_overlap_note": "Authoring used OpenAI only, not Anthropic or Gemini."
            }),
            rev,
            "req-dec-partial-overlap",
        ),
        "problem_degraded_decision_justification_required",
        "single-family decision without full-coverage author_overlap_note",
    )?;

    // Register a distinct Anthropic route for the failed probe so all three families keep a
    // verified live route and the three-family threshold stays active.
    rev = extract_rev(&register_review_route(
        root,
        json!({
            "id": "route-anthropic-alt",
            "adapter": "anthropic_messages",
            "model": "claude-opus-4-6",
            "endpoint": "https://api.anthropic.com/v1/messages",
            "configuration": {}
        }),
        rev,
        "req-route-anthropic-alt",
    )?)?;
    rev = extract_rev(&record_route_probe(
        root,
        json!({
            "id": "probe-anthropic-fail",
            "route_id": "route-anthropic-alt",
            "status": "failed"
        }),
        rev,
        "req-probe-anthropic-fail",
    )?)?;
    assert_err_contains(
        record_problem_decision(
            root,
            json!({
                "id": "dec-degraded-partial",
                "action": "post",
                "review_ids": ["res-single-1", "res-single-2"],
                "bar_review_ids": ["bar-1", "bar-2"],
                "reason": "Missing Google alternate-family probe failure.",
                "degraded_reason": "Only Anthropic alternate route probe failed.",
                "failed_probe_ids": ["probe-anthropic-fail"]
            }),
            rev,
            "req-dec-degraded-partial",
        ),
        "google",
        "dec-degraded-partial",
    )?;
    rev = extract_rev(&register_review_route(
        root,
        json!({
            "id": "route-google-alt",
            "adapter": "gemini_openai_compat",
            "model": "gemini-4-carbon",
            "endpoint": "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
            "configuration": {}
        }),
        rev,
        "req-route-google-alt",
    )?)?;
    rev = extract_rev(&record_route_probe(
        root,
        json!({
            "id": "probe-google-fail",
            "route_id": "route-google-alt",
            "status": "failed"
        }),
        rev,
        "req-probe-google-fail",
    )?)?;
    rev = extract_rev(&record_problem_decision(
        root,
        json!({
            "id": "dec-degraded",
            "action": "post",
            "review_ids": ["res-single-1", "res-single-2"],
            "bar_review_ids": ["bar-1", "bar-2"],
            "reason": "Proceeding under degraded standing after alternate-family probe failures.",
            "degraded_reason": "Alternate Anthropic and Google route probes failed.",
            "failed_probe_ids": ["probe-anthropic-fail", "probe-google-fail"]
        }),
        rev,
        "req-dec-degraded",
    )?)?;

    let degraded_readiness = assess_problem_post_readiness(root)?;
    assert_eq!(degraded_readiness["ready"], json!(true));
    assert_eq!(
        degraded_readiness["independence_standing"],
        json!("single_family_degraded")
    );
    let exported = export_problem_bundle_with_kind(root, None, "problem")?;
    assert_eq!(
        exported["manifest"]["independence_standing"],
        json!("single_family_degraded")
    );
    let export_dir = Path::new(
        exported["destination"]
            .as_str()
            .ok_or("missing standard export destination")?,
    );
    let exported_readiness: Value =
        serde_json::from_slice(&fs::read(export_dir.join("readiness.json"))?)?;
    assert_eq!(
        exported_readiness["independence_standing"],
        json!("single_family_degraded")
    );

    for (idx, reviewer_id, route_id) in [
        (1, "rev-3", "route-openai"),
        (2, "rev-4", "route-anthropic"),
    ] {
        let asg_id = format!("asg-cross-{idx}");
        let rev_id = format!("res-cross-{idx}");
        rev = record_completed_assignment(
            root,
            AssignmentSpec {
                assignment_id: &asg_id,
                run_id: &format!("run-cross-{idx}"),
                route_id,
                dossier_id: "stmt-1",
                role: "result",
                reviewer_id,
                context: json!({}),
            },
            &out_ref,
            rev,
        )?;
        let review = build_v7_result_review(&rev_id, &asg_id, 1, "subfield", true);
        rev = extract_rev(&record_value_review(
            root,
            review,
            rev,
            &format!("req-{rev_id}"),
        )?)?;
    }
    let cross_readiness = assess_problem_post_readiness(root)?;
    assert_eq!(
        cross_readiness["independence_standing"],
        json!("cross_family_attested")
    );
    assert_eq!(cross_readiness["is_author_family_disjoint"], json!(false));
    assert!(!has_obligation_code(
        &cross_readiness,
        "problem_cross_family_review_required"
    )?);
    let _ = record_problem_decision(
        root,
        json!({
            "id": "dec-cross",
            "action": "post",
            "review_ids": ["res-cross-1", "res-cross-2"],
            "bar_review_ids": ["bar-1", "bar-2"],
            "reason": "Cross-family panel satisfies OD-4(a) without degraded fallback."
        }),
        rev,
        "req-dec-cross",
    )?;
    Ok(())
}

#[test]
fn v7_examples_parse_against_typed_contracts() -> TestResult {
    let examples_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/research-cli-examples.json");
    let examples: Value = serde_json::from_str(&fs::read_to_string(&examples_path)?)?;
    for key in [
        "problem-value-v7",
        "value-review-v7-bar",
        "value-review-v7-slate",
        "value-review-v7-result",
        "openness-minimum-v3",
        "claim-links",
        "research-query",
    ] {
        assert!(
            examples.get(key).is_some(),
            "missing example key '{key}' in {}",
            examples_path.display()
        );
    }

    let pv7 = &examples["problem-value-v7"];
    let raw_aux: Vec<AuxiliaryClaim> = serde_json::from_value(pv7["auxiliary_claims"].clone())?;
    assert!(!raw_aux.is_empty());
    let raw_contrast: ClassicalContrast =
        serde_json::from_value(pv7["classical_contrast"].clone())?;
    assert!(!raw_contrast.rendered_sentence.is_empty());
    let raw_scarcity: ScarcityGround = serde_json::from_value(pv7["scarcity_ground"].clone())?;
    assert!(!raw_scarcity.evidence_ids.is_empty());
    let raw_community: CommunitySize = serde_json::from_value(pv7["community_size"].clone())?;
    assert!(!raw_community.basis.is_empty());
    let parsed_origin: Option<OriginMode> = validate_optional_origin_mode(pv7.get("origin_mode"))?;
    assert!(parsed_origin.is_some());

    let (ws, out_ref, mut rev) =
        init_workspace_with_openai_route(Some(PROBLEM_REVIEW_PROTOCOL_V7))?;
    let root = ws.path();
    rev = seed_fulltext_reading(root, rev, "req-reading")?;
    rev = record_statement(
        root,
        "statement-1",
        None,
        Some(default_google_authoring_provenance()),
        rev,
    )?;
    let ex_claim = &pv7["auxiliary_claims"][0];
    let ex_claim_review_ref = put_typed_claim_approval_output(
        root,
        &[(
            ex_claim["id"].as_str().ok_or("claim id")?,
            ex_claim["statement"].as_str().ok_or("claim statement")?,
            ex_claim["support_ref"].clone(),
        )],
    )?;
    rev = record_completed_assignment(
        root,
        AssignmentSpec {
            assignment_id: "asg-pv7-example-reading",
            run_id: "run-pv7-example-reading",
            route_id: "route-openai",
            dossier_id: "statement-1",
            role: "result",
            reviewer_id: "rev-pv7-example-reading",
            context: json!({"reading_id": SAMPLE_READING_ID}),
        },
        &ex_claim_review_ref,
        rev,
    )?;
    let cas_ref = put_derivation_report_cas_ref(root)?;
    let mut pv7_live = pv7.clone();
    pv7_live["auxiliary_claims"][0]["falsification_audit"]["checks"][0]["artifact_ref"] = cas_ref;
    let store = ResearchStore::open(root, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let account_ids = BTreeSet::from(["boundary-constant".to_string()]);
    let _ = validate_auxiliary_claims(&pv7_live["auxiliary_claims"], &snap, &artifacts)?;
    let _ = validate_classical_contrast(
        &pv7_live["classical_contrast"],
        &account_ids,
        &snap,
        &artifacts,
    )?;
    let _ = validate_scarcity_ground(&pv7_live["scarcity_ground"], &account_ids)?;
    let _ = validate_community_size(&pv7_live["community_size"], "community_size")?;
    assert_eq!(
        preview_problem_value(root, &pv7_live)?["valid"],
        json!(true)
    );

    for (key, role, reviewer_id) in [
        ("value-review-v7-bar", "bar", "rev-bar"),
        ("value-review-v7-slate", "slate", "rev-slate"),
        ("value-review-v7-result", "result", "rev-result"),
    ] {
        let mut payload = examples[key].clone();
        let assignment_id = payload["assignment_id"]
            .as_str()
            .ok_or_else(|| format!("missing assignment_id in example '{key}'"))?
            .to_string();
        payload["dossier_id"] = json!("statement-1");
        rev = record_completed_assignment(
            root,
            AssignmentSpec {
                assignment_id: &assignment_id,
                run_id: &format!("run-{key}"),
                route_id: "route-openai",
                dossier_id: "statement-1",
                role,
                reviewer_id,
                context: json!({}),
            },
            &out_ref,
            rev,
        )?;
        rev = extract_rev(&record_value_review(
            root,
            payload,
            rev,
            &format!("req-{key}"),
        )?)?;
    }

    validate_openness_minimum(&examples["openness-minimum-v3"])?;

    let links: Vec<ClaimLinkInput> = serde_json::from_value(examples["claim-links"].clone())?;
    let modes: Vec<PublicationMode> = links.iter().map(|entry| entry.publication_mode).collect();
    assert_eq!(
        modes,
        vec![
            PublicationMode::LinkedGithub,
            PublicationMode::LinkedPartialProof,
            PublicationMode::Omitted,
            PublicationMode::DowngradedUnproved,
        ]
    );

    let query_example = &examples["research-query"];
    assert_eq!(query_example["provider"], json!("hexagon"));
    assert_eq!(query_example["endpoint"], json!("works"));
    let hex_spec = find_scholarly_source("hexagon").ok_or("missing hexagon scholarly source")?;
    let filter_params: Vec<(&str, &str)> = HEXAGON_WORKS_TEXT_FILTER_KEYS
        .iter()
        .filter_map(|key| {
            query_example
                .get(*key)
                .and_then(Value::as_str)
                .map(|val| (*key, val))
        })
        .collect();
    assert!(!filter_params.is_empty());
    validate_filter_byte_limits(hex_spec, &filter_params)?;
    Ok(())
}
