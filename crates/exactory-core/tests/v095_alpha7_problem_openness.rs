use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{FulltextOrigin, import_fulltext_file};
use exactory_core::openness::{export_openness_packet_with_options, validate_minimum_bindings};
use exactory_core::problem::{
    export_problem_bundle_with_kind, init_problem_workspace, record_form_outcome,
    record_forming_call, record_problem_attempt, record_problem_statement, record_problem_value,
};
use exactory_core::research::{record_literature_search, record_local_artifact, record_reading};
use exactory_core::store::ResearchStore;
use exactory_core::validation::parse_citations_json;
use serde_json::{Value, json};
use tempfile::tempdir;

const DEFAULT_RESOLUTION_CRITERIA: &str = "Provide a complete proof of the stated sharp bound for all admissible instances or construct an explicit counterexample.";
const DEFAULT_MOTIVATION: &str = "This question builds directly on recent sharp rigidity frameworks and isolates the exact unrestricted regime left open by earlier partial proofs.";
const DEFAULT_CURRENT_STATE: &str = "Known partial results settle only restricted symmetric subcases and leave the full unrestricted parameter regime open without a sharp bound.";
const DEFAULT_CHANGES_IF_RESOLVED: &str = "Resolving this question determines the sharp constant across the full unrestricted family and settles the endpoint case left open in the literature.";

fn extract_rev(receipt: &Value) -> Result<u64, Box<dyn Error>> {
    receipt
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing revision in {receipt}").into())
}

fn init_problem(root: &Path, slug: &str, area: &str, field: &str) -> Result<u64, Box<dyn Error>> {
    let receipt = init_problem_workspace(
        root,
        json!({
            "slug": slug,
            "area": area,
            "field": field,
            "authors": ["author-1"],
            "review_protocol": "exactory-problem-review-v6"
        }),
        0,
        "req-init",
    )?;
    extract_rev(&receipt)
}

fn seed_works(
    root: &Path,
    rev: u64,
    request_id: &str,
    entries: &[(&str, Value)],
) -> Result<u64, Box<dyn Error>> {
    let store = ResearchStore::open(root, false)?;
    let receipt = store.mutate("test.seed_works", json!({}), rev, request_id, |tx| {
        for (key, value) in entries {
            tx.put_record("work", key, value.clone())?;
        }
        Ok(json!({}))
    })?;
    extract_rev(&receipt)
}

fn fetch_record_digest(root: &Path, kind: &str, id: &str) -> Result<String, Box<dyn Error>> {
    let snapshot = ResearchStore::open(root, false)?.load_snapshot()?;
    snapshot
        .records
        .get(kind)
        .and_then(|records| records.get(id))
        .map(|stored| stored.digest.clone())
        .ok_or_else(|| format!("missing stored record '{kind}/{id}'").into())
}

fn record_fulltext_reading(
    root: &Path,
    rev: u64,
    reading_id: &str,
    version_id: &str,
    body: &str,
) -> Result<u64, Box<dyn Error>> {
    let file_path = root.join(format!("{reading_id}.txt"));
    fs::write(&file_path, body)?;
    let origin = FulltextOrigin {
        saved_by: "tester".into(),
        obtained_from: "https://example.org/paper".into(),
        obtained_at: "2026-12-10T00:00:00Z".into(),
        statement: "Fixture file for automated test.".into(),
    };
    let import_receipt = import_fulltext_file(
        root,
        version_id,
        &file_path,
        &origin,
        &format!("req-ft-{reading_id}"),
        rev,
    )?;
    let next_rev = extract_rev(&import_receipt)?;
    let present = |text: &str| json!({"status": "present", "text": text});
    let reading_receipt = record_reading(
        root,
        json!({
            "id": reading_id,
            "version_id": version_id,
            "depth": "fulltext",
            "note": "Read full fixture text.",
            "notes": {
                "assumptions": present("Standard finite-dimensional hypotheses."),
                "claims": present("Establishes the main baseline characterization."),
                "evidence": present("Complete proof in Section 2."),
                "limitations": present("Leaves the unrestricted threshold open."),
                "methods": present("Extremal matrix and spectral estimates."),
                "problem": present("Sharp threshold characterization."),
                "relevance": present("Directly anchors the test problem.")
            }
        }),
        next_rev,
        &format!("req-rd-{reading_id}"),
    )?;
    extract_rev(&reading_receipt)
}

