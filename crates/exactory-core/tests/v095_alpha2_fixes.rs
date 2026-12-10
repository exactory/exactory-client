use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{FulltextOrigin, import_fulltext_file};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::gates::{GateDecision, ToolAction, evaluate_attack_files_gate};
use exactory_core::problem::{
    assess_problem_post_readiness, compute_statement_digest, export_problem_bundle_with_kind,
    init_problem_workspace, record_form_outcome, record_forming_call, record_problem_attempt,
    record_problem_candidate, record_problem_post_external, record_problem_report,
    record_problem_statement, record_problem_value,
};
use exactory_core::research::{
    compute_next_action, compute_workspace_status, record_literature_search, record_reading,
};
use exactory_core::review::{build_strategy_packet, record_route_probe, register_review_route};
use exactory_core::store::ResearchStore;
use exactory_core::validation::parse_citations_json;
use serde_json::{Value, json};
use tempfile::tempdir;

fn extract_rev(receipt: &Value) -> Result<u64, Box<dyn Error>> {
    receipt["revision"]
        .as_u64()
        .ok_or_else(|| format!("missing revision in {receipt}").into())
}

fn make_origin() -> FulltextOrigin {
    FulltextOrigin {
        saved_by: "tester".into(),
        obtained_from: "https://example.org/paper".into(),
        obtained_at: "2026-12-09T00:00:00Z".into(),
        statement: "Fixture file for automated test.".into(),
    }
}

fn init_problem(root: &Path) -> Result<u64, Box<dyn Error>> {
    let rcpt = init_problem_workspace(
        root,
        json!({
            "slug": "alpha2-regression",
            "area": "math.CA",
            "field": "harmonic analysis",
            "authors": ["author-1"],
            "review_protocol": "exactory-problem-review-v6"
        }),
        0,
        "req-init",
    )?;
    extract_rev(&rcpt)
}

fn seed_reading_notes() -> Value {
    let present = |text: &str| json!({"status": "present", "text": text});
    json!({
        "assumptions": present("Standard Euclidean hypotheses."),
        "claims": present("Establishes the sharp threshold inequality."),
        "evidence": present("Complete proof in Section 3."),
        "limitations": present("Leaves the critical endpoint open."),
        "methods": present("Fourier decay and frame inequalities."),
        "problem": present("Lower bounds for exponential frames."),
        "relevance": present("Directly anchors the open question.")
    })
}

fn record_sample_forming(root: &Path, rev: u64) -> Result<u64, Box<dyn Error>> {
    let rcpt = record_forming_call(
        root,
        json!({
            "id": "fc-1",
            "move": {"kind": "direct", "description": "Initial problem scan"},
            "amounts": {"forms": 1},
            "forms": [{"id": "form-1", "purpose": {"kind": "expected_statement"}}],
            "stopping_reason": "Collected initial candidate form.",
            "performer": {"kind": "session"}
        }),
        rev,
        "req-fc-1",
    )?;
    extract_rev(&rcpt)
}

fn make_statement(id: &str) -> Value {
    json!({
        "id": id,
        "candidate_id": "cand-1",
        "title": "Sharp constant for unweighted exponential frames on the disk",
        "statement": "Does there exist c > 0 matching arXiv:1601.06975v1?\n\n---\n\nHere D denotes the unit disk following 10.1007/BF01390031.",
        "area": "math.CA",
        "neighbours": ["Neighbour A"],
        "resolution_criteria": "A proof or counterexample establishing the sharp constant c."
    })
}

