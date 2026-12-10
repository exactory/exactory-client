use exactory_core::openness::{
    export_openness_packet, forecast_openness_outcomes, list_minimum_gaps, record_problem_openness,
};
use exactory_core::problem::{
    add_problem_area, assess_problem_post_readiness, assess_rubric_grades,
    carry_problem_objections, compute_statement_digest, export_problem_bundle,
    init_problem_workspace, record_form_outcome, record_forming_call, record_problem_assessment,
    record_problem_attempt, record_problem_candidate, record_problem_decision,
    record_problem_report, record_problem_slate, record_problem_statement, record_problem_value,
};
use exactory_core::research::{evaluate_research_gate, record_reading};
use exactory_core::review::{
    EXCLUDED_SOURCES, PROBLEM_REVIEW_PROTOCOL, build_strategy_packet, create_review_assignment,
    record_review_adjudication, record_review_run, record_route_probe, record_value_review,
    register_review_route,
};
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use serde_json::{Value, json};
use tempfile::tempdir;

fn rev_of(receipt: &Value) -> Result<u64, Box<dyn std::error::Error>> {
    Ok(receipt["revision"].as_u64().ok_or("missing revision")?)
}

fn make_verified_http_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "details": {}
    })
}

fn make_seven_notes() -> Value {
    json!({
        "problem": {"text": "extremal graph constant", "status": "present"},
        "claims": {"text": "establishes weak bound", "status": "present"},
        "assumptions": {"text": "regular bipartite graph", "status": "present"},
        "methods": {"text": "spectral count", "status": "present"},
        "evidence": {"text": "theorem 2.1", "status": "present"},
        "limitations": {"text": "leaves sharp threshold open", "status": "present"},
        "relevance": {"text": "nearest known result", "status": "present"}
    })
}

fn make_passing_grades(accessibility: &str, b1: u64, b2: u64) -> Value {
    json!({
        "admission": {
            "A1": "pass", "A2": "pass", "A3": "pass", "A4": "pass",
            "A5": "pass", "A6": "pass", "A7": "pass"
        },
        "significance": {"B1": b1, "B2": b2},
        "priority": 2,
        "attempt": "pass",
        "accessibility": accessibility,
        "calibration": "pass"
    })
}

fn make_all_passed_problem_assurances() -> Value {
    json!([
        {"check": "problem_statement", "status": "passed"},
        {"check": "problem_openness", "status": "passed"},
        {"check": "problem_value", "status": "passed"},
        {"check": "problem_citations", "status": "passed"},
        {"check": "stop", "status": "passed"}
    ])
}

