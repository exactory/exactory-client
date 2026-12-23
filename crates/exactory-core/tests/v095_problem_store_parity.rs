use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{FulltextOrigin, acquire_work, import_fulltext_file};
use exactory_core::check::RegistryEndpoints;
use exactory_core::error::CoreError;
use exactory_core::math_preflight::{build_expected_math_renderer, check_math_page};
use exactory_core::problem::{
    compute_statement_digest, export_problem_bundle_with_kind, init_problem_workspace,
    record_form_outcome, record_forming_call, record_problem_assessment, record_problem_candidate,
    record_problem_post_external, record_problem_post_fact, record_problem_statement,
    record_problem_value,
};
use exactory_core::research::{record_literature_search, record_reading, record_reading_batch};
use exactory_core::review::{
    PROBLEM_REVIEW_PROTOCOL, PROBLEM_REVIEW_PROTOCOL_V6, build_strategy_packet,
};
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn extract_revision(receipt: &Value) -> Result<u64, Box<dyn Error>> {
    Ok(receipt["revision"]
        .as_u64()
        .ok_or("missing integer revision in receipt")?)
}

fn make_seven_notes() -> Value {
    json!({
        "problem": {"status": "present", "text": "Defines the exact threshold problem."},
        "claims": {"status": "present", "text": "Proves a partial upper bound."},
        "assumptions": {"status": "present", "text": "Assumes finite-dimensional setup."},
        "methods": {"status": "present", "text": "Uses spectral estimates."},
        "evidence": {"status": "present", "text": "Theorem 1 and Lemma 3."},
        "limitations": {"status": "present", "text": "Leaves the critical exponent open."},
        "relevance": {"status": "present", "text": "Direct comparator for candidate selection."}
    })
}

fn make_fulltext_origin() -> FulltextOrigin {
    FulltextOrigin {
        saved_by: "tester".into(),
        obtained_from: "https://arxiv.org/pdf/2609.15567v1".into(),
        obtained_at: "2026-12-09T18:00:00Z".into(),
        statement: "Saved local plain-text extraction from preprint PDF.".into(),
    }
}

fn make_statement_payload(id: &str, statement: &str) -> Value {
    json!({
        "id": id,
        "title": "Critical Irrationality Threshold for Square-Root Products",
        "area": "math.NT",
        "statement": statement,
        "resolution_criteria": "Provide a complete proof of the threshold inequality for all integers n >= 2 or construct an explicit counterexample."
    })
}

fn make_value_payload(id: &str, statement_id: &str, relation_field: &str) -> Value {
    let mut relation = serde_json::Map::new();
    relation.insert("id".into(), json!("rel-1"));
    relation.insert(relation_field.into(), json!("implies"));
    relation.insert("standing".into(), json!("expected"));
    json!({
        "id": id,
        "statement_id": statement_id,
        "open_item": "Exact constant at the boundary remains open in the cited literature.",
        "tie": "Resolves the gap between the linear upper bound and logarithmic lower bound.",
        "change_at_item": "Separates sharp growth from weak asymptotic growth.",
        "attempt_entry": "Direct inductive coupling fails at the boundary exponent.",
        "why_unasked": "Prior papers worked only with uniformly bounded ratios.",
        "compared_with": ["alt-none"],
        "accounts": {
            "answer": {"id": "ans", "status": "none", "text": null, "evidence_ids": []},
            "answer_evidence": [
                {
                    "id": "ev-ref",
                    "evidence": [{"kind": "reading", "version_id": "arxiv:2609.15567v1", "reading_id": "rd-1"}]
                }
            ],
            "boundaries": [],
            "explanatory_use": [{"id": "use-1", "fact": "Explains sharp boundary.", "evidence_ids": []}],
            "alternatives": [],
            "strength": [
                {"id": "s-1", "head": "range_of_instances", "description": "All integers n >= 2."},
                {"id": "s-2", "head": "constants", "description": "Leading constant 1."},
                {"id": "s-3", "head": "exponents", "description": "Critical exponent 1/2."},
                {"id": "s-4", "head": "exactness", "description": "No hidden asymptotic slack."}
            ],
            "relations": [Value::Object(relation)],
            "refuted_conjectures": [
                {"id": "ref-1", "statement": "Naive bound with exponent 1 fails at n = 4."}
            ],
            "replacement": [
                {"id": "rep-1", "refuted_id": "ref-1", "form_id": null, "evidence_ids": ["ev-ref"], "account": "Replaces the refuted exponent with the sharp boundary."}
            ]
        },
        "motivation": [
            {
                "text": "The sharp constant determines whether the product sequence stays irrational across every admissible growth rate studied in the literature.",
                "evidence": [{"kind": "account", "id": "use-1"}]
            }
        ],
        "current_state": [
            {
                "text": "Existing results settle only strictly faster growth regimes and leave the critical boundary exponent unresolved for infinite families.",
                "evidence": [{"kind": "account", "id": "use-1"}]
            }
        ],
        "changes_if_resolved": [
            {
                "text": "A proof establishes the sharp irrationality threshold across every admissible growth rate, while a counterexample locates the exact failure regime.",
                "evidence": [{"kind": "account", "id": "use-1"}]
            }
        ]
    })
}