fn make_value_with_replacement(
    id: &str,
    stmt_id: &str,
    replacement: Value,
    answer_evidence: Value,
) -> Value {
    json!({
        "id": id,
        "statement_id": stmt_id,
        "open_item": "Section 4 asks for the exact disk frame threshold.",
        "tie": "Ties frame density directly to Fourier zero packing.",
        "change_at_item": "Resolves the critical endpoint constant in the literature.",
        "attempt_entry": "Bounded proof and witness audit establish partial lower bounds.",
        "why_unasked": "Earlier authors stayed on symmetric lattice subsets.",
        "compared_with": ["Neighbour A"],
        "accounts": {
            "answer": {"status": "none"},
            "answer_evidence": answer_evidence,
            "boundaries": [],
            "explanatory_use": [],
            "alternatives": [{"neighbour": "Neighbour A", "role": "weaker", "summary": "Covers restricted case."}],
            "strength": [
                {"head": "range_of_instances", "summary": "Full unrestricted class."},
                {"head": "constants", "summary": "Exact threshold constant."},
                {"head": "exponents", "summary": "Sharp critical exponent."},
                {"head": "exactness", "summary": "Matches upper construction."}
            ],
            "relations": [],
            "refuted_conjectures": [{"id": "ref-1", "summary": "Earlier strict bound fails."}],
            "replacement": replacement,
            "places": [{"id": "pl-1", "summary": "Direct open question in anchor paper.", "evidence": [{"kind": "reading", "version_id": "arxiv:2612.09181v1", "reading_id": "rd-anchor"}]}]
        },
        "motivation": [{
            "text": "Extends the framework introduced in arXiv:2612.09181v1 and resolves the discrepancy with doi:10.4007/annals.2014.180.3.6 across unrestricted near-critical families.",
            "evidence": [{"kind": "account", "id": "pl-1"}]
        }],
        "changes_if_resolved": [{
            "text": "Determines the sharp lower frame bound across all near-critical densities on the unit disk and settles the exact endpoint constant left open by prior surveys.",
            "evidence": [{"kind": "account", "id": "pl-1"}]
        }],
        "current_state": [{
            "text": "Known partial results establish restricted subcases for symmetric lattices and leave the full unrestricted near-critical regime completely open after ref-1.",
            "evidence": [{"kind": "account", "id": "pl-1"}]
        }]
    })
}

#[test]
fn readiness_deduplicates_problem_statement_missing_before_statement() -> Result<(), Box<dyn Error>>
{
    let ws = tempdir()?;
    let _ = init_problem(ws.path())?;
    let readiness = assess_problem_post_readiness(ws.path())?;
    let obs = readiness["obligations"]
        .as_array()
        .ok_or("missing obligations array")?;
    let stmt_missing_count = obs
        .iter()
        .filter(|o| o.get("code").and_then(Value::as_str) == Some("problem_statement_missing"))
        .count();
    assert_eq!(stmt_missing_count, 1, "obligations: {obs:?}");

    let next = compute_next_action(ws.path())?;
    let next_obs = next["obligations"]
        .as_array()
        .ok_or("missing next obligations")?;
    let next_count = next_obs
        .iter()
        .filter(|o| o.get("code").and_then(Value::as_str) == Some("problem_statement_missing"))
        .count();
    assert_eq!(next_count, 1, "next obligations: {next_obs:?}");
    Ok(())
}

#[test]
fn import_fulltext_resolves_doi_alias_to_crossref_work_and_accepts_latin1_tex()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let seed = store.mutate("test.seed_work", json!({}), 0, "req-seed", |tx| {
        tx.put_record(
            "work",
            "crossref:10.1016/j.aim.2025.110180",
            json!({
                "id": "crossref:10.1016/j.aim.2025.110180",
                "provider": "crossref",
                "identifier": "10.1016/j.aim.2025.110180",
                "doi": "10.1016/j.aim.2025.110180",
                "title": "Exponential frames on convex bodies"
            }),
        )?;
        Ok(json!({}))
    })?;
    let rev = extract_rev(&seed)?;

    let txt_path = ws.path().join("paper.txt");
    fs::write(&txt_path, b"Plain UTF-8 mathematical proof text.\n")?;
    let imp = import_fulltext_file(
        ws.path(),
        "doi:10.1016/J.AIM.2025.110180",
        &txt_path,
        &make_origin(),
        "req-imp-doi",
        rev,
    )?;
    let rev = extract_rev(&imp)?;

    let _read = record_reading(
        ws.path(),
        json!({
            "id": "rd-crossref",
            "version_id": "crossref:10.1016/j.aim.2025.110180",
            "depth": "fulltext",
            "note": "Read full proof.",
            "notes": seed_reading_notes()
        }),
        rev,
        "req-read-crossref",
    )?;

    let latin1_path = ws.path().join("legacy.tex");
    let raw_latin1: &[u8] = b"\\title{Monge-Amp\xe8re equations and Poincar\xe9 duality}\n";
    let expected_raw_sha = compute_sha256_hex(raw_latin1);
    fs::write(&latin1_path, raw_latin1)?;
    let snap = store.load_snapshot()?;
    let tex_rcpt = import_fulltext_file(
        ws.path(),
        "arxiv:0910.2137v2",
        &latin1_path,
        &make_origin(),
        "req-imp-tex",
        snap.revision,
    )?;
    assert_eq!(tex_rcpt["result"]["original"]["sha256"], expected_raw_sha);
    assert_eq!(tex_rcpt["result"]["source_encoding"], "iso-8859-1");
    let text_rel = tex_rcpt["result"]["text"]["path"]
        .as_str()
        .ok_or("missing transcoded text artifact path")?;
    let decoded = fs::read_to_string(ws.path().join(text_rel))?;
    assert!(decoded.contains("Monge-Ampère"));
    assert!(decoded.contains("Poincaré"));
    Ok(())
}