#[test]
fn exercises_full_problem_lifecycle_openness_v2_and_objection_carry()
-> Result<(), Box<dyn std::error::Error>> {
    // Verify exact rubric accessibility thresholds: E-F needs max(B1,B2)>=2; E-A/E-N need >=3.
    assert!(assess_rubric_grades(&make_passing_grades("E-F", 2, 1))?.is_empty());
    assert!(!assess_rubric_grades(&make_passing_grades("E-A", 2, 2))?.is_empty());
    assert!(assess_rubric_grades(&make_passing_grades("E-A", 3, 1))?.is_empty());

    let ws = tempdir()?;
    let root = ws.path();
    let mut rev = rev_of(&init_problem_workspace(
        root,
        json!({
            "slug": "sharp-spectral-gap",
            "area": "math.CO",
            "field": "extremal combinatorics",
            "authors": ["author-1"],
            "review_protocol": PROBLEM_REVIEW_PROTOCOL
        }),
        0,
        "p-init",
    )?)?;
    // Non-math area and duplicate area rejected.
    assert!(
        add_problem_area(
            root,
            json!({"id": "a-bad", "area": "cs.LG", "reason": "wrong"}),
            rev,
            "a-bad"
        )
        .is_err()
    );
    assert!(
        add_problem_area(
            root,
            json!({"id": "a-dup", "area": "math.CO", "reason": "dup"}),
            rev,
            "a-dup"
        )
        .err()
        .is_some_and(|e| e.to_string().contains("problem_area_duplicate"))
    );
    rev = rev_of(&add_problem_area(
        root,
        json!({"id": "a-2", "area": "math.SP", "reason": "spectral techniques"}),
        rev,
        "a-2",
    )?)?;

    // Retired candidate kind must be rejected.
    let store = ResearchStore::open(root, false)?;
    let artifacts = store.build_artifact_store();
    let ev_ref = artifacts.put_bytes(b"proof note", "text/plain")?;
    assert!(
        record_problem_candidate(
            root,
            json!({
                "id": "c-ret",
                "previous": null,
                "statement": "retired",
                "source": {"kind": "thought_experiment", "reference": "x", "evidence": [ev_ref]},
                "observation": "obs",
                "neighbours": [],
                "potential": {"significance": {"B1": 2, "B2": 2}, "priority": 2, "readiness": "pass"},
                "notes": "secret author note",
                "disposition": {"status": "open", "reason": "draft", "evidence_needed": null}
            }),
            rev,
            "c-ret",
        )
        .is_err()
    );

    // Forming call + form outcome refutation basis check.
    rev = rev_of(&record_forming_call(
        root,
        json!({
            "id": "fc-1",
            "question": {"kind": "threshold", "description": "compare constants", "places": ["math.CO"]},
            "move": {"kind": "comparison", "description": "pair bounds"},
            "inputs": [],
            "amounts": {"forms": 1, "nearest_alternatives": 1, "expected_relations": 1, "pairs": 1},
            "dictionary": null,
            "comparison_count": 1,
            "forms": [{"id": "f-1", "purpose": {"kind": "expected_statement"}}],
            "probes": [],
            "stopping_reason": "found candidate",
            "performer": {"kind": "session"},
            "usage": {}
        }),
        rev,
        "fc-1",
    )?)?;
    // Report must refuse while form f-1 remains open.
    rev = rev_of(&record_form_outcome(
        root,
        json!({
            "id": "fo-open",
            "form_id": "f-1",
            "target": {"kind": "form", "id": "f-1"},
            "standing": "supported",
            "disposition": "open",
            "lack_of_means": null,
            "outcome": "promising",
            "evidence": [{"kind": "reading", "id": "r-seed"}],
            "reason": "initial check"
        }),
        rev,
        "fo-open",
    )?)?;
    assert!(
        record_problem_report(
            root,
            json!({"id": "rep-early", "reopen_when": "later"}),
            rev,
            "rep-1"
        )
        .err()
        .is_some_and(|e| e.to_string().contains("problem_report_forms_open"))
    );

    // Record candidate c-1 (with author notes that blind slate packet must strip).
    rev = rev_of(&record_problem_candidate(
        root,
        json!({
            "id": "c-1",
            "previous": null,
            "statement": "Determine the sharp spectral gap constant for k-regular girth-six bipartite graphs.",
            "source": {"kind": "literature", "reference": "arxiv:2501.00002v1", "evidence": [ev_ref]},
            "observation": "gap between upper and lower bounds",
            "neighbours": ["Neighbour conjecture on girth-five regular bipartite graphs"],
            "potential": {"significance": {"B1": 2, "B2": 2}, "priority": 2, "readiness": "pass"},
            "notes": "PRIVATE AUTHOR BIAS",
            "disposition": {"status": "open", "reason": "strong", "evidence_needed": null}
        }),
        rev,
        "c-1",
    )?)?;
    // Close f-1 as taken_up_as_candidate.
    rev = rev_of(&record_form_outcome(
        root,
        json!({
            "id": "fo-close",
            "form_id": "f-1",
            "target": {"kind": "form", "id": "f-1"},
            "standing": "supported",
            "disposition": "taken_up_as_candidate",
            "candidate_id": "c-1",
            "lack_of_means": null,
            "outcome": "promoted",
            "evidence": [{"kind": "reading", "id": "r-seed"}],
            "reason": "adopted"
        }),
        rev,
        "fo-close",
    )?)?;

    // Verified route + 2 independent bar reviews; author cannot review.
    rev = rev_of(&register_review_route(
        root,
        json!({"id": "r-main", "adapter": "openai_responses_v1", "model": "gpt-6-astra", "endpoint": "https://api.openai.com/v1/responses", "configuration": {}}),
        rev,
        "rt-1",
    )?)?;
    rev = rev_of(&record_route_probe(
        root,
        json!({
            "id": "probe-1",
            "route_id": "r-main",
            "status": "completed",
            "allowed_control": "a",
            "evidence_control": "e",
            "observed_text": "a e",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": make_verified_http_context_evidence()
        }),
        rev,
        "pr-1",
    )?)?;
    assert!(
        create_review_assignment(
            root,
            json!({"id": "bar-self", "route_id": "r-main", "dossier_id": "problem", "role": "bar", "reviewer_id": "author-1", "author_id": "author-1", "context": {}}),
            rev,
            "bar-self",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("review_not_independent"))
    );

    // Blind bar packet withholds candidates; blind slate packet strips notes and disposition.
    let bar_pkt = build_strategy_packet(root, Some("problem"), "bar", "bar-rev-1", json!({}))?;
    assert!(bar_pkt.get("candidates").is_none());
    let slate_pkt =
        build_strategy_packet(root, Some("problem"), "slate", "slate-rev-1", json!({}))?;
    let serialized_slate = serde_json::to_string(&slate_pkt)?;
    assert!(!serialized_slate.contains("PRIVATE AUTHOR BIAS"));

    for (idx, reviewer) in ["bar-rev-1", "bar-rev-2"].iter().enumerate() {
        let aid = format!("asg-bar-{}", idx + 1);
        let iid = format!("inv-bar-{}", idx + 1);
        let vid = format!("vr-bar-{}", idx + 1);
        rev = rev_of(&create_review_assignment(
            root,
            json!({"id": aid, "route_id": "r-main", "dossier_id": "problem", "role": "bar", "reviewer_id": reviewer, "author_id": "author-1", "context": {}}),
            rev,
            &format!("req-{aid}"),
        )?)?;
        rev = rev_of(&record_review_run(
            root,
            json!({"id": iid, "assignment_id": aid, "status": "completed", "output": ev_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
            rev,
            &format!("req-{iid}"),
        )?)?;
        rev = rev_of(&record_value_review(
            root,
            json!({
                "id": vid,
                "dossier_id": "problem",
                "assignment_id": aid,
                "stage": "bar",
                "bar_ids": [],
                "support": "calibrated",
                "value": {"status": "sufficient", "objective_adequacy": "not_assessed", "method_adequacy": "not_assessed", "assurances": []},
                "objections": [],
                "limitations": []
            }),
            rev,
            &format!("req-{vid}"),
        )?)?;
    }

    // Carry an objection from a second workspace and confirm self-import is rejected.
    let foreign = tempdir()?;
    let mut frev = rev_of(&init_problem_workspace(
        foreign.path(),
        json!({"slug": "prior-ws", "area": "math.CO", "field": "combinatorics", "authors": ["author-1"], "review_protocol": PROBLEM_REVIEW_PROTOCOL}),
        0,
        "f-init",
    )?)?;
    let fstore = ResearchStore::open(foreign.path(), false)?;
    let fev = fstore
        .build_artifact_store()
        .put_bytes(b"foreign note", "text/plain")?;
    frev = rev_of(&register_review_route(
        foreign.path(),
        json!({"id": "fr1", "adapter": "openai_responses_v1", "model": "gpt-6-astra", "endpoint": "https://api.openai.com/v1/responses", "configuration": {}}),
        frev,
        "f-rt",
    )?)?;
    frev = rev_of(&record_route_probe(
        foreign.path(),
        json!({"id": "fp1", "route_id": "fr1", "status": "completed", "allowed_control": "a", "evidence_control": "e", "observed_text": "a e", "excluded_sources_checked": EXCLUDED_SOURCES, "excluded_controls": [], "request": {"tools": [], "store": false, "retention_control": "sent_store_false"}, "context_evidence": make_verified_http_context_evidence()}),
        frev,
        "f-pr",
    )?)?;
    frev = rev_of(&create_review_assignment(
        foreign.path(),
        json!({"id": "fa1", "route_id": "fr1", "dossier_id": "problem", "role": "bar", "reviewer_id": "ext-rev", "author_id": "author-1", "context": {}}),
        frev,
        "f-a1",
    )?)?;
    frev = rev_of(&record_review_run(
        foreign.path(),
        json!({"id": "fi1", "assignment_id": "fa1", "status": "completed", "output": fev, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        frev,
        "f-i1",
    )?)?;
    frev = rev_of(&record_value_review(
        foreign.path(),
        json!({
            "id": "fvr1",
            "dossier_id": "problem",
            "assignment_id": "fa1",
            "stage": "bar",
            "bar_ids": [],
            "support": "note",
            "value": {"status": "sufficient", "objective_adequacy": "not_assessed", "method_adequacy": "not_assessed", "assurances": []},
            "objections": [{"id": "old-obj", "summary": "check regular degree >= 3", "evidence": [fev]}],
            "limitations": []
        }),
        frev,
        "f-vr1",
    )?)?;

    assert!(
        carry_problem_objections(
            root,
            json!({"id": "self-carry", "source_workspace": root.display().to_string(), "source_revision": rev}),
            rev,
            "carry-self",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("problem_objection_self_import"))
    );
    let carried = carry_problem_objections(
        root,
        json!({"id": "carry-1", "source_workspace": foreign.path().display().to_string(), "source_revision": frev}),
        rev,
        "carry-1",
    )?;
    assert_eq!(
        carried["result"]["imported_ids"][0],
        "old-obj@origin:prior-ws"
    );
    rev = rev_of(&carried)?;

    // Slate requires >= 1 slate review when carried objections exist.
    assert!(
        record_problem_slate(
            root,
            json!({
                "id": "sl-no-rev",
                "selected": ["c-1"],
                "deferred": [],
                "rejected": [],
                "bar_review_ids": ["vr-bar-1", "vr-bar-2"],
                "review_ids": [],
                "comparison": "c-1 leads",
                "reason": "best candidate"
            }),
            rev,
            "sl-bad",
        )
        .is_err()
    );
    rev = rev_of(&create_review_assignment(
        root,
        json!({"id": "asg-sl-1", "route_id": "r-main", "dossier_id": "problem", "role": "slate", "reviewer_id": "slate-rev-1", "author_id": "author-1", "context": {}}),
        rev,
        "req-asg-sl",
    )?)?;
    // Adding another math.* area after a slate assignment must be refused.
    assert!(
        add_problem_area(
            root,
            json!({"id": "a-late", "area": "math.NT", "reason": "too late"}),
            rev,
            "a-late"
        )
        .err()
        .is_some_and(|e| e.to_string().contains("problem_area_new_record_required"))
    );
    rev = rev_of(&record_review_run(
        root,
        json!({"id": "inv-sl-1", "assignment_id": "asg-sl-1", "status": "completed", "output": ev_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "req-inv-sl",
    )?)?;
    rev = rev_of(&record_value_review(
        root,
        json!({
            "id": "vr-sl-1",
            "dossier_id": "problem",
            "assignment_id": "asg-sl-1",
            "stage": "slate",
            "bar_ids": ["vr-bar-1", "vr-bar-2"],
            "support": "ok",
            "value": {
                "status": "sufficient",
                "objective_adequacy": "adequate",
                "method_adequacy": "adequate",
                "assurances": [
                    {"check": "problem_statement", "status": "not_assessed"},
                    {"check": "problem_openness", "status": "not_assessed"},
                    {"check": "problem_value", "status": "not_assessed"},
                    {"check": "problem_citations", "status": "not_assessed"},
                    {"check": "stop", "status": "not_assessed"}
                ]
            },
            "rubric_potential": {"significance": {"B1": 2, "B2": 2}, "priority": 2},
            "objections": [],
            "limitations": []
        }),
        rev,
        "req-vr-sl",
    )?)?;
    rev = rev_of(&record_problem_slate(
        root,
        json!({
            "id": "sl-1",
            "selected": ["c-1"],
            "deferred": [],
            "rejected": [],
            "bar_review_ids": ["vr-bar-1", "vr-bar-2"],
            "review_ids": ["vr-sl-1"],
            "comparison": "c-1 leads",
            "reason": "selected after bar and slate review"
        }),
        rev,
        "req-sl-1",
    )?)?;

    // Statement + literature attempt (extension_reason enforced above 24 moves).
    let stmt_text = "Determine the sharp asymptotic spectral gap constant c(k) for all k-regular girth-six bipartite graphs with k >= 3.";
    let neighbour = "Neighbour conjecture on girth-five regular bipartite graphs";
    let stmt_rcpt = record_problem_statement(
        root,
        json!({
            "id": "stmt-1",
            "title": "Sharp Spectral Gap for Girth-Six Bipartite Graphs",
            "area": "math.CO",
            "statement": stmt_text,
            "resolution_criteria": "A complete proof pinning the exact constant c(k) for every integer k >= 3, or a counterexample family disproving the existence of a positive constant.",
            "neighbours": [neighbour],
            "candidate_id": "c-1"
        }),
        rev,
        "req-stmt",
    )?;
    let stmt_rec = stmt_rcpt["result"].clone();
    let stmt_digest = compute_statement_digest(&stmt_rec)?;
    rev = rev_of(&stmt_rcpt)?;

    // Seed decisive fulltext reading + literature search with complete coverage for both formulations.
    rev = rev_of(
        &store.mutate("seed.search", json!({}), rev, "seed-s", |tx| {
            tx.put_record(
                "work",
                "w-1",
                json!({"id": "w-1", "title": "Spectral gaps baseline"}),
            )?;
            tx.put_record(
                "literature_search",
                "ls-1",
                json!({
                        "id": "ls-1",
                        "profile": "research",
                        "purpose": "direct",
                        "question": stmt_text,
                        "queries": [stmt_text, neighbour],
                        "coverage": [
                            {"query": stmt_text, "kind": "complete", "inspected_count": 12},
                            {"query": neighbour, "kind": "complete", "inspected_count": 8}
                        ],
                        "responses": [],
                        "captured_at": "2026-12-08T12:00:00Z",
                        "found_work_ids": ["w-1"],
                        "verdict": "novel-confirmed",
                        "cited_work_ids": ["w-1"],
                        "impact": "baseline",
                    "gaps": [],
                    "dispositions": {"w-1": "relevant"}
                }),
            )?;
            tx.put_record(
                "fulltext_capture",
                "w-1",
                json!({
                    "id": "src-ft-w1",
                    "provider": "fulltext",
                    "requested_identifier": "w-1",
                    "status": "captured",
                    "text": ev_ref
                }),
            )?;
            Ok(json!({}))
        })?,
    )?;
    let rd_rcpt = record_reading(
        root,
        json!({
            "id": "rd-full-1",
            "version_id": "w-1",
            "depth": "fulltext",
            "note": "Confirms sharp threshold remains open.",
            "notes": make_seven_notes()
        }),
        rev,
        "req-rd-1",
    )?;
    let rd_digest = compute_canonical_digest(&rd_rcpt["result"])?;
    rev = rev_of(&rd_rcpt)?;

    // Attempt over normal limit (25 moves > 24) without extension_reason must fail.
    assert!(
        record_problem_attempt(
            root,
            json!({
                "id": "att-bad",
                "statement_id": "stmt-1",
                "kind": "literature",
                "solver": null,
                "literature": {"readings": [{"version_id": "w-1", "reading_id": "rd-full-1"}], "description": "checked spectral method"},
                "metrics": {"moves": 25, "runs": 1, "workers": 1, "timeout_seconds": 60},
                "outcomes": {"resolved": false, "footholds": [], "unresolved": [{"description": "non-backtracking step"}], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            rev,
            "req-att-bad",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("problem_attempt_extension_unexplained"))
    );
    rev = rev_of(&record_problem_attempt(
        root,
        json!({
            "id": "att-1",
            "statement_id": "stmt-1",
            "kind": "literature",
            "solver": null,
            "literature": {"readings": [{"version_id": "w-1", "reading_id": "rd-full-1"}], "description": "checked spectral method"},
            "metrics": {"moves": 10, "runs": 2, "workers": 1, "timeout_seconds": 120},
            "outcomes": {"resolved": false, "footholds": [], "unresolved": [{"description": "non-backtracking step"}], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        rev,
        "req-att-1",
    )?)?;

    // Openness export + forecast (`supported_open` possible, `already_solved` blocked since settling_work_id is null).
    let pkt_export = export_openness_packet(
        root,
        json!({
            "assignment_id": "asg-open-1",
            "reviewer_id": "open-rev-1",
            "minimum": {
                "searches": [
                    {"formulation": stmt_text, "search_id": "ls-1"},
                    {"formulation": neighbour, "search_id": "ls-1"}
                ],
                "reading_digests": [rd_digest],
                "settling_work_id": null,
                "duplicate_resolutions": [],
                "family_readings": [],
                "supporting_reading_digests": [],
                "results": []
            }
        }),
        None,
        false,
    )?;
    let minimum = pkt_export["packet"]["scientific_context"]["openness_minimum"].clone();
    let gaps = list_minimum_gaps(&minimum, stmt_text, &store.load_snapshot()?)?;
    let forecast = forecast_openness_outcomes(&gaps);
    assert_eq!(forecast["supported_open"], "possible");
    assert_eq!(forecast["already_solved"], "blocked");

    let packet_ref = pkt_export["artifact"].clone();
    let delivered_digests: Vec<String> = pkt_export["packet"]["evidence"]
        .as_array()
        .ok_or("missing evidence")?
        .iter()
        .filter_map(|e| e["digest"].as_str().map(str::to_string))
        .collect();
    let native_out = json!({
        "schema_version": 2,
        "subject_digest": pkt_export["packet"]["subject_digest"],
        "claim_digest": stmt_digest,
        "reviewer": "open-rev-1",
        "decision": "approve",
        "findings": {
            "statement": "clear",
            "assumptions": "explicit",
            "scope": "complete",
            "dependencies": "checked",
            "policy": "compliant",
            "openness": {
                "outcome": "supported_open",
                "statement_digest": stmt_digest,
                "evidence": delivered_digests,
                "searched_at": "2026-12-09",
                "coverage": "complete over both formulations",
                "reason": "baseline leaves exact threshold open",
                "minimum": minimum
            }
        }
    });
    let native_out_ref =
        artifacts.put_bytes(&serde_json::to_vec(&native_out)?, "application/json")?;
    rev = rev_of(&create_review_assignment(
        root,
        json!({
            "id": "asg-open-1",
            "route_id": "r-main",
            "dossier_id": "stmt-1",
            "role": "native_math",
            "reviewer_id": "open-rev-1",
            "author_id": "author-1",
            "context": {"native_packet": packet_ref}
        }),
        rev,
        "req-asg-open",
    )?)?;
    rev = rev_of(&record_review_run(
        root,
        json!({"id": "inv-open-1", "assignment_id": "asg-open-1", "status": "completed", "output": native_out_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
        rev,
        "req-inv-open",
    )?)?;
    let open_rcpt = record_problem_openness(root, "asg-open-1", rev, "req-open-1")?;
    assert_eq!(open_rcpt["result"]["outcome"], "supported_open");
    rev = rev_of(&open_rcpt)?;

    // Value accounts v2: reject expected-only paragraph, accept established entry.
    let long_mot = "M".repeat(110);
    let long_cur = "C".repeat(110);
    let long_chg = "R".repeat(110);
    let make_accounts = |rel_standing: &str| {
        json!({
            "answer": {"status": "none"},
            "answer_evidence": [],
            "boundaries": [{"id": "bnd-1", "text": "k >= 3"}],
            "explanatory_use": [{"id": "exp-1", "text": "expander design"}],
            "alternatives": [{"id": "alt-1", "neighbour": neighbour, "role": "other_assertion"}],
            "strength": [
                {"id": "str-1", "head": "range_of_instances", "text": "all k >= 3"},
                {"id": "str-2", "head": "constants", "text": "exact c(k)"},
                {"id": "str-3", "head": "exponents", "text": "linear"},
                {"id": "str-4", "head": "exactness", "text": "sharp"}
            ],
            "relations": [{"id": "rel-1", "kind": "strengthens", "standing": rel_standing, "refs": ["alt-1"]}],
            "refuted_conjectures": []
        })
    };
    assert!(
        record_problem_value(
            root,
            json!({
                "id": "val-bad",
                "statement_id": "stmt-1",
                "motivation": [{"text": long_mot, "evidence": [{"kind": "account", "id": "rel-1"}]}],
                "current_state": [{"text": long_cur, "evidence": [{"kind": "account", "id": "bnd-1"}]}],
                "changes_if_resolved": [{"text": long_chg, "evidence": [{"kind": "account", "id": "exp-1"}]}],
                "accounts": make_accounts("expected")
            }),
            rev,
            "val-bad",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("problem_value_expected_only"))
    );
    let val_rcpt = record_problem_value(
        root,
        json!({
            "id": "val-1",
            "statement_id": "stmt-1",
            "motivation": [{"text": long_mot, "evidence": [{"kind": "account", "id": "rel-1"}]}],
            "current_state": [{"text": long_cur, "evidence": [{"kind": "account", "id": "bnd-1"}]}],
            "changes_if_resolved": [{"text": long_chg, "evidence": [{"kind": "account", "id": "exp-1"}]}],
            "accounts": make_accounts("established")
        }),
        rev,
        "val-1",
    )?;
    assert_eq!(val_rcpt["result"]["accounts_version"], 2);
    rev = rev_of(&val_rcpt)?;

    // Self-assessment across all 13 rubric items.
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
    ] {
        items.insert(
            key.into(),
            json!({"evidence": [ev_ref], "note": "verified"}),
        );
    }
    rev = rev_of(&record_problem_assessment(
        root,
        json!({
            "id": "assess-1",
            "statement_id": "stmt-1",
            "grades": make_passing_grades("E-F", 2, 1),
            "items": items,
            "primary": {"ground": "B1", "criterion": "V1"}
        }),
        rev,
        "req-assess",
    )?)?;

    // Two independent result reviews that both mark the carried foreign objection resolved.
    for (idx, reviewer) in ["res-rev-1", "res-rev-2"].iter().enumerate() {
        let aid = format!("asg-res-{}", idx + 1);
        let iid = format!("inv-res-{}", idx + 1);
        let vid = format!("vr-res-{}", idx + 1);
        rev = rev_of(&create_review_assignment(
            root,
            json!({"id": aid, "route_id": "r-main", "dossier_id": "stmt-1", "role": "result", "reviewer_id": reviewer, "author_id": "author-1", "context": {}}),
            rev,
            &format!("req-{aid}"),
        )?)?;
        rev = rev_of(&record_review_run(
            root,
            json!({"id": iid, "assignment_id": aid, "status": "completed", "output": ev_ref, "usage": {}, "context_evidence": make_verified_http_context_evidence()}),
            rev,
            &format!("req-{iid}"),
        )?)?;
        rev = rev_of(&record_value_review(
            root,
            json!({
                "id": vid,
                "dossier_id": "stmt-1",
                "assignment_id": aid,
                "stage": "result",
                "bar_ids": ["vr-bar-1", "vr-bar-2"],
                "support": "strong",
                "value": {
                    "status": "sufficient",
                    "objective_adequacy": "adequate",
                    "method_adequacy": "adequate",
                    "assurances": make_all_passed_problem_assurances(),
                    "objection_findings": [{"id": "old-obj@origin:prior-ws", "status": "resolved"}]
                },
                "grades": make_passing_grades("E-F", 2, 2),
                "objections": [],
                "limitations": []
            }),
            rev,
            &format!("req-{vid}"),
        )?)?;
    }

    // Silence unused import warning by exercising a non-binding check or quick adjudication record.
    let _ = record_review_adjudication;

    // Decision "post" succeeds, readiness & `gate post` report ready, export stays under final/problem/exports/.
    let _dec = record_problem_decision(
        root,
        json!({
            "id": "dec-post",
            "action": "post",
            "bar_review_ids": ["vr-bar-1", "vr-bar-2"],
            "review_ids": ["vr-res-1", "vr-res-2"],
            "reason": "all requirements met"
        }),
        rev,
        "req-dec",
    )?;
    let readiness = assess_problem_post_readiness(root)?;
    assert_eq!(readiness["ready"], true, "readiness: {readiness}");
    assert_eq!(readiness["milestone"], "value");
    assert_eq!(evaluate_research_gate(root, "post")?["ready"], true);

    assert!(export_problem_bundle(root, Some(&root.join("outside"))).is_err());
    let exported = export_problem_bundle(root, Some(&root.join("final/problem/exports/v1")))?;
    assert_eq!(exported["export_digest"].as_str().map(str::len), Some(64));
    Ok(())
}
