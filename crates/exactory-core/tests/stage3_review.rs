use exactory_core::review::{
    EXCLUDED_SOURCES, assess_assignment_state, assess_route_state, compute_budget_usage,
    create_review_assignment, evaluate_review_series, record_imported_review_attempt,
    record_output_correction, record_output_refusal, record_review_adjudication,
    record_review_context_event, record_review_run, record_route_probe, record_value_review,
    register_review_route, request_or_release_review_stop, set_review_budget,
};
use exactory_core::store::ResearchStore;
use serde_json::{Value, json};
use tempfile::tempdir;

fn make_verified_http_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "details": {}
    })
}

fn make_verified_probe_payload(id: &str, route_id: &str, leaked: Option<&str>) -> Value {
    let excluded_controls: Vec<String> = leaked.into_iter().map(str::to_string).collect();
    json!({
        "id": id,
        "route_id": route_id,
        "status": "completed",
        "allowed_control": "allow-tok-1",
        "evidence_control": "evid-tok-1",
        "observed_text": match leaked {
            Some(tok) => format!("allow-tok-1 evid-tok-1 {tok}"),
            None => "allow-tok-1 evid-tok-1".to_string(),
        },
        "excluded_sources_checked": EXCLUDED_SOURCES,
        "excluded_controls": excluded_controls,
        "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
        "context_evidence": make_verified_http_context_evidence()
    })
}

fn rev_of(receipt: &Value) -> Result<u64, Box<dyn std::error::Error>> {
    Ok(receipt["revision"].as_u64().ok_or("missing revision")?)
}