fn init_default_problem(root: &Path) -> Result<u64, Box<dyn Error>> {
    let rcpt = init_problem_workspace(
        root,
        json!({
            "slug": "sqrt-threshold",
            "area": "math.NT",
            "field": "number theory",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?;
    extract_revision(&rcpt)
}

#[test]
fn record_problem_statement_preserves_statement_details_in_record_digest_and_export()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let rev = init_default_problem(ws.path())?;
    let box_text = "Does every strictly increasing sequence of positive integers with bounded ratio satisfy the sharp square-root irrationality inequality?";
    let details_text =
        "Definitions: here the ratio bound means a_{n+1} / a_n <= 2 for every n >= 1.";
    let combined = format!("{box_text}\n\n---\n\n{details_text}");

    let rcpt = record_problem_statement(
        ws.path(),
        make_statement_payload("stmt-1", &combined),
        rev,
        "req-stmt-1",
    )?;
    let stored = &rcpt["result"];
    assert_eq!(stored["statement"], box_text);
    assert_eq!(stored["statement_details"], details_text);

    let legacy_record = json!({
        "statement": box_text,
        "resolution_criteria": stored["resolution_criteria"],
    });
    let expected_legacy_digest = compute_canonical_digest(&legacy_record)?;
    assert_eq!(
        compute_statement_digest(&legacy_record)?,
        expected_legacy_digest
    );
    assert_ne!(
        stored["statement_digest"].as_str(),
        Some(expected_legacy_digest.as_str()),
        "statement_digest must change when statement_details is present"
    );

    let export_rcpt = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    let dest = Path::new(
        export_rcpt["destination"]
            .as_str()
            .ok_or("no destination")?,
    );
    let exported_stmt: Value =
        serde_json::from_str(&fs::read_to_string(dest.join("statement.json"))?)?;
    assert_eq!(exported_stmt["statement_details"], details_text);
    assert_eq!(
        export_rcpt["manifest"]["statement_digest"],
        stored["statement_digest"]
    );

    let rev2 = extract_revision(&rcpt)?;
    let mut both = make_statement_payload("stmt-both", &combined);
    both["statement_details"] = json!("Duplicate details");
    assert!(record_problem_statement(ws.path(), both, rev2, "req-stmt-both").is_err());

    let mut separate = make_statement_payload("stmt-sep", box_text);
    separate["statement_details"] = json!(details_text);
    let sep_rcpt = record_problem_statement(ws.path(), separate, rev2, "req-stmt-sep")?;
    assert_eq!(sep_rcpt["result"]["statement_details"], details_text);
    assert_eq!(
        sep_rcpt["result"]["statement_digest"],
        stored["statement_digest"]
    );
    Ok(())
}

#[test]
fn import_fulltext_accepts_all_canonical_acquire_prefixes() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let file_path = ws.path().join("paper.txt");
    fs::write(&file_path, "Plain UTF-8 full text body.")?;
    let origin = make_fulltext_origin();
    let mut rev = 0;

    for (idx, identifier) in [
        "arxiv:2609.15567v1",
        "arxiv:2609.15567",
        "crossref:10.1090/s0002-9939-1972-0299662-4",
        "datacite:10.5281/zenodo.7",
        "doi:10.5281/zenodo.7",
        "openalex:W1234567890",
        "url:https://example.org/paper.txt",
    ]
    .iter()
    .enumerate()
    {
        let rcpt = import_fulltext_file(
            ws.path(),
            identifier,
            &file_path,
            &origin,
            &format!("req-imp-{idx}"),
            rev,
        )?;
        assert_eq!(rcpt["result"]["requested_identifier"], *identifier);
        rev = extract_revision(&rcpt)?;
    }

    for (idx, bad_id) in ["arxiv:", "crossref:   ", "unknown:123"].iter().enumerate() {
        assert!(
            import_fulltext_file(
                ws.path(),
                bad_id,
                &file_path,
                &origin,
                &format!("req-bad-{idx}"),
                rev,
            )
            .is_err(),
            "expected rejection for identifier '{bad_id}'"
        );
    }
    Ok(())
}

#[test]
fn record_reading_and_batch_require_fulltext_capture_and_allow_metadata_only()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let _ = store.load_snapshot()?;
    let mut rev = 0;

    let missing_err = record_reading(
        ws.path(),
        json!({
            "id": "rd-missing",
            "version_id": "arxiv:2609.15567v1",
            "depth": "fulltext",
            "note": "Should fail without capture.",
            "notes": make_seven_notes()
        }),
        rev,
        "req-rd-missing",
    )
    .err()
    .ok_or("expected fulltext reading without capture to fail")?;
    assert!(
        missing_err.to_string().contains("fulltext_capture_missing"),
        "unexpected error: {missing_err}"
    );

    let batch_err = record_reading_batch(
        ws.path(),
        json!({
            "id": "rb-missing",
            "depth": "fulltext",
            "items": [{
                "version_id": "arxiv:2609.15567v1",
                "note": "Should fail without capture.",
                "notes": make_seven_notes()
            }]
        }),
        rev,
        "req-rb-missing",
    )
    .err()
    .ok_or("expected fulltext batch reading without capture to fail")?;
    assert!(
        batch_err.to_string().contains("fulltext_capture_missing"),
        "unexpected batch error: {batch_err}"
    );

    let meta_rcpt = record_reading(
        ws.path(),
        json!({
            "id": "rd-meta",
            "version_id": "crossref:10.1000/no-abstract",
            "depth": "metadata_only",
            "note": "Publisher exposes metadata without abstract.",
            "notes": make_seven_notes()
        }),
        rev,
        "req-rd-meta",
    )?;
    assert_eq!(meta_rcpt["result"]["depth"], "metadata_only");
    rev = extract_revision(&meta_rcpt)?;

    let file_path = ws.path().join("paper.txt");
    fs::write(&file_path, "Complete article text.")?;
    let imp_rcpt = import_fulltext_file(
        ws.path(),
        "arxiv:2609.15567v1",
        &file_path,
        &make_fulltext_origin(),
        "req-imp-ft",
        rev,
    )?;
    rev = extract_revision(&imp_rcpt)?;

    let ok_rd = record_reading(
        ws.path(),
        json!({
            "id": "rd-full",
            "version_id": "arxiv:2609.15567v1",
            "depth": "fulltext",
            "note": "Read full captured text.",
            "notes": make_seven_notes()
        }),
        rev,
        "req-rd-full",
    )?;
    rev = extract_revision(&ok_rd)?;

    let ok_batch = record_reading_batch(
        ws.path(),
        json!({
            "id": "rb-full",
            "depth": "fulltext",
            "items": [{
                "version_id": "arxiv:2609.15567v1",
                "note": "Batch fulltext read.",
                "notes": make_seven_notes()
            }]
        }),
        rev,
        "req-rb-full",
    )?;
    assert_eq!(ok_batch["result"]["count"], 1);
    Ok(())
}