#[test]
fn candidate_and_form_outcome_reject_dangling_forming_refs_at_append_time()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let rev = init_problem(ws.path())?;

    let err_cand = record_problem_candidate(
        ws.path(),
        json!({
            "id": "cand-dangling",
            "statement": "Tentative claim.",
            "source": {
                "kind": "own_record",
                "evidence": [{"kind": "record", "record_kind": "forming_call", "id": "fc-missing"}]
            },
            "disposition": {"status": "open"},
            "potential": {"priority": 2, "readiness": "pass", "significance": {"B1": 2, "B2": 2}},
            "nearest_statements": ["S1"],
            "open_item": "Open item",
            "expected_tie": "Tie analysis"
        }),
        rev,
        "req-cand-bad",
    )
    .err()
    .ok_or("expected dangling forming_call reference to fail")?;
    assert!(err_cand.to_string().contains("fc-missing"), "{err_cand}");

    let err_fo = record_form_outcome(
        ws.path(),
        json!({
            "id": "fo-dangling",
            "form_id": "form-missing",
            "target": {"kind": "form", "id": "form-missing"},
            "standing": "unresolved",
            "disposition": "set_aside",
            "evidence": [],
            "reason": "Testing missing form."
        }),
        rev,
        "req-fo-bad",
    )
    .err()
    .ok_or("expected dangling form_id reference to fail")?;
    assert!(err_fo.to_string().contains("form-missing"), "{err_fo}");

    let store = ResearchStore::open(ws.path(), false)?;
    assert_eq!(store.load_snapshot()?.revision, rev);
    Ok(())
}

#[test]
fn replacement_accepts_artifact_backed_evidence_and_reports_indexed_rejection()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(ws.path())?;
    let store = ResearchStore::open(ws.path(), false)?;
    let artifacts = store.build_artifact_store();
    let proof_art = artifacts.put_bytes(b"# Proofs\nTheorem 1.\n", "text/markdown")?;
    let comp_art = artifacts.put_bytes(b"ok: 4 witnesses verified\n", "text/plain")?;

    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement("stmt-1"),
        rev,
        "req-stmt-1",
    )?)?;

    let answer_ev = json!([
        {
            "id": "ae-thm1",
            "direction": "for",
            "summary": "Theorem 1 bound.",
            "evidence": [{"kind": "result", "artifact": proof_art, "summary": "Proof markdown"}]
        },
        {
            "id": "ae-comp1",
            "direction": "for",
            "summary": "Witness check.",
            "evidence": [{"kind": "computation", "artifact": comp_art, "summary": "Verifier log"}]
        }
    ]);
    let mixed_rep = json!([{
        "id": "rep-1",
        "refuted_id": "ref-1",
        "summary": "Replaces refuted claim with sharp threshold.",
        "evidence_ids": ["ae-thm1", "ae-comp1"],
        "evidence": [
            {"kind": "reading", "version_id": "arxiv:2612.09181v1", "reading_id": "rd-anchor"},
            {"kind": "result", "artifact": proof_art, "summary": "Proof markdown"},
            {"kind": "computation", "artifact": comp_art, "summary": "Verifier log"}
        ]
    }]);
    let val_ok = make_value_with_replacement("val-1", "stmt-1", mixed_rep, answer_ev.clone());
    rev = extract_rev(&record_problem_value(ws.path(), val_ok, rev, "req-val-1")?)?;

    let ids_only_rep = json!([{
        "id": "rep-1",
        "refuted_id": "ref-1",
        "summary": "Uses evidence_ids referencing artifact-backed answer_evidence.",
        "evidence_ids": ["ae-thm1", "ae-comp1"]
    }]);
    let val_ids = make_value_with_replacement("val-2", "stmt-1", ids_only_rep, answer_ev.clone());
    rev = extract_rev(&record_problem_value(ws.path(), val_ids, rev, "req-val-2")?)?;

    let bad_rep = json!([{
        "id": "rep-1",
        "refuted_id": "ref-1",
        "summary": "Contains an invalid result entry at index 1.",
        "evidence": [
            {"kind": "reading", "version_id": "arxiv:2612.09181v1", "reading_id": "rd-anchor"},
            {"kind": "result", "summary": "Missing id, digest, and artifact"}
        ]
    }]);
    let val_bad = make_value_with_replacement("val-3", "stmt-1", bad_rep, answer_ev);
    let err = record_problem_value(ws.path(), val_bad, rev, "req-val-3")
        .err()
        .ok_or("expected invalid replacement evidence entry to fail")?;
    let msg = err.to_string();
    assert!(msg.contains("replacement[0].evidence[1]"), "{msg}");
    assert!(msg.contains("result"), "{msg}");
    Ok(())
}

