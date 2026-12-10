use std::error::Error;
use std::fs;

use exactory_core::acquisition::{FulltextOrigin, import_fulltext_file};
use exactory_core::assets::lookup_research_cli_example;
use exactory_core::problem::{
    add_problem_area, assess_problem_post_readiness, compute_statement_digest,
    export_problem_bundle_with_kind, init_problem_workspace, record_form_outcome,
    record_forming_call, record_problem_assessment, record_problem_attempt,
    record_problem_candidate, record_problem_post_external, record_problem_post_fact,
    record_problem_report, record_problem_statement, record_problem_value,
};
use exactory_core::research::{
    check_store_records, compute_workspace_status, record_literature_search, record_reading,
    record_reading_batch, require_fulltext,
};
use exactory_core::review::{register_review_route, request_or_release_review_stop};
use exactory_core::store::ResearchStore;
use serde_json::{Value, json};
use tempfile::tempdir;

fn load_example(operation: &str) -> Result<Value, Box<dyn Error>> {
    lookup_research_cli_example(operation)?
        .ok_or_else(|| format!("missing CLI example '{operation}'").into())
}

fn extract_rev(receipt: &Value) -> Result<u64, Box<dyn Error>> {
    receipt["revision"]
        .as_u64()
        .ok_or_else(|| format!("missing revision in {receipt}").into())
}