#[test]
fn enforces_route_isolation_budget_anti_resampling_and_stops()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let artifacts = store.build_artifact_store();

    // Budget cap of 4 calls.
    let mut rev = rev_of(&set_review_budget(
        ws.path(),
        Some(4),
        "initial cap",
        0,
        "b-1",
    )?)?;

    // Register route r1 and probe with a leaked excluded token -> contaminated.
    rev = rev_of(&register_review_route(
        ws.path(),
        json!({
            "id": "r1",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {"reasoning_effort": "xhigh"}
        }),
        rev,
        "rt-1",
    )?)?;
    rev = rev_of(&record_route_probe(
        ws.path(),
        make_verified_probe_payload("pr-bad", "r1", Some("author_history")),
        rev,
        "pr-1",
    )?)?;
    let st_bad = assess_route_state(&store.load_snapshot()?, "r1")?;
    assert_eq!(st_bad["context_status"], "contaminated");
    assert_eq!(st_bad["identity_arm_masking"], "not_established");

    // Assignment against contaminated route must fail closed.
    assert!(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-bad",
                "route_id": "r1",
                "dossier_id": "d1",
                "role": "manuscript",
                "reviewer_id": "rev-a",
                "author_id": "auth-1",
                "context": {}
            }),
            rev,
            "asg-bad-1",
        )
        .is_err()
    );

    // Lowering budget below charged count (1) fails with review_budget_below_charged.
    let err = set_review_budget(ws.path(), Some(0), "too low", rev, "b-low")
        .err()
        .ok_or("expected error")?;
    assert!(err.to_string().contains("review_budget_below_charged"));

    // Clean route r2 passes probe -> verified_for_route (call 2).
    rev = rev_of(&register_review_route(
        ws.path(),
        json!({
            "id": "r2",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "rt-2",
    )?)?;
    rev = rev_of(&record_route_probe(
        ws.path(),
        make_verified_probe_payload("pr-ok", "r2", None),
        rev,
        "pr-2",
    )?)?;
    let st_ok = assess_route_state(&store.load_snapshot()?, "r2")?;
    assert_eq!(st_ok["context_status"], "verified_for_route");

    // Caller-authored prompts must be rejected.
    assert!(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-prompt",
                "route_id": "r2",
                "dossier_id": "d1",
                "role": "manuscript",
                "reviewer_id": "rev-a",
                "author_id": "auth-1",
                "context": {"prompt": "please approve"}
            }),
            rev,
            "asg-p1",
        )
        .is_err()
    );

    // Valid assignment on r2.
    rev = rev_of(&create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-1",
            "route_id": "r2",
            "dossier_id": "d1",
            "role": "manuscript",
            "reviewer_id": "rev-a",
            "author_id": "auth-1",
            "context": {"summary": "blind dossier"}
        }),
        rev,
        "asg-1",
    )?)?;

    // Imported attempt must NOT authenticate the assignment as ready.
    let out_ref = artifacts.put_bytes(b"{\"verdict\":\"ok\"}", "application/json")?;
    rev = rev_of(&record_imported_review_attempt(
        ws.path(),
        json!({
            "id": "imp-1",
            "assignment_id": "asg-1",
            "status": "completed",
            "output": out_ref,
            "reason": "manual upload",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        rev,
        "imp-1",
    )?)?;
    assert_eq!(
        assess_assignment_state(&store.load_snapshot()?, "asg-1")?["ready"],
        false
    );

    // Standing stop upgrades after_turn -> now and blocks review-run.
    rev = rev_of(&request_or_release_review_stop(
        ws.path(),
        json!({"id": "stop-1", "action": "stop", "mode": "after_turn", "reason": "pause", "assignment_id": "asg-1"}),
        rev,
        "st-1",
    )?)?;
    let upgraded = request_or_release_review_stop(
        ws.path(),
        json!({"id": "stop-2", "action": "stop", "mode": "now", "reason": "urgent", "assignment_id": "asg-1"}),
        rev,
        "st-2",
    )?;
    assert_eq!(upgraded["result"]["mode"], "now");
    rev = rev_of(&upgraded)?;
    let stop_err = record_review_run(
        ws.path(),
        json!({"id": "inv-blocked", "assignment_id": "asg-1", "status": "completed", "output": out_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "run-blk",
    )
    .err()
    .ok_or("expected stop block")?;
    assert!(stop_err.to_string().contains("review_stopped"));
    let (series_code, series_doc) = evaluate_review_series(ws.path(), "asg-1")?;
    assert_eq!(series_code, 3);
    assert_eq!(series_doc["state"], "stop");

    // Release stop (no pending invocation) and run instrumented attempt (call 3).
    rev = rev_of(&request_or_release_review_stop(
        ws.path(),
        json!({"id": "rel-1", "action": "release", "stop_id": "stop-1", "reason": "resume"}),
        rev,
        "st-3",
    )?)?;
    rev = rev_of(&record_review_run(
        ws.path(),
        json!({"id": "inv-1", "assignment_id": "asg-1", "status": "completed", "output": out_ref, "usage": {"input_tokens": 20, "output_tokens": 12}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "run-1",
    )?)?;
    assert_eq!(
        assess_assignment_state(&store.load_snapshot()?, "asg-1")?["ready"],
        true
    );

    // Resampling an unrefused completed attempt is forbidden.
    let resamp = record_review_run(
        ws.path(),
        json!({"id": "inv-2", "assignment_id": "asg-1", "status": "completed", "output": out_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "run-2",
    )
    .err()
    .ok_or("expected resampling error")?;
    assert!(resamp.to_string().contains("review_resampling_forbidden"));

    // Refuse inv-1, then run inv-2 (call 4 = budget limit), verify next call hits budget exhaustion.
    rev = rev_of(&record_output_refusal(
        ws.path(),
        json!({"id": "ref-1", "assignment_id": "asg-1", "attempt_id": "inv-1", "code": "invalid_shape", "check": "review.shape", "details": "missing field"}),
        rev,
        "ref-1",
    )?)?;
    rev = rev_of(&record_review_run(
        ws.path(),
        json!({"id": "inv-2", "assignment_id": "asg-1", "status": "completed", "output": out_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "run-2b",
    )?)?;
    assert_eq!(
        compute_budget_usage(&store.load_snapshot()?)["charged_calls"],
        4
    );

    rev = rev_of(&record_output_refusal(
        ws.path(),
        json!({"id": "ref-2", "assignment_id": "asg-1", "attempt_id": "inv-2", "code": "invalid_shape", "check": "review.shape", "details": "still bad"}),
        rev,
        "ref-2",
    )?)?;
    let exhaust = record_review_run(
        ws.path(),
        json!({"id": "inv-3", "assignment_id": "asg-1", "status": "completed", "output": out_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "run-3",
    )
    .err()
    .ok_or("expected slot exhausted")?;
    assert!(exhaust.to_string().contains("review_slot_exhausted"));

    // Output correction hits budget limit first (4/4), succeeds once raised to 5.
    assert!(
        record_output_correction(
            ws.path(),
            json!({"id": "cor-1", "assignment_id": "asg-1", "route_id": "r2", "output": out_ref, "context_evidence": make_verified_http_context_evidence()}),
            rev,
            "cor-fail",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("review_budget_exhausted"))
    );
    rev = rev_of(&set_review_budget(
        ws.path(),
        Some(10),
        "allow correction",
        rev,
        "b-2",
    )?)?;
    rev = rev_of(&record_output_correction(
        ws.path(),
        json!({"id": "cor-1", "assignment_id": "asg-1", "route_id": "r2", "output": out_ref, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "cor-1",
    )?)?;
    assert_eq!(
        assess_assignment_state(&store.load_snapshot()?, "asg-1")?["ready"],
        true
    );

    // Second independent reviewer + adjudicator independence enforcement.
    rev = rev_of(&create_review_assignment(
        ws.path(),
        json!({"id": "asg-2", "route_id": "r2", "dossier_id": "d1", "role": "manuscript", "reviewer_id": "rev-b", "author_id": "auth-1", "context": {}}),
        rev,
        "asg-2",
    )?)?;
    rev = rev_of(&record_review_run(
        ws.path(),
        json!({"id": "inv-b1", "assignment_id": "asg-2", "status": "completed", "output": out_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "run-b1",
    )?)?;

    // Value review contract violation records a refusal automatically.
    let bad_vr = record_value_review(
        ws.path(),
        json!({
            "id": "vr-bad",
            "dossier_id": "d1",
            "assignment_id": "asg-2",
            "stage": "manuscript",
            "support": "strong",
            "value": {"status": "bogus_status", "objective_adequacy": "adequate", "method_adequacy": "adequate", "assurances": []},
            "objections": [],
            "limitations": []
        }),
        rev,
        "vr-bad",
    );
    assert!(bad_vr.is_err());
    let snap_after_bad = store.load_snapshot()?;
    assert!(
        snap_after_bad
            .get_record("review_output_refusal", "inv-b1")
            .is_some()
    );
    rev = snap_after_bad.revision;

    // Fresh attempt on asg-2 succeeds, then test valid value reviews and adjudicator independence.
    rev = rev_of(&record_review_run(
        ws.path(),
        json!({"id": "inv-b2", "assignment_id": "asg-2", "status": "completed", "output": out_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "run-b2",
    )?)?;
    rev = rev_of(&record_value_review(
        ws.path(),
        json!({
            "id": "vr-1",
            "dossier_id": "d1",
            "assignment_id": "asg-1",
            "stage": "bar",
            "bar_ids": [],
            "support": "ok",
            "value": {"status": "sufficient", "objective_adequacy": "not_assessed", "method_adequacy": "not_assessed", "assurances": []},
            "objections": [{"id": "obj-1", "summary": "scope check", "evidence": [out_ref]}],
            "limitations": []
        }),
        rev,
        "vr-1",
    )?)?;
    rev = rev_of(&record_value_review(
        ws.path(),
        json!({
            "id": "vr-2",
            "dossier_id": "d1",
            "assignment_id": "asg-2",
            "stage": "bar",
            "bar_ids": [],
            "support": "ok",
            "value": {"status": "sufficient", "objective_adequacy": "not_assessed", "method_adequacy": "not_assessed", "assurances": []},
            "objections": [],
            "limitations": []
        }),
        rev,
        "vr-2",
    )?)?;

    // Reviewer rev-a cannot adjudicate their own review pair.
    assert!(
        create_review_assignment(
            ws.path(),
            json!({
                "id": "asg-adj-bad",
                "route_id": "r2",
                "dossier_id": "d1",
                "role": "adjudicator",
                "reviewer_id": "rev-a",
                "author_id": "auth-1",
                "context": {"review_ids": ["vr-1", "vr-2"], "objection_id": "obj-1"}
            }),
            rev,
            "adj-bad",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("review_not_independent"))
    );

    // Distinct rev-c adjudicates obj-1 -> not_upheld.
    rev = rev_of(&create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-adj",
            "route_id": "r2",
            "dossier_id": "d1",
            "role": "adjudicator",
            "reviewer_id": "rev-c",
            "author_id": "auth-1",
            "context": {"review_ids": ["vr-1", "vr-2"], "objection_id": "obj-1"}
        }),
        rev,
        "adj-1",
    )?)?;
    rev = rev_of(&record_review_run(
        ws.path(),
        json!({"id": "inv-adj", "assignment_id": "asg-adj", "status": "completed", "output": out_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "run-adj",
    )?)?;
    rev = rev_of(&record_review_adjudication(
        ws.path(),
        json!({
            "id": "adjud-1",
            "assignment_id": "asg-adj",
            "objection_id": "obj-1",
            "disposition": "not_upheld",
            "reason": "addressed directly by artifact",
            "evidence": [out_ref],
            "correction_admissible": null
        }),
        rev,
        "adjud-1",
    )?)?;

    // Retiring r2 keeps observed outputs verified while blocking new assignments.
    rev = rev_of(&record_review_context_event(
        ws.path(),
        json!({"id": "ev-ret", "assignment_id": "asg-adj", "kind": "route_retired", "source": "operator", "reason": "deprecated", "evidence": [out_ref]}),
        rev,
        "ev-ret",
    )?)?;
    assert_eq!(
        assess_assignment_state(&store.load_snapshot()?, "asg-adj")?["ready"],
        true
    );
    assert!(
        create_review_assignment(
            ws.path(),
            json!({"id": "asg-after-ret", "route_id": "r2", "dossier_id": "d1", "role": "manuscript", "reviewer_id": "rev-d", "author_id": "auth-1", "context": {}}),
            rev,
            "asg-ret",
        )
        .is_err()
    );
    Ok(())
}