#[test]
fn export_gates_unready_problem_and_emits_markdown_and_post_citations() -> Result<(), Box<dyn Error>>
{
    let ws = tempdir()?;
    let mut rev = init_problem(ws.path())?;
    rev = record_sample_forming(ws.path(), rev)?;
    let store = ResearchStore::open(ws.path(), false)?;
    rev = extract_rev(&store.mutate("test.works", json!({}), rev, "req-works", |tx| {
        for (key, val) in [
            (
                "arxiv:2612.09181v1",
                json!({"id": "arxiv:2612.09181v1", "identifier": "2612.09181v1", "provider": "arxiv", "version_id": "arxiv:2612.09181v1", "title": "Positive bases of the symmetric group algebra", "authors": ["Pavlo Pylyavskyy"]}),
            ),
            (
                "arxiv:1601.06975v1",
                json!({"id": "arxiv:1601.06975v1", "identifier": "1601.06975v1", "provider": "arxiv", "version_id": "arxiv:1601.06975v1", "title": "Special modules over positively based algebras", "authors": ["Tobias Kildetoft", "Volodymyr Mazorchuk"]}),
            ),
            (
                "crossref:10.1007/BF01390031",
                json!({"id": "crossref:10.1007/BF01390031", "identifier": "10.1007/BF01390031", "provider": "crossref", "doi": "10.1007/bf01390031", "title": "Representations of Coxeter groups and Hecke algebras", "authors": ["David Kazhdan", "George Lusztig"]}),
            ),
            (
                "crossref:10.4007/annals.2014.180.3.6",
                json!({"id": "crossref:10.4007/annals.2014.180.3.6", "identifier": "10.4007/annals.2014.180.3.6", "provider": "crossref", "doi": "10.4007/annals.2014.180.3.6", "title": "The Hodge theory of Soergel bimodules", "authors": ["Ben Elias", "Geordie Williamson"]}),
            ),
            (
                "arxiv:2204.04924v2",
                json!({"id": "arxiv:2204.04924v2", "identifier": "2204.04924v2", "provider": "arxiv", "version_id": "arxiv:2204.04924v2", "title": "Unreferenced background work", "authors": ["Someone Else"]}),
            ),
        ] {
            tx.put_record("work", key, val)?;
        }
        Ok(json!({}))
    })?)?;
    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement("stmt-1"),
        rev,
        "req-stmt",
    )?)?;
    let rep = json!([{
        "id": "rep-1",
        "refuted_id": "ref-1",
        "summary": "Anchor reading backing replacement.",
        "evidence": [{"kind": "reading", "version_id": "arxiv:2612.09181v1", "reading_id": "rd-anchor"}]
    }]);
    let _rev = extract_rev(&record_problem_value(
        ws.path(),
        make_value_with_replacement("val-1", "stmt-1", rep, json!([])),
        rev,
        "req-val",
    )?)?;

    let unready_err = export_problem_bundle_with_kind(ws.path(), None, "problem")
        .err()
        .ok_or("expected unready --kind problem export to be refused")?;
    assert!(
        unready_err.to_string().contains("problem-override"),
        "{unready_err}"
    );
    assert!(!ws.path().join("final/problem/exports").exists());

    let exported = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    let dest = Path::new(exported["destination"].as_str().ok_or("no destination")?);
    assert_eq!(
        fs::read_to_string(dest.join("title.txt"))?,
        "Sharp constant for unweighted exponential frames on the disk"
    );
    let stmt_md = fs::read_to_string(dest.join("statement.md"))?;
    assert!(stmt_md.contains("\n\n---\n\n"), "{stmt_md}");
    assert!(stmt_md.contains("10.1007/BF01390031"));
    assert!(dest.join("motivation.md").is_file());
    assert!(dest.join("changes-if-resolved.md").is_file());
    assert!(dest.join("current-state.md").is_file());
    assert!(dest.join("resolution-criteria.md").is_file());
    assert!(dest.join("citation-bindings.json").is_file());

    let citations_raw = fs::read_to_string(dest.join("citations.json"))?;
    let parsed = parse_citations_json(&citations_raw)?;
    assert_eq!(
        parsed.len(),
        4,
        "expected 4 cited works, got: {citations_raw}"
    );
    assert!(
        !citations_raw.contains("2204.04924"),
        "unreferenced work leaked: {citations_raw}"
    );

    let refs_json: Value =
        serde_json::from_str(&fs::read_to_string(dest.join("citation-refs.json"))?)?;
    let refs_arr = refs_json
        .as_array()
        .ok_or("citation-refs.json must be array")?;
    assert_eq!(refs_arr.len(), 4);
    assert!(
        refs_arr
            .iter()
            .all(|item| item.get("bibliography").is_some_and(Value::is_object))
    );
    Ok(())
}