fn record_literature_attempt(
    root: &Path,
    rev: u64,
    attempt_id: &str,
    statement_id: &str,
    reading_id: &str,
    version_id: &str,
) -> Result<u64, Box<dyn Error>> {
    let receipt = record_problem_attempt(
        root,
        json!({
            "id": attempt_id,
            "statement_id": statement_id,
            "kind": "literature",
            "solver": null,
            "literature": {
                "description": format!("Checked reading {reading_id} for {statement_id}."),
                "readings": [{"reading_id": reading_id, "version_id": version_id}]
            },
            "outcomes": {
                "resolved": false,
                "footholds": [],
                "unresolved": [{"description": "Unrestricted bound remains open."}],
                "obstructions": []
            },
            "proportion": {"extension_reason": null}
        }),
        rev,
        &format!("req-{attempt_id}"),
    )?;
    extract_rev(&receipt)
}

fn make_statement(
    id: &str,
    title: &str,
    area: &str,
    statement: &str,
    neighbours: &[&str],
) -> Value {
    json!({
        "id": id,
        "title": title,
        "area": area,
        "statement": statement,
        "neighbours": neighbours,
        "resolution_criteria": DEFAULT_RESOLUTION_CRITERIA
    })
}

fn make_base_value(
    id: &str,
    statement_id: &str,
    place_evidence: Option<Value>,
    motivation_text: &str,
    current_state_text: &str,
) -> Value {
    let place = match place_evidence {
        Some(evidence) => json!({
            "id": "pl-1",
            "summary": "Primary literature anchor for the open item.",
            "evidence": evidence
        }),
        None => json!({
            "id": "pl-1",
            "summary": "Primary anchor entry for the open item."
        }),
    };
    json!({
        "id": id,
        "statement_id": statement_id,
        "open_item": "Section 3 leaves the sharp unrestricted constant open.",
        "tie": "Links the extremal constant directly to the anchor characterization.",
        "change_at_item": "Settles the remaining endpoint constant in the field.",
        "attempt_entry": "Fulltext reading and initial structural analysis locate the obstruction.",
        "why_unasked": "Earlier work considered only restricted symmetric subclasses.",
        "compared_with": ["Neighbour A"],
        "accounts": {
            "answer": {"status": "none"},
            "answer_evidence": [],
            "boundaries": [],
            "explanatory_use": [],
            "alternatives": [
                {
                    "neighbour": "Neighbour A",
                    "role": "weaker",
                    "summary": "Covers a restricted subclass."
                }
            ],
            "strength": [
                {"head": "range_of_instances", "summary": "Full unrestricted class."},
                {"head": "constants", "summary": "Exact threshold constant."},
                {"head": "exponents", "summary": "Sharp critical exponent."},
                {"head": "exactness", "summary": "Matches known upper examples."}
            ],
            "relations": [],
            "refuted_conjectures": [],
            "places": [place]
        },
        "motivation": [
            {
                "text": motivation_text,
                "evidence": [{"kind": "account", "id": "pl-1"}]
            }
        ],
        "changes_if_resolved": [
            {
                "text": DEFAULT_CHANGES_IF_RESOLVED,
                "evidence": [{"kind": "account", "id": "pl-1"}]
            }
        ],
        "current_state": [
            {
                "text": current_state_text,
                "evidence": [{"kind": "account", "id": "pl-1"}]
            }
        ]
    })
}

fn build_search_payload(
    id: &str,
    question: &str,
    queries: Value,
    found_work_ids: Value,
    dispositions: Value,
) -> Value {
    json!({
        "id": id,
        "profile": "math",
        "purpose": "direct",
        "question": question,
        "queries": queries,
        "responses": [],
        "captured_at": "2026-12-10T00:00:00Z",
        "found_work_ids": found_work_ids,
        "verdict": "novel-confirmed",
        "cited_work_ids": [],
        "impact": "Recorded screening dispositions for test fixture.",
        "dispositions": dispositions,
        "resolved": []
    })
}

fn read_json_array(path: &Path) -> Result<Vec<Value>, Box<dyn Error>> {
    let raw = fs::read_to_string(path)?;
    let parsed: Value = serde_json::from_str(&raw)?;
    parsed
        .as_array()
        .cloned()
        .ok_or_else(|| format!("expected JSON array in {}", path.display()).into())
}

struct ExportedCitations {
    bindings: Vec<Value>,
    citations_raw: String,
    citations: Vec<Value>,
    refs: Vec<Value>,
}