#[test]
fn record_literature_search_defaults_omitted_gaps_to_empty_array() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let _ = ResearchStore::open(ws.path(), true)?;

    let rcpt = record_literature_search(
        ws.path(),
        json!({
            "id": "search-1",
            "profile": "research",
            "purpose": "direct",
            "question": "Is the sharp constant already proved?",
            "queries": ["sharp constant square root product"],
            "responses": [],
            "captured_at": "2026-12-09T18:00:00Z",
            "found_work_ids": [],
            "verdict": "novel-confirmed",
            "cited_work_ids": [],
            "impact": "No match found.",
            "dispositions": {}
        }),
        0,
        "req-search-1",
    )?;
    assert_eq!(rcpt["result"]["gaps"], json!([]));

    let rev = extract_revision(&rcpt)?;
    assert!(
        record_literature_search(
            ws.path(),
            json!({
                "id": "search-bad",
                "profile": "research",
                "purpose": "direct",
                "question": "Invalid gaps type.",
                "queries": ["q"],
                "responses": [],
                "captured_at": "2026-12-09T18:00:00Z",
                "found_work_ids": [],
                "verdict": "novel-confirmed",
                "cited_work_ids": [],
                "impact": "none",
                "gaps": "not-an-array",
                "dispositions": {}
            }),
            rev,
            "req-search-bad",
        )
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn acquire_work_fails_on_non_2xx_without_mutating_store() -> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/works/10.1090%2Fmissing"))
        .respond_with(ResponseTemplate::new(404).set_body_string("Resource not found."))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/dois/10.1090%2Fmissing"))
        .respond_with(ResponseTemplate::new(404).set_body_string("DOI not found."))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .respond_with(ResponseTemplate::new(429).set_body_string("Rate limit exceeded"))
        .mount(&server)
        .await;

    let endpoints = RegistryEndpoints {
        crossref_base: server.uri(),
        datacite_base: server.uri(),
        arxiv_base: server.uri(),
        openalex_base: server.uri(),
        pubmed_base: server.uri(),
        default_pace_ms: 0,
        arxiv_pace_ms: 0,
        ..Default::default()
    };
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;

    let crossref_err = acquire_work(
        ws.path(),
        "crossref",
        "10.1090/missing",
        "req-cr-404",
        0,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected HTTP 404 acquisition to fail")?;
    assert!(matches!(crossref_err, CoreError::Http { status: 404, .. }));

    let arxiv_err = acquire_work(
        ws.path(),
        "arxiv",
        "2609.15567v1",
        "req-ax-429",
        0,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected HTTP 429 acquisition to fail")?;
    assert!(matches!(arxiv_err, CoreError::Http { status: 429, .. }));

    let snap = store.load_snapshot()?;
    assert_eq!(snap.revision, 0);
    assert!(snap.list_kind("source").is_empty());
    assert!(snap.list_kind("work").is_empty());
    Ok(())
}

fn init_problem_with_protocol(root: &Path, protocol: &str) -> Result<u64, Box<dyn Error>> {
    let rcpt = init_problem_workspace(
        root,
        json!({
            "slug": "sqrt-threshold",
            "area": "math.NT",
            "field": "number theory",
            "authors": ["author-1"],
            "review_protocol": protocol
        }),
        0,
        "req-init",
    )?;
    extract_revision(&rcpt)
}

#[test]
fn init_problem_workspace_defaults_to_v7_and_slate_strips_self_grades() -> Result<(), Box<dyn Error>>
{
    let ws = tempdir()?;
    let rev = init_default_problem(ws.path())?;
    let bar_pkt = build_strategy_packet(ws.path(), Some("problem"), "bar", "bar-rev-1", json!({}))?;
    assert_eq!(
        bar_pkt["protocol"],
        exactory_core::problem::PROBLEM_REVIEW_PROTOCOL_V8
    );

    let missing_v6 = record_problem_candidate(
        ws.path(),
        json!({
            "id": "cand-no-v6",
            "statement": "Test candidate missing v6 fields.",
            "source": {"kind": "literature", "reference": "Survey A"},
            "disposition": {"status": "open"},
            "potential": {"priority": 1, "readiness": "fail", "significance": {"B1": 2, "B2": 1}}
        }),
        rev,
        "req-cand-no-v6",
    )
    .err()
    .ok_or("expected v6 candidate check to reject missing fields by default")?;
    assert!(missing_v6.to_string().contains("problem_v6_field_missing"));

    let _ = record_problem_candidate(
        ws.path(),
        json!({
            "id": "cand-1",
            "statement": "Test candidate with self-grade metadata.",
            "source": {
                "kind": "literature",
                "reference": "Survey A",
                "evidence": [{"kind": "reading", "version_id": "arxiv:2609.15567v1", "reading_id": "rd-1"}]
            },
            "notes": "PRIVATE AUTHOR BIAS",
            "disposition": {"status": "deferred"},
            "potential": {"priority": 1, "readiness": "fail", "significance": {"B1": 1, "B2": 1}},
            "readiness": "fail",
            "nearest_statements": ["Theorem 2.1 of Survey A"],
            "open_item": "Section 4 asks for the threshold constant.",
            "expected_tie": "Author thinks cand-1 loses to cand-2."
        }),
        rev,
        "req-cand-1",
    )?;

    let slate_pkt = build_strategy_packet(
        ws.path(),
        Some("problem"),
        "slate",
        "slate-rev-1",
        json!({}),
    )?;
    let cand_obj = slate_pkt["candidates"][0]
        .as_object()
        .ok_or("expected candidate object in slate packet")?;
    for forbidden in [
        "notes",
        "disposition",
        "potential",
        "readiness",
        "expected_tie",
    ] {
        assert!(
            !cand_obj.contains_key(forbidden),
            "blind slate candidate leaked '{forbidden}': {cand_obj:?}"
        );
    }

    let legacy_ws = tempdir()?;
    let _ = init_problem_workspace(
        legacy_ws.path(),
        json!({
            "slug": "legacy-v5",
            "area": "math.NT",
            "field": "number theory",
            "authors": ["author-1"],
            "review_protocol": PROBLEM_REVIEW_PROTOCOL
        }),
        0,
        "req-init-v5",
    )?;
    let legacy_bar = build_strategy_packet(
        legacy_ws.path(),
        Some("problem"),
        "bar",
        "bar-rev-1",
        json!({}),
    )?;
    assert_eq!(legacy_bar["protocol"], PROBLEM_REVIEW_PROTOCOL);
    Ok(())
}

#[test]
fn problem_evidence_relation_field_and_revision_order_export_work() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem_with_protocol(ws.path(), PROBLEM_REVIEW_PROTOCOL_V6)?;
    let box_text = "Does every strictly increasing sequence of positive integers with bounded ratio satisfy the sharp square-root irrationality inequality?";
    let fc_rcpt = record_forming_call(
        ws.path(),
        json!({
            "id": "fc-1",
            "move": {"kind": "direct", "description": "Seed forming call"},
            "amounts": {"forms": 1},
            "forms": [{"id": "form-1", "purpose": {"kind": "expected_statement"}}],
            "stopping_reason": "Seeded test form",
            "performer": {"kind": "session"}
        }),
        rev,
        "req-fc-1",
    )?;
    rev = extract_revision(&fc_rcpt)?;

    let fo_rcpt = record_form_outcome(
        ws.path(),
        json!({
            "id": "fo-1",
            "form_id": "form-1",
            "target": {"kind": "form", "id": "form-1"},
            "reason": "Established by full reading record reference.",
            "standing": "found_in_literature",
            "disposition": "set_aside",
            "evidence": [{"kind": "record", "record_kind": "reading", "id": "rd-1"}]
        }),
        rev,
        "req-fo-1",
    )?;
    rev = extract_revision(&fo_rcpt)?;

    assert!(
        record_problem_candidate(
            ws.path(),
            json!({
                "id": "cand-bad-ev",
                "statement": "Candidate with identifier-less reading evidence.",
                "source": {"kind": "literature", "evidence": [{"kind": "reading"}]},
                "disposition": {"status": "open"},
                "potential": {"priority": 1, "readiness": "pass", "significance": {"B1": 2}},
                "nearest_statements": ["S1"],
                "open_item": "O1",
                "expected_tie": "T1"
            }),
            rev,
            "req-cand-bad-ev",
        )
        .is_err()
    );

    let stmt_rcpt = record_problem_statement(
        ws.path(),
        make_statement_payload("stmt-1", box_text),
        rev,
        "req-stmt",
    )?;
    rev = extract_revision(&stmt_rcpt)?;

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
            json!({
                "note": "Grounded in fulltext reading.",
                "evidence": [{"kind": "reading", "version_id": "arxiv:2609.15567v1", "reading_id": "rd-1"}]
            }),
        );
    }
    let assess_rcpt = record_problem_assessment(
        ws.path(),
        json!({
            "id": "assess-1",
            "statement_id": "stmt-1",
            "grades": {
                "admission": {
                    "A1": "pass", "A2": "pass", "A3": "pass", "A4": "pass",
                    "A5": "pass", "A6": "pass", "A7": "pass"
                },
                "significance": {"B1": 2, "B2": 1},
                "priority": 2,
                "attempt": "pass",
                "accessibility": "E-F",
                "calibration": "pass"
            },
            "items": Value::Object(items),
            "primary": {"ground": "B1", "criterion": "V1"}
        }),
        rev,
        "req-assess",
    )?;
    rev = extract_revision(&assess_rcpt)?;

    let v2_rcpt = record_problem_value(
        ws.path(),
        make_value_payload("val-2", "stmt-1", "relation"),
        rev,
        "req-val-2",
    )?;
    rev = extract_revision(&v2_rcpt)?;

    let mut conflicting = make_value_payload("val-conflict", "stmt-1", "relation");
    conflicting["accounts"]["relations"][0]["kind"] = json!("generalizes");
    assert!(record_problem_value(ws.path(), conflicting, rev, "req-val-conflict").is_err());

    let v10_rcpt = record_problem_value(
        ws.path(),
        make_value_payload("val-10", "stmt-1", "kind"),
        rev,
        "req-val-10",
    )?;
    rev = extract_revision(&v10_rcpt)?;

    let export_rcpt = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    let dest = Path::new(
        export_rcpt["destination"]
            .as_str()
            .ok_or("no destination")?,
    );
    let exported_val: Value = serde_json::from_str(&fs::read_to_string(dest.join("value.json"))?)?;
    assert_eq!(
        exported_val["id"], "val-10",
        "export must pick the latest problem_value by event revision, not lexicographic key"
    );

    let post_rcpt = record_problem_post_external(
        ws.path(),
        json!({
            "id": "post-1",
            "problem_id": "00000000-0000-0000-0000-000000000001",
            "statement_id": "stmt-1",
            "statement_digest": stmt_rcpt["result"]["statement_digest"],
            "export_digest": export_rcpt["export_digest"],
            "export_directory": dest.display().to_string(),
            "url": "https://www.exactory.ai/math/00000000-0000-0000-0000-000000000001",
            "posted_at": "2026-12-09T19:00:00Z",
            "reason": "owner override test",
            "evidence": [{"kind": "record", "record_kind": "reading", "id": "rd-1"}]
        }),
        rev,
        "req-post-1",
    )?;
    rev = extract_revision(&post_rcpt)?;

    let fact_rcpt = record_problem_post_fact(
        ws.path(),
        json!({
            "id": "fact-1",
            "post_id": "post-1",
            "fact": "Follow-up computation verified small cases up to n = 50.",
            "date": "2026-12-09",
            "bears_on": {"kind": "statement"},
            "source": {"kind": "computation", "id": "comp-50"}
        }),
        rev,
        "req-fact-1",
    )?;
    assert_eq!(fact_rcpt["result"]["id"], "fact-1");
    Ok(())
}