#[test]
fn post_external_validates_statement_digest_updates_status_post_and_report_outcome()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(ws.path())?;
    rev = record_sample_forming(ws.path(), rev)?;
    let stmt_rcpt = record_problem_statement(ws.path(), make_statement("stmt-1"), rev, "req-s")?;
    rev = extract_rev(&stmt_rcpt)?;
    let store = ResearchStore::open(ws.path(), false)?;
    let snap = store.load_snapshot()?;
    let stored_record_digest = snap.records["problem_statement"]["stmt-1"].digest.clone();
    let canonical_digest = compute_statement_digest(&stmt_rcpt["result"])?;
    assert_ne!(stored_record_digest, canonical_digest);

    let wrong_err = record_problem_post_external(
        ws.path(),
        json!({
            "id": "post-bad",
            "problem_id": "00000000-0000-0000-0000-000000000001",
            "statement_id": "stmt-1",
            "statement_digest": stored_record_digest,
            "reason": "owner override",
            "evidence": "receipt"
        }),
        rev,
        "req-post-bad",
    )
    .err()
    .ok_or("expected mismatched statement_digest to be rejected")?;
    assert!(
        wrong_err.to_string().contains(&canonical_digest),
        "{wrong_err}"
    );
    assert!(
        wrong_err.to_string().contains(&stored_record_digest),
        "{wrong_err}"
    );

    let exported = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    let post_rcpt = record_problem_post_external(
        ws.path(),
        json!({
            "id": "post-1",
            "problem_id": "00000000-0000-0000-0000-000000000001",
            "statement_id": "stmt-1",
            "statement_digest": canonical_digest,
            "export_digest": exported["export_digest"],
            "reason": "owner override",
            "evidence": "receipt"
        }),
        rev,
        "req-post-1",
    )?;
    rev = extract_rev(&post_rcpt)?;

    let status = compute_workspace_status(ws.path())?;
    assert_eq!(
        status["post"]["problem_id"],
        "00000000-0000-0000-0000-000000000001"
    );
    assert_eq!(status["post"]["gate"], "bypassed");
    assert_eq!(status["post"]["export_digest"], exported["export_digest"]);

    let report = record_problem_report(
        ws.path(),
        json!({"id": "rep-1", "reopen_when": "When reviews run."}),
        rev,
        "req-rep-1",
    )?;
    assert_eq!(
        report["result"]["outcome"],
        "Statements were posted and the kind of at least one is unassessed"
    );

    // Historical workspace compatibility: a pre-existing problem_post storing the
    // problem_statement record envelope hash still reads as already_posted = true.
    let legacy_ws = tempdir()?;
    let lrev = init_problem(legacy_ws.path())?;
    let lstmt = record_problem_statement(
        legacy_ws.path(),
        make_statement("stmt-legacy"),
        lrev,
        "req-ls",
    )?;
    let lrev = extract_rev(&lstmt)?;
    let lstore = ResearchStore::open(legacy_ws.path(), false)?;
    let envelope_digest = lstore.load_snapshot()?.records["problem_statement"]["stmt-legacy"]
        .digest
        .clone();
    let _ = lstore.mutate("test.legacy_post", json!({}), lrev, "req-lp", |tx| {
        tx.put_record(
            "problem_post",
            "post-legacy",
            json!({
                "id": "post-legacy",
                "problem_id": "00000000-0000-0000-0000-000000000009",
                "statement_id": "stmt-legacy",
                "statement_digest": envelope_digest,
                "gate": "bypassed"
            }),
        )?;
        Ok(json!({}))
    })?;
    let lreadiness = assess_problem_post_readiness(legacy_ws.path())?;
    assert_eq!(lreadiness["already_posted"], true);
    assert_eq!(lreadiness["terminal"], "problem_already_posted");
    Ok(())
}