fn export_override_citation_files(root: &Path) -> Result<ExportedCitations, Box<dyn Error>> {
    let exported = export_problem_bundle_with_kind(root, None, "problem-override")?;
    let dest_str = exported
        .get("destination")
        .and_then(Value::as_str)
        .ok_or("missing destination path in problem export receipt")?;
    let dest = Path::new(dest_str);
    let bindings = read_json_array(&dest.join("citation-bindings.json"))?;
    let citations_raw = fs::read_to_string(dest.join("citations.json"))?;
    let citations: Vec<Value> = serde_json::from_str(&citations_raw)?;
    let parsed = parse_citations_json(&citations_raw)?;
    assert_eq!(
        parsed.len(),
        citations.len(),
        "parsed citations count mismatch: {citations_raw}"
    );
    let refs = read_json_array(&dest.join("citation-refs.json"))?;
    Ok(ExportedCitations {
        bindings,
        citations_raw,
        citations,
        refs,
    })
}

#[test]
fn exports_versioned_arxiv_reading_as_single_enriched_entry() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let title = "Rigidity of extremal spectral gaps on finite graphs";
    let authors = json!(["Alice Mercer", "David Chen"]);
    let mut rev = init_problem(ws.path(), "alpha7-arxiv-ver", "math.CO", "combinatorics")?;
    rev = seed_works(
        ws.path(),
        rev,
        "req-works",
        &[(
            "arxiv:2609.07977",
            json!({
                "id": "arxiv:2609.07977",
                "identifier": "2609.07977",
                "provider": "arxiv",
                "title": title,
                "authors": authors,
                "year": 2026
            }),
        )],
    )?;
    rev = record_fulltext_reading(
        ws.path(),
        rev,
        "rd-1",
        "arxiv:2609.07977v1",
        "Fulltext manuscript proving the baseline spectral gap rigidity theorem.\n",
    )?;
    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement(
            "stmt-01",
            "Sharp spectral gap bound for regular expanders",
            "math.CO",
            "Does the extremal spectral gap constant in arXiv:2609.07977v1 remain sharp for all sufficiently large regular graphs?",
            &["Neighbour A"],
        ),
        rev,
        "req-stmt",
    )?)?;
    let value_payload = make_base_value(
        "val-01",
        "stmt-01",
        Some(json!([
            {"kind": "reading", "version_id": "arxiv:2609.07977v1", "reading_id": "rd-1"}
        ])),
        "Extends the rigidity framework in arXiv:2609.07977v1 and asks whether the sharp extremal spectral gap threshold persists for all large regular graphs.",
        DEFAULT_CURRENT_STATE,
    );
    let _ = record_problem_value(ws.path(), value_payload, rev, "req-val")?;

    let exported = export_override_citation_files(ws.path())?;
    assert_eq!(
        exported.bindings.len(),
        1,
        "expected 1 binding, got: {:?}",
        exported.bindings
    );
    assert_eq!(
        exported.citations.len(),
        1,
        "expected 1 citation, got: {}",
        exported.citations_raw
    );
    assert_eq!(
        exported.refs.len(),
        1,
        "expected 1 citation ref, got: {:?}",
        exported.refs
    );
    let binding = exported
        .bindings
        .first()
        .ok_or("missing exported binding")?;
    let citation = exported
        .citations
        .first()
        .ok_or("missing exported citation")?;
    let reference = exported
        .refs
        .first()
        .ok_or("missing exported citation ref")?;
    assert_eq!(binding["title"], json!(title), "binding={binding:?}");
    assert_eq!(binding["authors"], authors, "binding={binding:?}");
    let preserves_version = binding["version_id"].as_str() == Some("arxiv:2609.07977v1")
        || citation["locator"].as_str() == Some("arXiv:2609.07977v1");
    assert!(
        preserves_version,
        "expected versioned arXiv identifier arxiv:2609.07977v1 to be preserved; binding={binding:?}, citation={citation:?}"
    );
    assert_eq!(
        reference["bibliography"]["title"],
        json!(title),
        "reference={reference:?}"
    );
    assert_eq!(
        reference["bibliography"]["authors"], authors,
        "reference={reference:?}"
    );
    assert!(
        !exported.citations_raw.contains("Reference arXiv:"),
        "unexpected null-title stub in citations.json: {}",
        exported.citations_raw
    );
    assert!(
        exported.citations_raw.contains(title),
        "missing acquired title in citations.json: {}",
        exported.citations_raw
    );
    Ok(())
}