#[test]
fn research_and_problem_examples_pass_live_v6_validators() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let init_payload = load_example("problem-init")?;
    let mut rev = extract_rev(&init_problem_workspace(
        ws.path(),
        init_payload,
        0,
        "req-init",
    )?)?;

    rev = extract_rev(&add_problem_area(
        ws.path(),
        load_example("problem-area")?,
        rev,
        "req-area",
    )?)?;

    // Import fulltext fixture so full-reading-1 matches referenced records/examples.
    let paper_path = ws.path().join("paper.txt");
    fs::write(
        &paper_path,
        "Sample open-problem survey text establishing finite bounds.\n",
    )?;
    let _ = import_fulltext_file(
        ws.path(),
        "arxiv:2501.00001v1",
        &paper_path,
        &FulltextOrigin {
            saved_by: "tester".into(),
            obtained_from: "https://arxiv.org/abs/2501.00001".into(),
            obtained_at: "2026-12-09T00:00:00Z".into(),
            statement: "Contract test fixture.".into(),
        },
        "req-ft",
        rev,
    )?;
    rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;

    // 1. read example passes directly (only adding a second id matching downstream refs).
    let read_example = load_example("read")?;
    rev = extract_rev(&record_reading(
        ws.path(),
        read_example.clone(),
        rev,
        "req-read-1",
    )?)?;
    let mut full_reading = read_example;
    full_reading["id"] = json!("full-reading-1");
    full_reading["version_id"] = json!("arxiv:2501.00001v1");
    full_reading["depth"] = json!("fulltext");
    rev = extract_rev(&record_reading(
        ws.path(),
        full_reading,
        rev,
        "req-read-full",
    )?)?;
    let full_reading_digest = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .records["reading"]["full-reading-1"]
        .digest
        .clone();

    // 2. read-batch example.
    rev = extract_rev(&record_reading_batch(
        ws.path(),
        load_example("read-batch")?,
        rev,
        "req-read-batch",
    )?)?;

    // 3. search example.
    rev = extract_rev(&record_literature_search(
        ws.path(),
        load_example("search")?,
        rev,
        "req-search",
    )?)?;

    // 4. require-fulltext example.
    rev = extract_rev(&require_fulltext(
        ws.path(),
        load_example("require-fulltext")?,
        rev,
        "req-reqft",
    )?)?;

    // 5. forming example (substituting the committed reading digest only).
    let mut forming = load_example("forming")?;
    if let Some(grounds) = forming
        .pointer_mut("/forms/0/grounds")
        .and_then(Value::as_array_mut)
    {
        for entry in grounds {
            if entry.get("kind").and_then(Value::as_str) == Some("record")
                && entry.get("id").and_then(Value::as_str) == Some("full-reading-1")
            {
                entry["digest"] = json!(full_reading_digest);
            }
        }
    }
    rev = extract_rev(&record_forming_call(
        ws.path(),
        forming,
        rev,
        "req-forming",
    )?)?;

    // 6. form-outcome example (and close form later before report).
    rev = extract_rev(&record_form_outcome(
        ws.path(),
        load_example("form-outcome")?,
        rev,
        "req-outcome",
    )?)?;

    // 7. problem-candidate example under default exactory-problem-review-v6.
    let mut candidate = load_example("problem-candidate")?;
    candidate["source"]["evidence"][0]["digest"] = json!(full_reading_digest);
    rev = extract_rev(&record_problem_candidate(
        ws.path(),
        candidate,
        rev,
        "req-candidate",
    )?)?;

    // 8. problem-statement example.
    let stmt_rcpt = record_problem_statement(
        ws.path(),
        load_example("problem-statement")?,
        rev,
        "req-statement",
    )?;
    rev = extract_rev(&stmt_rcpt)?;
    let stmt_digest = compute_statement_digest(&stmt_rcpt["result"])?;

    // 9. problem-attempt-literature example (substituting reading_id to committed full-reading-1).
    let mut attempt_lit = load_example("problem-attempt-literature")?;
    attempt_lit["literature"]["readings"][0]["reading_id"] = json!("full-reading-1");
    rev = extract_rev(&record_problem_attempt(
        ws.path(),
        attempt_lit,
        rev,
        "req-attempt-lit",
    )?)?;

    // 10. problem-value example under default exactory-problem-review-v6.
    let value_example = load_example("problem-value")?;
    assert_eq!(value_example["accounts_version"], json!(2));
    assert!(
        value_example["accounts"]["replacement"].is_array(),
        "problem-value example should include accounts.replacement array"
    );
    rev = extract_rev(&record_problem_value(
        ws.path(),
        value_example,
        rev,
        "req-value",
    )?)?;

    // 11. problem-assessment example.
    rev = extract_rev(&record_problem_assessment(
        ws.path(),
        load_example("problem-assessment")?,
        rev,
        "req-assessment",
    )?)?;

    // 12. problem-post-external example (substituting statement_digest to match current statement).
    let mut post_ext = load_example("problem-post-external")?;
    post_ext["statement_digest"] = json!(stmt_digest);
    rev = extract_rev(&record_problem_post_external(
        ws.path(),
        post_ext,
        rev,
        "req-post-ext",
    )?)?;

    // 13. problem-post-fact example (substituting stored reading digest).
    let mut post_fact = load_example("problem-post-fact")?;
    post_fact["source"]["id"] = json!("full-reading-1");
    post_fact["source"]["digest"] = json!(full_reading_digest);
    rev = extract_rev(&record_problem_post_fact(
        ws.path(),
        post_fact,
        rev,
        "req-post-fact",
    )?)?;

    // Close open form-1 before testing problem-report example.
    let mut close_outcome = load_example("form-outcome")?;
    close_outcome["id"] = json!("outcome-close");
    close_outcome["disposition"] = json!("taken_up_as_candidate");
    close_outcome["candidate_id"] = json!("problem-candidate-1");
    rev = extract_rev(&record_form_outcome(
        ws.path(),
        close_outcome,
        rev,
        "req-outcome-close",
    )?)?;

    // 14. problem-report example.
    rev = extract_rev(&record_problem_report(
        ws.path(),
        load_example("problem-report")?,
        rev,
        "req-report",
    )?)?;

    // 15. review-route and review-stop examples.
    rev = extract_rev(&register_review_route(
        ws.path(),
        load_example("review-route")?,
        rev,
        "req-route",
    )?)?;
    let _ = extract_rev(&request_or_release_review_stop(
        ws.path(),
        load_example("review-stop")?,
        rev,
        "req-stop",
    )?)?;
    Ok(())
}

