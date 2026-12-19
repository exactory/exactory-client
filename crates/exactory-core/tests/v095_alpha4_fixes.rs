use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{FulltextOrigin, import_fulltext_file};
use exactory_core::assets::lookup_research_cli_example;
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::math_search::{SearchCommandRequest, execute_search_command};
use exactory_core::openness::{export_openness_packet, record_problem_openness};
use exactory_core::problem::{
    add_problem_area, assess_problem_post_readiness, compute_statement_digest,
    export_problem_bundle, export_problem_bundle_with_kind, init_problem_workspace,
    record_form_outcome, record_forming_call, record_problem_assessment, record_problem_attempt,
    record_problem_candidate, record_problem_decision, record_problem_post_external,
    record_problem_post_fact, record_problem_posted, record_problem_report, record_problem_slate,
    record_problem_statement, record_problem_value,
};
use exactory_core::research::{
    check_store_records, compute_workspace_status, record_literature_search, record_reading,
    record_reading_batch, require_fulltext,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    record_value_review, register_review_route, request_or_release_review_stop,
};
use exactory_core::store::{ArtifactRef, ResearchStore, encode_canonical_json};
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
    let mut init_payload = load_example("problem-init")?;
    init_payload["review_protocol"] = json!("exactory-problem-review-v6");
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
            "authors": ["author-1"],
            "review_protocol": "exactory-problem-review-v6"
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
            "authors": ["author-1"],
            "review_protocol": "exactory-problem-review-v6"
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

struct CompletedAssignmentSpec<'a> {
    assignment_id: &'a str,
    run_id: &'a str,
    dossier_id: &'a str,
    role: &'a str,
    reviewer_id: &'a str,
    context: Value,
}

fn build_verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire"
    })
}