#[test]
fn deduplicates_case_insensitive_doi_entries_on_problem_export() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(ws.path(), "alpha7-doi-case", "math.NT", "number theory")?;
    rev = seed_works(
        ws.path(),
        rev,
        "req-works",
        &[
            (
                "arxiv:1501.00001",
                json!({
                    "id": "arxiv:1501.00001",
                    "identifier": "1501.00001",
                    "provider": "arxiv",
                    "doi": "10.1090/S0894-0347-2015-00823-2",
                    "title": "Mixed-case DOI canonical paper",
                    "authors": ["Clara Lindholm"],
                    "year": 2015
                }),
            ),
            (
                "crossref:10.1090/s0894-0347-2015-00823-2",
                json!({
                    "id": "crossref:10.1090/s0894-0347-2015-00823-2",
                    "identifier": "10.1090/s0894-0347-2015-00823-2",
                    "provider": "crossref",
                    "doi": "10.1090/s0894-0347-2015-00823-2",
                    "title": "Mixed-case DOI canonical paper",
                    "authors": ["Clara Lindholm"],
                    "year": 2015
                }),
            ),
        ],
    )?;
    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement(
            "stmt-01",
            "Canonical density bound with mixed-case DOI",
            "math.NT",
            "Does the canonical bound proved in arXiv:1501.00001 and 10.1090/S0894-0347-2015-00823-2 hold for every unrestricted instance?",
            &["Neighbour A"],
        ),
        rev,
        "req-stmt",
    )?)?;
    let value_payload = make_base_value(
        "val-01",
        "stmt-01",
        Some(json!([
            {"kind": "reading", "version_id": "arxiv:1501.00001", "reading_id": "rd-arxiv"},
            {"kind": "reading", "version_id": "crossref:10.1090/s0894-0347-2015-00823-2", "reading_id": "rd-crossref"}
        ])),
        "Reconciles the preprint formulation in arXiv:1501.00001 with the published version at doi:10.1090/s0894-0347-2015-00823-2 across the full unrestricted parameter range.",
        DEFAULT_CURRENT_STATE,
    );
    let _ = record_problem_value(ws.path(), value_payload, rev, "req-val")?;

    let exported = export_override_citation_files(ws.path())?;
    let ExportedCitations {
        bindings,
        citations_raw,
        citations,
        refs,
    } = exported;
    assert_eq!(bindings.len(), 1, "expected 1 binding, got: {bindings:?}");
    assert_eq!(
        citations.len(),
        1,
        "expected 1 citation, got: {citations_raw}"
    );
    assert_eq!(refs.len(), 1, "expected 1 citation ref, got: {refs:?}");
    let binding = bindings.first().ok_or("missing exported binding")?;
    let normalized_doi = binding["doi"].as_str().map(str::to_ascii_lowercase);
    assert_eq!(
        normalized_doi.as_deref(),
        Some("10.1090/s0894-0347-2015-00823-2"),
        "binding={binding:?}"
    );
    Ok(())
}

#[test]
fn excludes_superseded_crossref_from_prior_attempt_on_export() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(
        ws.path(),
        "alpha7-attempt-scope",
        "math.OA",
        "operator algebras",
    )?;
    rev = seed_works(
        ws.path(),
        rev,
        "req-works",
        &[
            (
                "crossref:10.7900/jot.2019dec16.2278",
                json!({
                    "id": "crossref:10.7900/jot.2019dec16.2278",
                    "identifier": "10.7900/jot.2019dec16.2278",
                    "provider": "crossref",
                    "doi": "10.7900/jot.2019dec16.2278",
                    "title": "Matrix range characterizations of operator system properties",
                    "authors": ["Benjamin Passer", "Vern I. Paulsen"],
                    "year": 2021
                }),
            ),
            (
                "arxiv:1912.06279v1",
                json!({
                    "id": "arxiv:1912.06279v1",
                    "identifier": "1912.06279v1",
                    "version_id": "arxiv:1912.06279v1",
                    "provider": "arxiv",
                    "title": "Matrix range characterizations of operator system properties",
                    "authors": ["Benjamin Passer", "Vern I. Paulsen"],
                    "year": 2019
                }),
            ),
        ],
    )?;
    rev = record_fulltext_reading(
        ws.path(),
        rev,
        "rd-jot",
        "crossref:10.7900/jot.2019dec16.2278",
        "Superseded journal copy text of matrix range characterizations.\n",
    )?;
    rev = record_fulltext_reading(
        ws.path(),
        rev,
        "rd-arxiv",
        "arxiv:1912.06279v1",
        "Replacement arXiv preprint text of matrix range characterizations.\n",
    )?;
    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement(
            "stmt-01",
            "Matrix range extension threshold for operator systems",
            "math.OA",
            "Does the matrix range threshold anchored by arXiv:1912.06279v1 remain sharp across all finite-dimensional operator systems?",
            &["Neighbour A"],
        ),
        rev,
        "req-stmt",
    )?)?;
    rev = record_literature_attempt(
        ws.path(),
        rev,
        "att-01",
        "stmt-01",
        "rd-jot",
        "crossref:10.7900/jot.2019dec16.2278",
    )?;
    rev = record_literature_attempt(
        ws.path(),
        rev,
        "att-02",
        "stmt-01",
        "rd-arxiv",
        "arxiv:1912.06279v1",
    )?;
    let val_second = make_base_value(
        "val-02",
        "stmt-01",
        Some(json!([
            {"kind": "reading", "version_id": "arxiv:1912.06279v1", "reading_id": "rd-arxiv"}
        ])),
        "Builds directly on the matrix range characterization in arXiv:1912.06279v1 to determine the sharp extension threshold for unrestricted operator systems.",
        DEFAULT_CURRENT_STATE,
    );
    let _ = record_problem_value(ws.path(), val_second, rev, "req-val-2")?;

    let ExportedCitations {
        bindings,
        citations_raw,
        citations,
        refs,
    } = export_override_citation_files(ws.path())?;
    assert_eq!(bindings.len(), 1, "expected 1 binding, got: {bindings:?}");
    assert_eq!(
        citations.len(),
        1,
        "expected 1 citation, got: {citations_raw}"
    );
    assert_eq!(refs.len(), 1, "expected 1 citation ref, got: {refs:?}");
    let binding = bindings.first().ok_or("missing exported binding")?;
    assert_eq!(
        binding["identifier"],
        json!("arxiv:1912.06279v1"),
        "expected active arxiv entry, got: {binding:?}"
    );
    assert!(
        !citations_raw.contains("10.7900/jot.2019dec16.2278"),
        "superseded crossref entry leaked into citations.json: {citations_raw}"
    );
    Ok(())
}