#[test]
fn invalid_disposition_and_replacement_evidence_errors_list_accepted_values_and_schemas()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = extract_rev(&init_problem_workspace(
        ws.path(),
        json!({
            "slug": "enum-errors",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?)?;

    let disp_err = record_literature_search(
        ws.path(),
        json!({
            "id": "s-1",
            "profile": "research",
            "purpose": "direct",
            "question": "What is known?",
            "queries": ["q1"],
            "responses": [],
            "captured_at": "2026-12-09T00:00:00Z",
            "found_work_ids": ["arxiv:2501.00001v1"],
            "verdict": "novel-confirmed",
            "cited_work_ids": [],
            "impact": "None.",
            "gaps": [],
            "dispositions": {"arxiv:2501.00001v1": "bogus_status"}
        }),
        rev,
        "req-s1",
    )
    .err()
    .ok_or("expected invalid disposition error")?;
    let disp_msg = disp_err.to_string();
    assert!(disp_msg.contains("relevant"), "{disp_msg}");
    assert!(disp_msg.contains("out_of_scope"), "{disp_msg}");
    assert!(disp_msg.contains("contradictory"), "{disp_msg}");

    let src_err = record_problem_candidate(
        ws.path(),
        json!({
            "id": "cand-bad",
            "statement": "Does a bound hold?",
            "source": {"kind": "bogus_source", "reference": "none"},
            "potential": {"significance": {"B1": 2, "B2": 0}, "priority": 2, "readiness": "pass"},
            "disposition": {"status": "open"}
        }),
        rev,
        "req-cand-bad",
    )
    .err()
    .ok_or("expected invalid candidate source.kind error")?;
    assert!(src_err.to_string().contains("literature"), "{src_err}");

    rev = extract_rev(&record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "A sharp extremal graph bound",
            "area": "math.CO",
            "statement": "For all $n \\ge 1$, determine the sharp maximum $f(n)$.",
            "resolution_criteria": "Provide a complete proof of the sharp value or exhibit a counterexample.",
            "neighbours": []
        }),
        rev,
        "req-stmt",
    )?)?;

    let mut base_value = json!({
        "id": "val-1",
        "statement_id": "stmt-1",
        "open_item": "Exact value of f(n).",
        "tie": "Follows from the refuted conjecture.",
        "change_at_item": "Replaces the refuted threshold.",
        "attempt_entry": "Finite check.",
        "why_unasked": "Earlier claim was assumed true.",
        "compared_with": "Refuted conjecture.",
        "accounts": {
            "answer": {"id": "answer", "status": "none", "text": null, "evidence_ids": []},
            "answer_evidence": [],
            "boundaries": [],
            "explanatory_use": [{"id": "use", "fact": "Finite cases hold.", "scope": "small n", "date": "2026"}],
            "alternatives": [],
            "strength": [
                {"id": "s1", "head": "range_of_instances", "description": "all n"},
                {"id": "s2", "head": "constants", "description": "sharp"},
                {"id": "s3", "head": "exponents", "description": "sharp"},
                {"id": "s4", "head": "exactness", "description": "exact"}
            ],
            "relations": [],
            "refuted_conjectures": [{"id": "ref-1", "statement": "Old claim."}],
            "replacement": [{"id": "rep-1", "statement": "New claim.", "evidence": [{"kind": "reading"}]}]
        },
        "motivation": [{"text": "The earlier conjecture failed on a finite family, so establishing the sharp corrected threshold clarifies the remaining structure.", "evidence": [{"kind": "account", "id": "use"}]}],
        "changes_if_resolved": [{"text": "A proof establishes the exact surviving threshold for every integer parameter, and a disproof rules out the proposed repair.", "evidence": [{"kind": "account", "id": "use"}]}],
        "current_state": [{"text": "Only small finite values have been computed so far, leaving the asymptotic and exact threshold unresolved across all larger inputs.", "evidence": [{"kind": "account", "id": "use"}]}]
    });
    let rep_err = record_problem_value(ws.path(), base_value.clone(), rev, "req-val-bad-reading")
        .err()
        .ok_or("expected inadmissible replacement reading error")?;
    let rep_msg = rep_err.to_string();
    assert!(rep_msg.contains("version_id"), "{rep_msg}");
    assert!(rep_msg.contains("reading_id"), "{rep_msg}");

    base_value["accounts"]["replacement"][0]["evidence"] = json!([{"kind": "note"}]);
    let kind_err = record_problem_value(ws.path(), base_value, rev, "req-val-bad-kind")
        .err()
        .ok_or("expected inadmissible replacement kind error")?;
    let kind_msg = kind_err.to_string();
    assert!(kind_msg.contains("reading_id"), "{kind_msg}");
    assert!(kind_msg.contains("version_id"), "{kind_msg}");
    assert!(kind_msg.contains("artifact"), "{kind_msg}");
    assert!(kind_msg.contains("record_kind"), "{kind_msg}");
    Ok(())
}