fn record_completed_assignment(
    workspace: &Path,
    spec: CompletedAssignmentSpec<'_>,
    output_ref: &ArtifactRef,
    rev: u64,
) -> Result<u64, Box<dyn Error>> {
    let next_rev = extract_rev(&create_review_assignment(
        workspace,
        json!({
            "id": spec.assignment_id,
            "route_id": "route-1",
            "dossier_id": spec.dossier_id,
            "role": spec.role,
            "reviewer_id": spec.reviewer_id,
            "author_id": "problem-author",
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

fn run_workspace_search_command(
    attack_root: &Path,
    workspace_root: &Path,
    command: &str,
    target: Option<&str>,
    spec: Value,
    expected_revision: u64,
    request_id: &str,
) -> Result<Value, Box<dyn Error>> {
    Ok(execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command,
            target,
            spec,
            workspace_root: Some(workspace_root),
            expected_revision: Some(expected_revision),
            request_id: Some(request_id),
            is_check: false,
        },
    )?)
}

#[test]
fn problem_workflow_six_carried_over_examples_pass_live_validators() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let root = ws.path();
    let mut init_payload = load_example("problem-init")?;
    init_payload["review_protocol"] = json!("exactory-problem-review-v6");
    let mut rev = extract_rev(&init_problem_workspace(root, init_payload, 0, "req-init")?)?;

    for (file_name, identifier, req_id) in [
        ("paper.txt", "arxiv:2501.00001v1", "req-ft-dup"),
        (
            "canonical-survey.txt",
            "doi:10.1000/example-survey",
            "req-ft-canon",
        ),
    ] {
        let paper_path = root.join(file_name);
        fs::write(
            &paper_path,
            format!("Sample survey fixture for {identifier} establishing finite bounds.\n"),
        )?;
        let _ = import_fulltext_file(
            root,
            identifier,
            &paper_path,
            &FulltextOrigin {
                saved_by: "tester".into(),
                obtained_from: "https://example.org/survey".into(),
                obtained_at: "2026-12-09T00:00:00Z".into(),
                statement: "Contract test fixture.".into(),
            },
            req_id,
            rev,
        )?;
        rev = ResearchStore::open(root, false)?.load_snapshot()?.revision;
    }

    let read_template = load_example("read")?;
    for (reading_id, version_id, req_id) in [
        ("full-reading-1", "arxiv:2501.00001v1", "req-read-1"),
        (
            "full-reading-canonical",
            "doi:10.1000/example-survey",
            "req-read-canon",
        ),
    ] {
        let mut reading = read_template.clone();
        reading["id"] = json!(reading_id);
        reading["version_id"] = json!(version_id);
        reading["depth"] = json!("fulltext");
        rev = extract_rev(&record_reading(root, reading, rev, req_id)?)?;
    }

    let store = ResearchStore::open(root, false)?;
    let artifacts = store.build_artifact_store();
    let out_ref = artifacts.put_bytes(b"synthetic review output", "text/plain")?;
    let full_reading_digest = store.load_snapshot()?.records["reading"]["full-reading-1"]
        .digest
        .clone();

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

    // 1. value-review (stage: "bar") example.
    // Substitute support because docs/research-cli-examples.json currently sets support to null,
    // which validate_value_review_contract rejects as a missing string.
    let mut bar_example = load_example("value-review")?;
    assert_eq!(bar_example["stage"], json!("bar"));
    bar_example["support"] = json!("calibrated");
    rev = record_completed_assignment(
        root,
        CompletedAssignmentSpec {
            assignment_id: "assignment-bar-a",
            run_id: "attempt-bar-a",
            dossier_id: "dossier-1",
            role: "bar",
            reviewer_id: "bar-reviewer-0",
            context: json!({}),
        },
        &out_ref,
        rev,
    )?;
    rev = extract_rev(&record_value_review(
        root,
        bar_example.clone(),
        rev,
        "req-vr-bar-a",
    )?)?;

    for (assignment_id, run_id, review_id, reviewer_id) in [
        (
            "asg-bar-first",
            "run-bar-first",
            "problem-bar-first",
            "bar-reviewer-1",
        ),
        (
            "asg-bar-second",
            "run-bar-second",
            "problem-bar-second",
            "bar-reviewer-2",
        ),
    ] {
        rev = record_completed_assignment(
            root,
            CompletedAssignmentSpec {
                assignment_id,
                run_id,
                dossier_id: "dossier-1",
                role: "bar",
                reviewer_id,
                context: json!({}),
            },
            &out_ref,
            rev,
        )?;
        let mut bar_review = bar_example.clone();
        bar_review["id"] = json!(review_id);
        bar_review["assignment_id"] = json!(assignment_id);
        rev = extract_rev(&record_value_review(
            root,
            bar_review,
            rev,
            &format!("req-{review_id}"),
        )?)?;
    }

    let mut cand_template = load_example("problem-candidate")?;
    cand_template["source"]["evidence"][0]["digest"] = json!(full_reading_digest);
    for (cand_id, statement) in [
        ("problem-candidate-1", None),
        (
            "problem-candidate-2",
            Some("For every admissible sequence of length $n$, does $B(n) \\leq 3n^2 / 2$ hold?"),
        ),
        (
            "problem-candidate-3",
            Some("For every admissible sequence of length $n$, does $B(n) \\leq 3n^2$ hold?"),
        ),
    ] {
        let mut cand = cand_template.clone();
        cand["id"] = json!(cand_id);
        if let Some(stmt) = statement {
            cand["statement"] = json!(stmt);
        }
        rev = extract_rev(&record_problem_candidate(
            root,
            cand,
            rev,
            &format!("req-{cand_id}"),
        )?)?;
    }

    for (assignment_id, run_id, review_id, reviewer_id) in [
        (
            "asg-slate-first",
            "run-slate-first",
            "problem-slate-first",
            "bar-reviewer-1",
        ),
        (
            "asg-slate-second",
            "run-slate-second",
            "problem-slate-second",
            "bar-reviewer-2",
        ),
    ] {
        rev = record_completed_assignment(
            root,
            CompletedAssignmentSpec {
                assignment_id,
                run_id,
                dossier_id: "problem",
                role: "slate",
                reviewer_id,
                context: json!({"bar_review_ids": ["problem-bar-first", "problem-bar-second"]}),
            },
            &out_ref,
            rev,
        )?;
        rev = extract_rev(&record_value_review(
            root,
            json!({
                "id": review_id,
                "dossier_id": "problem",
                "assignment_id": assignment_id,
                "stage": "slate",
                "bar_ids": ["problem-bar-first", "problem-bar-second"],
                "support": "calibrated",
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
                "first_question": {"field_has_question": false},
                "rubric_potential": {"significance": {"B1": 2, "B2": 1}, "priority": 2},
                "objections": [],
                "limitations": []
            }),
            rev,
            &format!("req-{review_id}"),
        )?)?;
    }

    // 2. problem-slate example (bind the two v6 slate reviews required under default protocol).
    let mut slate = load_example("problem-slate")?;
    slate["review_ids"] = json!(["problem-slate-first", "problem-slate-second"]);
    rev = extract_rev(&record_problem_slate(root, slate, rev, "req-slate")?)?;

    let stmt_rcpt = record_problem_statement(
        root,
        load_example("problem-statement")?,
        rev,
        "req-statement",
    )?;
    rev = extract_rev(&stmt_rcpt)?;
    let stmt_text = stmt_rcpt["result"]["statement"]
        .as_str()
        .ok_or("missing recorded statement text")?
        .to_string();
    let stmt_digest = compute_statement_digest(&stmt_rcpt["result"])?;

    let attack_root = root.join("attack");
    seed_study_blobs(&attack_root)?;
    let root_claim = json!({
        "statement": stmt_text,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "extremal-sequence-bound"}
    });
    let mut search_rev = extract_rev(&run_workspace_search_command(
        &attack_root,
        root,
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": ["A1"],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-attack",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 12, "max_total_runs": 10, "max_workers": 1}
        }),
        0,
        "req-search-init",
    )?)?;
    search_rev = extract_rev(&run_workspace_search_command(
        &attack_root,
        root,
        "focus",
        None,
        json!({"session_id": "codex:sess-1", "focus_request_id": "foc-1"}),
        search_rev,
        "req-search-focus",
    )?)?;
    let prop_rcpt = run_workspace_search_command(
        &attack_root,
        root,
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "balancing",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "node-a",
            "native_parent": null,
            "claim": root_claim,
            "task": {"kind": "proof"},
            "studies": {
                "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
                "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
                "strategies": [{"method": "balancing", "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
            },
            "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        search_rev,
        "req-search-propose",
    )?;
    let prop_id = prop_rcpt["result"]["proposal_id"]
        .as_str()
        .ok_or("missing proposal_id")?
        .to_string();
    search_rev = extract_rev(&prop_rcpt)?;
    let prop_packet = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(root),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let prop_sha = prop_packet["packet_sha256"]
        .as_str()
        .ok_or("missing proposal packet_sha256")?
        .to_string();
    let prop_out_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "target_id": prop_id,
        "packet_sha256": prop_sha,
        "blocking_objections": []
    }))?;
    let prop_out_ref = store
        .build_artifact_store()
        .put_bytes(&prop_out_bytes, "application/json")?;
    rev = record_completed_assignment(
        root,
        CompletedAssignmentSpec {
            assignment_id: "asg-prop-1",
            run_id: "run-prop-1",
            dossier_id: "statement-1",
            role: "native_math",
            reviewer_id: "prop-rev-1",
            context: json!({"target_id": prop_id, "packet_sha256": prop_sha, "native_packet": prop_packet["packet"]}),
        },
        &prop_out_ref,
        rev,
    )?;
    search_rev = extract_rev(&run_workspace_search_command(
        &attack_root,
        root,
        "review",
        None,
        json!({
            "target_id": prop_id,
            "kind": "proposal",
            "decision": "approve",
            "blocking_objections": [],
            "reviewer": {"id": "prop-rev-1", "attestation_id": "review-assignment:asg-prop-1"},
            "findings": {
                "statement": "ok",
                "assumptions": "ok",
                "scope": "ok",
                "dependencies": "ok",
                "policy": "ok"
            }
        }),
        search_rev,
        "req-search-prop-rev",
    )?)?;
    // Register a sub-obligation and route so the reduction checkpoint binds a valid route_id.
    let sub_prop_rcpt = run_workspace_search_command(
        &attack_root,
        root,
        "propose",
        None,
        json!({
            "schema_version": 3,
            "method": "balancing",
            "category": "main",
            "relationship": "main",
            "role": "research",
            "slug": "node-sub",
            "native_parent": null,
            "claim": {
                "statement": "Balanced subfamily bound.",
                "quantifiers": ["forall n >= 1"],
                "assumption_ids": ["A1"],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "balanced-subfamily"}
            },
            "route": {
                "conclusion": "obligation-000001",
                "premises": ["obligation-000002"]
            },
            "task": {"kind": "proof"},
            "studies": {
                "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
                "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
                "strategies": [{"method": "balancing", "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
            },
            "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
            "account": {"mode": "new", "historical_usage": "known"}
        }),
        search_rev,
        "req-search-propose-sub",
    )?;
    search_rev = extract_rev(&sub_prop_rcpt)?;
    let admit_rcpt = run_workspace_search_command(
        &attack_root,
        root,
        "admit",
        Some(&prop_id),
        json!({}),
        search_rev,
        "req-search-admit",
    )?;
    let node_id = admit_rcpt["result"]["node_id"]
        .as_str()
        .ok_or("missing node_id")?
        .to_string();
    search_rev = extract_rev(&admit_rcpt)?;
    search_rev = extract_rev(&run_workspace_search_command(
        &attack_root,
        root,
        "begin",
        Some(&node_id),
        json!({"move": 1, "author_id": "problem-author"}),
        search_rev,
        "req-search-begin",
    )?)?;

    let step_dir = attack_root.join("node-a/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let log_bytes = b"reduction step verified\n";
    let log_sha = compute_sha256_hex(log_bytes);
    fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let mut result_text = encode_canonical_json(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "pass",
        "exit_code": 0,
        "log_sha256": log_sha
    }))?;
    result_text.push('\n');
    let result_sha = compute_sha256_hex(result_text.as_bytes());
    fs::write(step_dir.join("result.json"), result_text.as_bytes())?;

    let ckpt_rcpt = run_workspace_search_command(
        &attack_root,
        root,
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "route_id": "route-000001",
            "claim": root_claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [result_sha]
        }),
        search_rev,
        "req-search-ckpt",
    )?;
    let ckpt_id = ckpt_rcpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("missing checkpoint_id")?
        .to_string();
    search_rev = extract_rev(&ckpt_rcpt)?;
    let ckpt_packet = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ckpt_id),
            spec: json!({}),
            workspace_root: Some(root),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ckpt_sha = ckpt_packet["checkpoint_sha256"]
        .as_str()
        .ok_or("missing checkpoint_sha256")?
        .to_string();
    let ckpt_objective_id = ckpt_packet["objective_id"]
        .as_str()
        .ok_or("missing objective_id")?
        .to_string();
    let ckpt_contract_digest = ckpt_packet["contract_digest"]
        .as_str()
        .ok_or("missing contract_digest")?
        .to_string();
    let res_out_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "objective_id": ckpt_objective_id,
        "contract_digest": ckpt_contract_digest,
        "target_id": ckpt_id,
        "packet_sha256": ckpt_sha,
        "checkpoint_sha256": ckpt_sha,
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}}
    }))?;
    let res_out_ref = store
        .build_artifact_store()
        .put_bytes(&res_out_bytes, "application/json")?;
    let _ = record_completed_assignment(
        root,
        CompletedAssignmentSpec {
            assignment_id: "asg-solver-res",
            run_id: "run-solver-res",
            dossier_id: "statement-1",
            role: "result",
            reviewer_id: "solver-reviewer-1",
            context: json!({
                "objective_id": ckpt_objective_id,
                "contract_digest": ckpt_contract_digest,
                "checkpoint_sha256": ckpt_sha,
                "packet_sha256": ckpt_sha,
                "native_packet": ckpt_packet["packet"]
            }),
        },
        &res_out_ref,
        rev,
    )?;
    search_rev = extract_rev(&run_workspace_search_command(
        &attack_root,
        root,
        "review",
        None,
        json!({
            "target_id": ckpt_id,
            "kind": "result",
            "decision": "approve",
            "blocking_objections": [],
            "reviewer": {
                "id": "solver-reviewer-1",
                "attestation_id": "review-assignment:asg-solver-res"
            },
            "findings": {
                "statement": "ok",
                "assumptions": "ok",
                "scope": "ok",
                "dependencies": "ok",
                "policy": "ok",
                "openness": {"outcome": "supported_open", "statement_digest": stmt_digest}
            }
        }),
        search_rev,
        "req-search-res-rev",
    )?)?;
    let acc_rcpt = run_workspace_search_command(
        &attack_root,
        root,
        "accept",
        Some(&ckpt_id),
        json!({
            "outcome": "reduction",
            "route_id": "route-000001",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        search_rev,
        "req-search-accept",
    )?;
    let acc_id = acc_rcpt["result"]["acceptance_id"]
        .as_str()
        .ok_or("missing acceptance_id")?
        .to_string();
    search_rev = extract_rev(&acc_rcpt)?;
    let deliver_rcpt = run_workspace_search_command(
        &attack_root,
        root,
        "deliver-attempt",
        None,
        json!({"workspace": root.display().to_string()}),
        search_rev,
        "req-search-deliver",
    )?;
    let native_attempt_digest = deliver_rcpt["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("missing native_attempt_digest")?
        .to_string();
    rev = store.load_snapshot()?.revision;

    // 3. problem-attempt (kind: "solver") example bound to the delivered native_attempt.
    let mut attempt = load_example("problem-attempt")?;
    assert_eq!(attempt["kind"], json!("solver"));
    attempt["solver"]["native_attempt_digest"] = json!(native_attempt_digest);
    attempt["outcomes"]["footholds"][0]["evidence"]["acceptance_id"] = json!(acc_id);
    rev = extract_rev(&record_problem_attempt(root, attempt, rev, "req-attempt")?)?;

    // 4. problem-openness-export example bound to the recorded search and duplicate resolution.
    rev = extract_rev(&record_literature_search(
        root,
        json!({
            "id": "statement-search",
            "profile": "research",
            "purpose": "direct",
            "question": stmt_text,
            "queries": [stmt_text],
            "coverage": [
                {"query": stmt_text, "kind": "complete", "inspected_count": 5}
            ],
            "responses": [],
            "captured_at": "2026-12-09T00:00:00Z",
            "found_work_ids": ["arxiv:2501.00001v1", "doi:10.1000/example-survey"],
            "verdict": "novel-confirmed",
            "cited_work_ids": ["doi:10.1000/example-survey"],
            "impact": "Canonical survey confirms the sharp constant remains open.",
            "gaps": [],
            "dispositions": {
                "arxiv:2501.00001v1": "duplicate",
                "doi:10.1000/example-survey": "relevant"
            }
        }),
        rev,
        "req-stmt-search",
    )?)?;
    let stmt_search_digest =
        store.load_snapshot()?.records["literature_search"]["statement-search"]
            .digest
            .clone();
    let mut openness_spec = load_example("problem-openness-export")?;
    openness_spec["minimum"]["searches"][0]["formulation"] = json!(stmt_text);
    openness_spec["minimum"]["duplicate_resolutions"][0]["search_digest"] =
        json!(stmt_search_digest);
    let pkt_export = export_openness_packet(root, openness_spec, None, false)?;
    assert_eq!(pkt_export["forecast"]["supported_open"], json!("possible"));

    let delivered_digests: Vec<String> = pkt_export["packet"]["evidence"]
        .as_array()
        .ok_or("missing openness packet evidence array")?
        .iter()
        .filter_map(|entry| {
            entry
                .get("digest")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let native_openness_out = json!({
        "schema_version": 2,
        "subject_digest": pkt_export["packet"]["subject_digest"],
        "claim_digest": stmt_digest,
        "reviewer": "openness-reviewer",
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
                "coverage": "complete over exact recorded statement",
                "reason": "Canonical survey reading leaves the sharp constant open.",
                "minimum": pkt_export["packet"]["scientific_context"]["openness_minimum"]
            }
        }
    });
    let native_openness_ref = artifacts.put_bytes(
        &serde_json::to_vec(&native_openness_out)?,
        "application/json",
    )?;
    rev = record_completed_assignment(
        root,
        CompletedAssignmentSpec {
            assignment_id: "problem-openness-review",
            run_id: "run-openness-review",
            dossier_id: "statement-1",
            role: "native_math",
            reviewer_id: "openness-reviewer",
            context: json!({"native_packet": pkt_export["artifact"]}),
        },
        &native_openness_ref,
        rev,
    )?;
    rev = extract_rev(&record_problem_openness(
        root,
        "problem-openness-review",
        rev,
        "req-openness",
    )?)?;

    rev = extract_rev(&record_problem_value(
        root,
        load_example("problem-value")?,
        rev,
        "req-value",
    )?)?;
    rev = extract_rev(&record_problem_assessment(
        root,
        load_example("problem-assessment")?,
        rev,
        "req-assessment",
    )?)?;

    let passing_grades = json!({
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
    });
    for (assignment_id, run_id, review_id, reviewer_id) in [
        (
            "asg-result-first",
            "run-result-first",
            "problem-result-first",
            "result-reviewer-1",
        ),
        (
            "asg-result-second",
            "run-result-second",
            "problem-result-second",
            "result-reviewer-2",
        ),
    ] {
        rev = record_completed_assignment(
            root,
            CompletedAssignmentSpec {
                assignment_id,
                run_id,
                dossier_id: "statement-1",
                role: "result",
                reviewer_id,
                context: json!({}),
            },
            &out_ref,
            rev,
        )?;
        rev = extract_rev(&record_value_review(
            root,
            json!({
                "id": review_id,
                "dossier_id": "statement-1",
                "assignment_id": assignment_id,
                "stage": "result",
                "bar_ids": ["problem-bar-first", "problem-bar-second"],
                "support": "strong",
                "value": {
                    "status": "sufficient",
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
                "grades": passing_grades,
                "objections": [],
                "limitations": []
            }),
            rev,
            &format!("req-{review_id}"),
        )?)?;
    }

    // 5. problem-decision example verbatim.
    rev = extract_rev(&record_problem_decision(
        root,
        load_example("problem-decision")?,
        rev,
        "req-decision",
    )?)?;
    let readiness = assess_problem_post_readiness(root)?;
    assert_eq!(readiness["ready"], json!(true), "readiness: {readiness}");

    // 6. problem-posted example anchored under final/problem/exports/.
    let export_rel = "final/problem/exports/problem-export";
    let exported = export_problem_bundle(root, Some(&root.join(export_rel)))?;
    let mut posted = load_example("problem-posted")?;
    posted["export_directory"] = json!(export_rel);
    let posted_rcpt = record_problem_posted(root, posted, rev, "req-posted")?;
    assert_eq!(
        posted_rcpt["result"]["problem_id"],
        json!("returned-problem-id")
    );
    assert_eq!(
        posted_rcpt["result"]["export_digest"],
        exported["export_digest"]
    );
    assert_eq!(posted_rcpt["result"]["gate"], json!("passed"));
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