#[test]
fn deduplicates_matching_title_and_author_overlap_on_export() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(
        ws.path(),
        "alpha7-title-dedup",
        "math.OA",
        "operator algebras",
    )?;
    rev = seed_works(
        ws.path(),
        rev,
        "req-works",
        &[
            (
                "crossref:10.7900/jot.2019dec16.2278",
                json!({
                    "id": "crossref:10.7900/jot.2019dec16.2278",
                    "identifier": "10.7900/jot.2019dec16.2278",
                    "provider": "crossref",
                    "doi": "10.7900/jot.2019dec16.2278",
                    "title": "Matrix Range Characterizations of Operator System Properties",
                    "authors": ["Benjamin Passer", "Vern I. Paulsen"],
                    "year": 2021
                }),
            ),
            (
                "arxiv:1912.06279v1",
                json!({
                    "id": "arxiv:1912.06279v1",
                    "identifier": "1912.06279v1",
                    "version_id": "arxiv:1912.06279v1",
                    "provider": "arxiv",
                    "title": "Matrix range characterizations of operator system properties",
                    "authors": ["Benjamin Passer", "Vern I. Paulsen"],
                    "year": 2019
                }),
            ),
        ],
    )?;
    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement(
            "stmt-01",
            "Operator system matrix range threshold",
            "math.OA",
            "Does the matrix range threshold for finite-dimensional operator systems remain sharp across all matrix levels?",
            &["Neighbour A"],
        ),
        rev,
        "req-stmt",
    )?)?;
    let value_payload = make_base_value(
        "val-01",
        "stmt-01",
        Some(json!([
            {"kind": "reading", "version_id": "crossref:10.7900/jot.2019dec16.2278", "reading_id": "rd-jot"},
            {"kind": "reading", "version_id": "arxiv:1912.06279v1", "reading_id": "rd-arxiv"}
        ])),
        "Compares the matrix range characterization in arXiv:1912.06279v1 against crossref:10.7900/jot.2019dec16.2278 across all finite-dimensional operator system families.",
        DEFAULT_CURRENT_STATE,
    );
    let _ = record_problem_value(ws.path(), value_payload, rev, "req-val")?;

    let ExportedCitations {
        bindings,
        citations_raw,
        citations,
        refs,
    } = export_override_citation_files(ws.path())?;
    assert_eq!(bindings.len(), 1, "expected 1 binding, got: {bindings:?}");
    assert_eq!(
        citations.len(),
        1,
        "expected 1 citation, got: {citations_raw}"
    );
    assert_eq!(refs.len(), 1, "expected 1 citation ref, got: {refs:?}");
    Ok(())
}