#[test]
fn gate_bypassed_workflow_reports_statement_id_on_missing_attempt_and_links_unique_export_digest()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = extract_rev(&init_problem_workspace(
        ws.path(),
        json!({
            "slug": "override-workflow",
            "area": "math.DG",
            "field": "differential geometry",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?)?;

    let paper_path = ws.path().join("anchor.txt");
    fs::write(&paper_path, "Anchor manuscript proving the model case.\n")?;
    let _ = import_fulltext_file(
        ws.path(),
        "arxiv:2501.00002v1",
        &paper_path,
        &FulltextOrigin {
            saved_by: "tester".into(),
            obtained_from: "https://arxiv.org/abs/2501.00002".into(),
            obtained_at: "2026-12-09T00:00:00Z".into(),
            statement: "Workflow fixture.".into(),
        },
        "req-ft",
        rev,
    )?;
    rev = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;

    let present = |t: &str| json!({"status": "present", "text": t});
    rev = extract_rev(&record_reading(
        ws.path(),
        json!({
            "id": "r-1",
            "version_id": "arxiv:2501.00002v1",
            "depth": "fulltext",
            "note": "Read anchor proof.",
            "notes": {
                "problem": present("p"),
                "claims": present("c"),
                "assumptions": present("a"),
                "methods": present("m"),
                "evidence": present("e"),
                "limitations": present("l"),
                "relevance": present("r")
            }
        }),
        rev,
        "req-read",
    )?)?;

    rev = extract_rev(&record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-01",
            "title": "Initial geometric inequality",
            "area": "math.DG",
            "statement": "Does the initial sharp boundary inequality hold for all smooth domains?",
            "resolution_criteria": "Prove the initial inequality for all smooth domains or exhibit a counterexample.",
            "neighbours": []
        }),
        rev,
        "req-stmt-1",
    )?)?;

    rev = extract_rev(&record_problem_attempt(
        ws.path(),
        json!({
            "id": "att-01",
            "statement_id": "stmt-01",
            "kind": "literature",
            "solver": null,
            "literature": {
                "description": "Checked anchor paper.",
                "readings": [{"reading_id": "r-1", "version_id": "arxiv:2501.00002v1"}]
            },
            "outcomes": {
                "resolved": false,
                "footholds": [],
                "unresolved": [{"description": "General domain remains open."}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        rev,
        "req-att-1",
    )?)?;

    // Revising to stmt-02 leaves stmt-02 without an attempt; readiness must identify both stmt-02 and prior stmt-01.
    let stmt2_rcpt = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-02",
            "title": "Revised geometric inequality",
            "area": "math.DG",
            "statement": "Does the Pohozaev-augmented boundary inequality hold for all smooth domains?",
            "resolution_criteria": "Prove the revised inequality for all smooth domains or exhibit a counterexample.",
            "neighbours": []
        }),
        rev,
        "req-stmt-2",
    )?;
    rev = extract_rev(&stmt2_rcpt)?;
    let stmt2_digest = compute_statement_digest(&stmt2_rcpt["result"])?;

    let readiness = assess_problem_post_readiness(ws.path())?;
    let obligations = readiness["obligations"]
        .as_array()
        .ok_or("missing obligations array")?;
    let attempt_ob = obligations
        .iter()
        .find(|ob| ob.get("code").and_then(Value::as_str) == Some("problem_attempt_missing"))
        .ok_or("missing problem_attempt_missing obligation")?;
    assert_eq!(attempt_ob["statement_id"], json!("stmt-02"));
    assert_eq!(
        attempt_ob["prior_attempt_statement_ids"],
        json!(["stmt-01"])
    );
    let value_ob = obligations
        .iter()
        .find(|ob| ob.get("code").and_then(Value::as_str) == Some("problem_value_missing"))
        .ok_or("missing problem_value_missing obligation")?;
    assert_eq!(value_ob["statement_id"], json!("stmt-02"));

    // Export an override bundle and submit post-external without specifying export_digest.
    let exported = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    let expected_export_digest = exported["export_digest"].clone();
    rev = extract_rev(&record_problem_post_external(
        ws.path(),
        json!({
            "id": "post-01",
            "problem_id": "815974a9-cd13-4153-af87-e933f2f08c18",
            "statement_digest": stmt2_digest,
            "reason": "Owner advance authority override.",
            "evidence": "Recorded receipt."
        }),
        rev,
        "req-post-1",
    )?)?;

    let status = compute_workspace_status(ws.path())?;
    assert_eq!(status["post"]["export_digest"], expected_export_digest);
    assert_eq!(
        status["problem_post"]["export_digest"],
        expected_export_digest
    );

    let report = record_problem_report(
        ws.path(),
        json!({"id": "report-01", "reopen_when": "When independent reviews finish."}),
        rev,
        "req-report-1",
    )?;
    assert_eq!(
        report["result"]["outcome"],
        json!("Statements were posted and the kind of at least one is unassessed")
    );

    let check = check_store_records(ws.path())?;
    assert_eq!(check["ready"], json!(true));
    assert_eq!(check["issues"], json!([]));
    Ok(())
}