#[test]
fn slate_packet_strips_nearest_statements_and_source() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(ws.path())?;
    rev = record_sample_forming(ws.path(), rev)?;
    let _ = record_problem_candidate(
        ws.path(),
        json!({
            "id": "cand-1",
            "statement": "Candidate question text.",
            "source": {"kind": "own_record", "evidence": [{"kind": "record", "record_kind": "forming_call", "id": "fc-1"}]},
            "disposition": {"status": "open"},
            "potential": {"priority": 2, "readiness": "pass", "significance": {"B1": 2, "B2": 2}},
            "nearest_statements": ["Theorem 2.1 of Survey A"],
            "open_item": "Section 4 open threshold.",
            "expected_tie": "Author expects cand-1 to win."
        }),
        rev,
        "req-cand",
    )?;
    let pkt = build_strategy_packet(
        ws.path(),
        Some("problem"),
        "slate",
        "rev-slate-1",
        json!({}),
    )?;
    let cand = pkt["candidates"][0]
        .as_object()
        .ok_or("missing candidate")?;
    assert!(
        !cand.contains_key("nearest_statements"),
        "leaked nearest_statements: {cand:?}"
    );
    assert!(!cand.contains_key("source"), "leaked source: {cand:?}");
    Ok(())
}

#[test]
fn validation_normalizes_doi_prefix_citation_locator() -> Result<(), Box<dyn Error>> {
    let raw = serde_json::to_string(&json!([
        {"citation": "Ahlfors (1950), Conformal invariants reference.", "locator": "doi:10.1007/BF02395039"},
        {"citation": "Upper DOI scheme citation text entry.", "locator": "DOI:10.4007/annals.2014.180.3.6"},
        {"citation": "Preprint citation reference example.", "locator": "arXiv:2612.09181v1"}
    ]))?;
    let entries = parse_citations_json(&raw)?;
    assert_eq!(entries[0].locator, "10.1007/BF02395039");
    assert_eq!(entries[1].locator, "10.4007/annals.2014.180.3.6");
    assert_eq!(entries[2].locator, "arXiv:2612.09181v1");
    Ok(())
}