#[test]
fn excludes_out_of_scope_prose_work_on_problem_export() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(
        ws.path(),
        "alpha7-out-of-scope",
        "math.FA",
        "functional analysis",
    )?;
    rev = seed_works(
        ws.path(),
        rev,
        "req-works",
        &[
            (
                "crossref:10.1007/BF01459793",
                json!({
                    "id": "crossref:10.1007/BF01459793",
                    "identifier": "10.1007/BF01459793",
                    "provider": "crossref",
                    "doi": "10.1007/BF01459793",
                    "title": "Excluded historical background paper",
                    "authors": ["Heinrich Weber"],
                    "year": 1901
                }),
            ),
            (
                "crossref:10.1007/BF01390031",
                json!({
                    "id": "crossref:10.1007/BF01390031",
                    "identifier": "10.1007/BF01390031",
                    "provider": "crossref",
                    "doi": "10.1007/BF01390031",
                    "title": "Representations of Coxeter groups and Hecke algebras",
                    "authors": ["David Kazhdan", "George Lusztig"],
                    "year": 1979
                }),
            ),
            (
                "arxiv:2401.12345v1",
                json!({
                    "id": "arxiv:2401.12345v1",
                    "identifier": "2401.12345v1",
                    "version_id": "arxiv:2401.12345v1",
                    "provider": "arxiv",
                    "title": "Undispositioned prose reference",
                    "authors": ["Elena Novak"],
                    "year": 2024
                }),
            ),
        ],
    )?;
    let search_payload = build_search_payload(
        "ls-scope-1",
        "Which prior works bear on the unrestricted operator frame threshold?",
        json!(["unrestricted operator frame threshold"]),
        json!(["crossref:10.1007/BF01459793", "crossref:10.1007/BF01390031"]),
        json!({
            "crossref:10.1007/BF01459793": "out_of_scope",
            "crossref:10.1007/BF01390031": "relevant"
        }),
    );
    rev = extract_rev(&record_literature_search(
        ws.path(),
        search_payload,
        rev,
        "req-search",
    )?)?;
    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement(
            "stmt-01",
            "Unrestricted operator frame density threshold",
            "math.FA",
            "Does the unrestricted operator frame threshold remain sharp across all non-symmetric convex domains?",
            &["Neighbour A"],
        ),
        rev,
        "req-stmt",
    )?)?;
    let value_payload = make_base_value(
        "val-01",
        "stmt-01",
        None,
        DEFAULT_MOTIVATION,
        "Historical remark 10.1007/BF01459793 is outside scope, while 10.1007/BF01390031 and arXiv:2401.12345v1 summarize the active partial results leaving the unrestricted threshold open.",
    );
    let _ = record_problem_value(ws.path(), value_payload, rev, "req-val")?;

    let exported = export_override_citation_files(ws.path())?;
    let citations_raw = exported.citations_raw;
    let citations = exported.citations;
    let citations_lower = citations_raw.to_ascii_lowercase();
    assert_eq!(
        citations.len(),
        2,
        "expected relevant and undispositioned works only, got: {citations_raw}"
    );
    assert!(
        !citations_lower.contains("10.1007/bf01459793"),
        "out_of_scope work leaked into citations.json: {citations_raw}"
    );
    assert!(
        citations_lower.contains("10.1007/bf01390031"),
        "relevant prose work missing from citations.json: {citations_raw}"
    );
    assert!(
        citations_lower.contains("2401.12345v1"),
        "undispositioned prose work missing from citations.json: {citations_raw}"
    );
    Ok(())
}

#[test]
fn accepts_local_artifact_alone_for_proved_form_outcome() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(ws.path(), "alpha7-form-proof", "math.CO", "combinatorics")?;
    rev = extract_rev(&record_forming_call(
        ws.path(),
        json!({
            "id": "fc-1",
            "move": {"kind": "direct", "description": "Explore preliminary lemmas."},
            "amounts": {"forms": 3},
            "forms": [
                {"id": "form-1", "purpose": {"kind": "expected_statement"}},
                {"id": "form-2", "purpose": {"kind": "expected_statement"}},
                {"id": "form-3", "purpose": {"kind": "expected_statement"}}
            ],
            "stopping_reason": "Recorded three candidate forms.",
            "performer": {"kind": "session"}
        }),
        rev,
        "req-fc-1",
    )?)?;
    let proof_path = ws.path().join("proof.md");
    fs::write(
        &proof_path,
        "# Proof of Form 1\nEvery instance satisfies the claimed upper bound by induction.\n",
    )?;
    rev = extract_rev(&record_local_artifact(
        ws.path(),
        "art-proof-1",
        &proof_path,
        "text/markdown",
        rev,
        "req-art-1",
    )?)?;
    let art_digest = fetch_record_digest(ws.path(), "local_artifact", "art-proof-1")?;
    let artifact_evidence = json!([
        {
            "kind": "record",
            "record_kind": "local_artifact",
            "id": "art-proof-1",
            "digest": art_digest
        }
    ]);

    let ok_receipt = record_form_outcome(
        ws.path(),
        json!({
            "id": "fo-proved-art",
            "form_id": "form-1",
            "target": {"kind": "form", "id": "form-1"},
            "standing": "proved",
            "disposition": "set_aside",
            "evidence": artifact_evidence,
            "reason": "Direct self-contained proof sealed as a local artifact."
        }),
        rev,
        "req-fo-proved-art",
    )?;
    assert_eq!(
        ok_receipt["result"]["proof_basis"],
        json!("local_artifact"),
        "receipt={ok_receipt}"
    );
    rev = extract_rev(&ok_receipt)?;

    let empty_err = record_form_outcome(
        ws.path(),
        json!({
            "id": "fo-proved-empty",
            "form_id": "form-2",
            "target": {"kind": "form", "id": "form-2"},
            "standing": "proved",
            "disposition": "set_aside",
            "evidence": [],
            "reason": "No supporting proof evidence supplied."
        }),
        rev,
        "req-fo-proved-empty",
    );
    assert!(
        empty_err.is_err(),
        "expected empty evidence for standing 'proved' to be rejected"
    );

    let lit_err = record_form_outcome(
        ws.path(),
        json!({
            "id": "fo-lit-art",
            "form_id": "form-3",
            "target": {"kind": "form", "id": "form-3"},
            "standing": "found_in_literature",
            "disposition": "set_aside",
            "evidence": artifact_evidence,
            "reason": "Literature standing requires literature evidence."
        }),
        rev,
        "req-fo-lit-art",
    );
    assert!(
        lit_err.is_err(),
        "expected local_artifact alone for standing 'found_in_literature' to be rejected"
    );
    Ok(())
}