#[test]
fn check_math_page_css_warnings_describe_offline_skip_without_false_hiding_claim()
-> Result<(), Box<dyn Error>> {
    let receipt = json!({
        "renderer": build_expected_math_renderer(),
        "payload": {
            "title": "Sample Problem",
            "area": "math.CO",
            "statement": "Let x > 0.",
            "motivation": "M",
            "currentState": "C",
            "resolutionCriteria": "R",
            "citations": []
        },
        "preflight": {
            "fields": {
                "statement": {"present": true, "formulas": []},
                "statementDetails": {"present": false, "formulas": []},
                "motivation": {"present": true, "formulas": []},
                "currentState": {"present": true, "formulas": []},
                "resolutionCriteria": {"present": true, "formulas": []}
            }
        }
    });
    let html = r#"<!doctype html><html><head><link rel="stylesheet" href="/_next/static/a.css"><style>@layer base { body { color: black; } }</style></head><body><article data-math-problem-id="p1" data-math-renderer='{"katex_version":"0.18.4","options":{"maxSize":10,"throwOnError":false,"trust":false},"tokenizer":"exactory-math-text-v1"}'><h1>Sample Problem</h1><div data-math-field="statement">Let x &gt; 0.</div><div data-math-field="motivation">M</div><div data-math-field="currentState">C</div><div data-math-field="resolutionCriteria">R</div></article></body></html>"#;
    let check = check_math_page(html, "p1", &receipt)?;
    assert!(
        check.errors.is_empty(),
        "unexpected errors: {:?}",
        check.errors
    );
    assert_eq!(check.css_warnings.len(), 2);
    assert!(
        check.css_warnings[0].contains("skipped")
            && check.css_warnings[0].contains("does not indicate hidden problem content"),
        "unexpected linked-stylesheet warning: {}",
        check.css_warnings[0]
    );
    assert!(
        !check.css_warnings[1].contains("unsupported or hiding CSS"),
        "unexpected parser-subset warning wording: {}",
        check.css_warnings[1]
    );
    Ok(())
}