#[test]
fn post_external_rejects_ambiguous_matching_exports_when_digest_omitted()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = extract_rev(&init_problem_workspace(
        ws.path(),
        json!({
            "slug": "ambiguous-export",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?)?;
    let stmt_rcpt = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-01",
            "title": "Ambiguous export fixture",
            "area": "math.CO",
            "statement": "Does a uniform extremal bound hold for all admissible instances?",
            "resolution_criteria": "Prove the uniform extremal bound for all instances or construct a counterexample.",
            "neighbours": []
        }),
        rev,
        "req-stmt",
    )?;
    rev = extract_rev(&stmt_rcpt)?;
    let stmt_digest = compute_statement_digest(&stmt_rcpt["result"])?;

    let first = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    // Advance revision so the second manifest has a distinct export_digest for the same statement_digest.
    rev = extract_rev(&add_problem_area(
        ws.path(),
        json!({"id": "nt", "area": "math.NT", "reason": "Bump revision for distinct export."}),
        rev,
        "req-area",
    )?)?;
    let second = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    assert_ne!(first["export_digest"], second["export_digest"]);

    let err = record_problem_post_external(
        ws.path(),
        json!({
            "id": "post-ambig",
            "problem_id": "815974a9-cd13-4153-af87-e933f2f08c18",
            "statement_digest": stmt_digest,
            "reason": "Owner override.",
            "evidence": "Receipt."
        }),
        rev,
        "req-post-ambig",
    )
    .err()
    .ok_or("expected ambiguous export error")?;
    assert!(
        err.to_string().contains("problem_export_ambiguous"),
        "{err}"
    );
    Ok(())
}