#[test]
fn validates_problem_value_answer_account_id_and_json_paths() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let mut rev = init_problem(ws.path(), "alpha7-value-paths", "math.CO", "combinatorics")?;
    rev = extract_rev(&record_problem_statement(
        ws.path(),
        make_statement(
            "stmt-01",
            "Unrestricted threshold in dimension three",
            "math.CO",
            "Does the sharp unrestricted threshold hold across every admissible parameter family in dimension three?",
            &["Neighbour A"],
        ),
        rev,
        "req-stmt",
    )?)?;

    let mut val_forecast = make_base_value(
        "val-forecast",
        "stmt-01",
        None,
        DEFAULT_MOTIVATION,
        DEFAULT_CURRENT_STATE,
    );
    val_forecast["accounts"]["answer"] = json!({
        "id": "answer",
        "status": "forecast",
        "summary": "Expected sharp threshold matches the symmetric construction."
    });
    val_forecast["current_state"][0]["evidence"] = json!([{"kind": "account", "id": "answer"}]);
    rev = extract_rev(&record_problem_value(
        ws.path(),
        val_forecast,
        rev,
        "req-val-forecast",
    )?)?;

    let mut val_none = make_base_value(
        "val-none",
        "stmt-01",
        None,
        DEFAULT_MOTIVATION,
        DEFAULT_CURRENT_STATE,
    );
    val_none["accounts"]["answer"] = json!({
        "id": "answer",
        "status": "none"
    });
    val_none["current_state"][0]["evidence"] = json!([{"kind": "account", "id": "answer"}]);
    let none_err = record_problem_value(ws.path(), val_none, rev, "req-val-none")
        .err()
        .ok_or("expected citing answer account with status 'none' to fail")?;
    let none_msg = none_err.to_string();
    assert!(
        none_msg.contains("accounts.answer.status") && none_msg.contains("none"),
        "expected accounts.answer.status and none in error: {none_msg}"
    );

    let mut val_missing_role = make_base_value(
        "val-missing-role",
        "stmt-01",
        None,
        DEFAULT_MOTIVATION,
        DEFAULT_CURRENT_STATE,
    );
    val_missing_role["accounts"]["alternatives"] = json!([
        {"neighbour": "Neighbour A", "summary": "Covers a restricted subclass."}
    ]);
    let role_err = record_problem_value(ws.path(), val_missing_role, rev, "req-val-role")
        .err()
        .ok_or("expected missing accounts.alternatives[0].role to fail")?;
    let role_msg = role_err.to_string();
    assert!(
        role_msg.contains("accounts.alternatives[0].role"),
        "expected full JSON path accounts.alternatives[0].role in error: {role_msg}"
    );

    let mut val_missing_standing = make_base_value(
        "val-missing-standing",
        "stmt-01",
        None,
        DEFAULT_MOTIVATION,
        DEFAULT_CURRENT_STATE,
    );
    val_missing_standing["accounts"]["relations"] = json!([
        {
            "id": "rel-1",
            "relation": "implies",
            "target": "Neighbour A",
            "summary": "Implies the neighbour statement directly."
        }
    ]);
    let standing_err =
        record_problem_value(ws.path(), val_missing_standing, rev, "req-val-standing")
            .err()
            .ok_or("expected missing accounts.relations[0].standing to fail")?;
    let standing_msg = standing_err.to_string();
    assert!(
        standing_msg.contains("accounts.relations[0].standing"),
        "expected full JSON path accounts.relations[0].standing in error: {standing_msg}"
    );
    Ok(())
}