#[test]
fn output_views_shell_guard_allows_reads_and_blocks_writes() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    fs::create_dir_all(ws.path().join(".exactory"))?;
    fs::write(ws.path().join(".exactory/output-views.json"), b"{}")?;
    fs::create_dir_all(ws.path().join("final"))?;
    fs::create_dir_all(ws.path().join("intermediate/reviews/routes"))?;
    fs::write(ws.path().join("final/index.json"), b"{}")?;

    let read_head = ToolAction::RunCommand {
        command: format!(
            "head -n 60 {}/final/index.json > /tmp/exactory-read-out.txt",
            ws.path().display()
        ),
    };
    assert!(matches!(
        evaluate_attack_files_gate(ws.path(), &read_head),
        GateDecision::Allow
    ));

    let read_ls_stderr = ToolAction::RunCommand {
        command: format!(
            "ls -la {}/intermediate/reviews/routes 2>/dev/null || true",
            ws.path().display()
        ),
    };
    assert!(matches!(
        evaluate_attack_files_gate(ws.path(), &read_ls_stderr),
        GateDecision::Allow
    ));

    let write_redir = ToolAction::RunCommand {
        command: format!("echo bad > {}/final/index.json", ws.path().display()),
    };
    assert!(matches!(
        evaluate_attack_files_gate(ws.path(), &write_redir),
        GateDecision::Deny { .. }
    ));

    let write_tee = ToolAction::RunCommand {
        command: format!(
            "echo bad | tee {}/intermediate/reviews/routes/x.json",
            ws.path().display()
        ),
    };
    assert!(matches!(
        evaluate_attack_files_gate(ws.path(), &write_tee),
        GateDecision::Deny { .. }
    ));

    let write_python = ToolAction::RunCommand {
        command: format!(
            "python3 -c 'open(\"{}/final/index.json\", \"w\").write(\"x\")'",
            ws.path().display()
        ),
    };
    assert!(matches!(
        evaluate_attack_files_gate(ws.path(), &write_python),
        GateDecision::Deny { .. }
    ));
    Ok(())
}

#[test]
fn route_probe_invocation_records_provider_model_and_request_digest() -> Result<(), Box<dyn Error>>
{
    let ws = tempdir()?;
    let _ = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "r-codex",
            "adapter": "codex_cli_v1",
            "model": "gpt-6-astra",
            "endpoint": "codex://local",
            "configuration": {}
        }),
        0,
        "req-rt",
    )?;
    let rev = extract_rev(&rt)?;
    let pr = record_route_probe(
        ws.path(),
        json!({
            "id": "probe-1",
            "route_id": "r-codex",
            "status": "failed",
            "request": {"provider": "codex_cli", "model": "gpt-6-astra", "tools": []}
        }),
        rev,
        "req-pr",
    )?;
    let snap = ResearchStore::open(ws.path(), false)?.load_snapshot()?;
    let inv = &snap.records["review_probe_invocation"]["probe-1"].value;
    assert_eq!(inv["provider"], "codex_cli");
    assert_eq!(inv["model"], "gpt-6-astra");
    assert_eq!(inv["request_digest"], pr["result"]["request_digest"]);
    Ok(())
}

#[test]
fn literature_attempt_aggregates_missing_fields_and_search_warns_on_query_mismatch()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(ws.path())?;
    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement("stmt-1"),
        rev,
        "req-stmt",
    )?)?;
    let err = record_problem_attempt(
        ws.path(),
        json!({
            "id": "att-1",
            "statement_id": "stmt-1",
            "kind": "literature",
            "solver": null,
            "literature": {"readings": [{}]},
            "outcomes": {"resolved": false}
        }),
        rev,
        "req-att",
    )
    .err()
    .ok_or("expected malformed literature attempt to fail")?;
    let msg = err.to_string();
    assert!(msg.contains("description"), "{msg}");
    assert!(msg.contains("reading_id"), "{msg}");
    assert!(msg.contains("version_id"), "{msg}");

    let search_rcpt = record_literature_search(
        ws.path(),
        json!({
            "id": "search-1",
            "profile": "math",
            "purpose": "direct",
            "question": "Is the endpoint bound known?",
            "queries": ["exponential frames unit disk"],
            "responses": [{"query": "completely unrelated query", "items": []}],
            "captured_at": "2026-12-09T00:00:00Z",
            "found_work_ids": [],
            "verdict": "nothing-new",
            "cited_work_ids": [],
            "impact": "No prior resolution found.",
            "dispositions": {},
            "resolved": []
        }),
        rev,
        "req-search",
    )?;
    assert!(
        search_rcpt["result"]["warnings"]
            .as_array()
            .is_some_and(|w| !w.is_empty()),
        "expected query mismatch warning in {search_rcpt}"
    );
    Ok(())
}