#[test]
fn reports_openness_binding_diagnostics_and_preview_gaps() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let core_statement = "Does every unweighted disk frame satisfy the sharp lower density bound?";
    let full_statement = "Does every unweighted disk frame satisfy the sharp lower density bound?\n\n---\n\nBackground notation defining unweighted disk frames in two dimensions.";
    let neighbour = "Does every lattice subset frame satisfy the sharp lower density bound?";

    let mut rev = init_problem(ws.path(), "alpha7-openness", "math.CA", "harmonic analysis")?;
    let stmt_rcpt = record_problem_statement(
        ws.path(),
        make_statement(
            "stmt-01",
            "Sharp lower density bound for disk frames",
            "math.CA",
            full_statement,
            &[neighbour],
        ),
        rev,
        "req-stmt",
    )?;
    assert_eq!(stmt_rcpt["result"]["statement"], json!(core_statement));
    rev = extract_rev(&stmt_rcpt)?;

    let mismatch_search = build_search_payload(
        "ls-mismatch",
        "General survey on unweighted disk frames",
        json!(["disk frame density survey"]),
        json!([]),
        json!({}),
    );
    rev = extract_rev(&record_literature_search(
        ws.path(),
        mismatch_search,
        rev,
        "req-search-mismatch",
    )?)?;

    let mut core_search = build_search_payload(
        "ls-core",
        core_statement,
        json!([core_statement]),
        json!([]),
        json!({}),
    );
    core_search["coverage"] = json!([
        {"query": core_statement, "kind": "top_k", "inspected_count": 20}
    ]);
    let _ = record_literature_search(ws.path(), core_search, rev, "req-search-core")?;

    let snapshot = ResearchStore::open(ws.path(), false)?.load_snapshot()?;
    let mismatch_digest = fetch_record_digest(ws.path(), "literature_search", "ls-mismatch")?;

    let search_mismatch_min = json!({
        "schema_version": 2,
        "statement": core_statement,
        "neighbours": [],
        "searches": [
            {"formulation": core_statement, "search_digest": mismatch_digest}
        ]
    });
    let search_err = validate_minimum_bindings(&search_mismatch_min, core_statement, &snapshot)
        .err()
        .ok_or("expected mismatched search question/queries to fail")?;
    let search_msg = search_err.to_string();
    assert!(
        search_msg.to_ascii_lowercase().contains("exact")
            && search_msg.contains("literature_search.question")
            && search_msg.contains("literature_search.queries"),
        "expected exact match diagnostic naming literature_search.question and literature_search.queries, got: {search_msg}"
    );

    let stmt_mismatch_min = json!({
        "schema_version": 2,
        "statement": full_statement,
        "neighbours": [],
        "searches": []
    });
    let stmt_err = validate_minimum_bindings(&stmt_mismatch_min, core_statement, &snapshot)
        .err()
        .ok_or("expected full statement with details separator to fail minimum statement check")?;
    let stmt_msg = stmt_err.to_string();
    assert!(
        stmt_msg.contains("problem_statement.statement") && stmt_msg.contains("---"),
        "expected core problem_statement.statement (before ---) diagnostic, got: {stmt_msg}"
    );

    let preview = export_openness_packet_with_options(
        ws.path(),
        json!({
            "minimum": {
                "searches": [
                    {"formulation": core_statement, "search_id": "ls-core"}
                ]
            }
        }),
        None,
        true,
        true,
    )?;
    assert_eq!(preview["preview"], json!(true), "preview={preview}");
    assert_eq!(
        preview["packet"]["preview"],
        json!(true),
        "preview={preview}"
    );
    let gaps = preview["packet"]["scientific_context"]["minimum_gaps"]
        .as_array()
        .ok_or("missing scientific_context.minimum_gaps array in preview packet")?;
    let lists_neighbour = gaps.iter().any(|gap| {
        gap.get("formulation").and_then(Value::as_str) == Some(neighbour)
            && matches!(
                gap.get("code").and_then(Value::as_str),
                Some("openness_search_missing" | "openness_search_gap")
            )
    });
    assert!(
        lists_neighbour,
        "expected unsearched neighbour '{neighbour}' in scientific_context.minimum_gaps, got: {gaps:?}"
    );
    Ok(())
}
