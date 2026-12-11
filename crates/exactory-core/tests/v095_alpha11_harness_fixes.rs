use std::error::Error;
use std::path::Path;

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, LiveQueryRequest, acquire_work,
    execute_live_source_query, import_fulltext_file_with_options,
};
use exactory_core::assets::lookup_research_cli_example;
use exactory_core::check::{
    LookupOptions, LookupSource, RegistryEndpoints, format_lookup_report, lookup_citations,
};
use exactory_core::error::CoreError;
use exactory_core::math_preflight::prepare_math_receipt;
use exactory_core::openness::{export_openness_packet_with_options, validate_minimum_bindings};
use exactory_core::problem::{
    assess_problem_post_readiness, export_problem_bundle_with_kind, init_problem_workspace,
    preview_problem_value, record_problem_citation_metadata, record_problem_statement,
    record_problem_value,
};
use exactory_core::research::{record_literature_search, record_reading, record_reading_batch};
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

type TestResult = Result<(), Box<dyn Error>>;

fn extract_rev(receipt: &Value) -> Result<u64, Box<dyn Error>> {
    Ok(receipt
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or("missing revision")?)
}

fn sample_origin() -> FulltextOrigin {
    FulltextOrigin {
        saved_by: "tester".into(),
        obtained_from: "https://arxiv.org/src/2601.00001v1".into(),
        obtained_at: "2026-12-11T00:00:00Z".into(),
        statement: "Saved complete source tarball.".into(),
    }
}

fn sample_notes() -> Value {
    let entry = json!({"text": "Recorded complete details.", "status": "present"});
    json!({
        "problem": entry,
        "claims": entry,
        "assumptions": entry,
        "methods": entry,
        "evidence": entry,
        "limitations": entry,
        "relevance": entry,
    })
}

fn base_live_query(provider: &str, endpoint: &str, q: &str, base_url: &str) -> LiveQueryRequest {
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
        limit: Some(5),
        cursor: None,
        search_id: format!("search-{provider}"),
        question: format!("Investigate {q}"),
        base_url_override: Some(base_url.into()),
        pace_ms_override: Some(0),
    }
}

fn init_v7_workspace(dir: &Path) -> Result<u64, Box<dyn Error>> {
    let init = init_problem_workspace(
        dir,
        json!({
            "slug": "alpha11-fixture",
            "area": "math.CO",
            "field": "Combinatorics",
            "authors": ["Test Author"],
            "review_protocol": "exactory-problem-review-v7",
        }),
        0,
        "req-init",
    )?;
    extract_rev(&init)
}

fn seed_fulltext_work_and_reading(
    dir: &Path,
    mut rev: u64,
    work_id: &str,
    reading_id: &str,
    content: &str,
) -> Result<(u64, Value), Box<dyn Error>> {
    let file_path = dir.join(format!("{reading_id}.tex"));
    std::fs::write(&file_path, content)?;
    let import_rec = import_fulltext_file_with_options(
        dir,
        work_id,
        &file_path,
        &sample_origin(),
        &format!("req-imp-{reading_id}"),
        rev,
        FulltextImportOptions::default(),
    )?;
    rev = extract_rev(&import_rec)?;
    let reading = record_reading(
        dir,
        json!({
            "id": reading_id,
            "version_id": work_id,
            "depth": "fulltext",
            "note": "Read in full.",
            "notes": sample_notes(),
        }),
        rev,
        &format!("req-read-{reading_id}"),
    )?;
    rev = extract_rev(&reading)?;
    Ok((rev, import_rec["result"].clone()))
}

fn seed_v7_statement_and_cas(dir: &Path, rev: u64) -> Result<(u64, Value), Box<dyn Error>> {
    let stmt = record_problem_statement(
        dir,
        json!({
            "id": "statement-1",
            "title": "Quadratic bound for admissible sequences",
            "area": "math.CO",
            "statement": "For every admissible sequence of length $n$, does $B(n) \\leq n^2$ hold?",
            "resolution_criteria": "Provide either a complete proof for all n >= 1 or an explicit finite counterexample violating the inequality.",
            "neighbours": [
                "For every admissible sequence of length $n$, does $B(n) \\leq 2n^2$ hold?"
            ],
        }),
        rev,
        "req-stmt",
    )?;
    let next_rev = extract_rev(&stmt)?;
    let store = ResearchStore::open(dir, false)?;
    let cas_ref = store
        .build_artifact_store()
        .put_bytes(b"{\"checked\":true}", "application/json")?;
    let mut cas_val = serde_json::to_value(cas_ref)?;
    cas_val["kind"] = json!("cas_artifact");
    Ok((next_rev, cas_val))
}

#[tokio::test]
async fn live_query_enables_arxiv_crossref_and_openalex_with_unscreened_empty_verdict() -> TestResult
{
    let server = MockServer::start().await;
    let atom_body = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom">
  <entry>
    <id>http://arxiv.org/abs/2601.12345v1</id>
    <title>Alpha Eleven Atom Paper</title>
    <summary>Summary text.</summary>
    <author><name>Ada Lovelace</name></author>
    <arxiv:primary_category term="math.CO"/>
  </entry>
</feed>"#;
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .respond_with(ResponseTemplate::new(200).set_body_string(atom_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/works"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "message": { "items": [ { "DOI": "10.1007/S00493-025-00195-7" } ] },
            "results": [ { "id": "https://openalex.org/W1234567890" } ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/works"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "works": [] })))
        .mount(&server)
        .await;

    let ws = TempDir::new()?;
    let mut rev = 0;

    let arxiv = execute_live_source_query(
        ws.path(),
        base_live_query("arxiv", "atom", "pd-tiling", &server.uri()),
        rev,
        "req-arxiv",
    )
    .await?;
    rev = extract_rev(&arxiv)?;
    assert_eq!(
        arxiv["result"]["captured_work_ids"],
        json!(["arxiv:2601.12345v1"])
    );
    assert_eq!(arxiv["result"]["provenance"], json!("cli_captured"));

    let crossref = execute_live_source_query(
        ws.path(),
        base_live_query("crossref", "works", "pd-tiling", &server.uri()),
        rev,
        "req-crossref",
    )
    .await?;
    rev = extract_rev(&crossref)?;
    assert_eq!(
        crossref["result"]["captured_work_ids"],
        json!(["crossref:10.1007/s00493-025-00195-7"])
    );

    let openalex = execute_live_source_query(
        ws.path(),
        base_live_query("openalex", "works", "pd-tiling", &server.uri()),
        rev,
        "req-openalex",
    )
    .await?;
    rev = extract_rev(&openalex)?;
    assert_eq!(
        openalex["result"]["captured_work_ids"],
        json!(["openalex:https://openalex.org/W1234567890"])
    );

    let hex_empty = execute_live_source_query(
        ws.path(),
        base_live_query("hexagon", "works", "Coven-Meyerowitz", &server.uri()),
        rev,
        "req-hex-empty",
    )
    .await?;
    rev = extract_rev(&hex_empty)?;
    assert_eq!(hex_empty["result"]["verdict"], json!("unscreened"));
    assert_ne!(hex_empty["result"]["verdict"], json!("novel-confirmed"));
    let warnings = hex_empty["warnings"]
        .as_array()
        .ok_or("expected punctuation/literal-match warnings array for Hexagon hyphenated query")?;
    assert!(!warnings.is_empty());

    let hex_long = execute_live_source_query(
        ws.path(),
        base_live_query(
            "hexagon",
            "works",
            "abcdefghijklmnopqrstuvwxyz0123456789",
            &server.uri(),
        ),
        rev,
        "req-hex-long",
    )
    .await?;
    let long_warnings = hex_long["warnings"]
        .as_array()
        .ok_or("expected 32-character live-limit warning for 36-byte Hexagon query")?;
    assert!(
        long_warnings
            .iter()
            .filter_map(Value::as_str)
            .any(|msg| msg.contains("32")),
        "expected 32-char warning, got {long_warnings:?}"
    );

    let unsupported = execute_live_source_query(
        ws.path(),
        base_live_query("pubmed", "works", "curvature", &server.uri()),
        rev + 1,
        "req-pubmed",
    )
    .await
    .err()
    .ok_or("expected pubmed live query to remain unsupported")?
    .to_string();
    assert!(unsupported.contains("live_query_unsupported"));
    assert!(unsupported.contains("arxiv") && unsupported.contains("hexagon"));
    assert!(unsupported.contains("acquire"));
    Ok(())
}

#[tokio::test]
async fn live_query_populates_retry_after_on_429_and_retries_zero_delay() -> TestResult {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/works"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "120")
                .set_body_string("rate limited"),
        )
        .mount(&server)
        .await;
    let ws = TempDir::new()?;
    let err = execute_live_source_query(
        ws.path(),
        base_live_query("hexagon", "works", "tiling", &server.uri()),
        0,
        "req-429",
    )
    .await
    .err()
    .ok_or("expected 429 error")?;
    assert!(
        matches!(
            err,
            CoreError::Http {
                status: 429,
                retry_after_seconds: Some(120),
                ..
            }
        ),
        "expected CoreError::Http with retry_after_seconds=Some(120), got {err:?}"
    );

    let retry_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/works"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .mount(&retry_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/works"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "works": [] })))
        .mount(&retry_server)
        .await;
    let ok = execute_live_source_query(
        ws.path(),
        base_live_query("hexagon", "works", "tiling", &retry_server.uri()),
        0,
        "req-429-retry",
    )
    .await?;
    assert_eq!(ok["result"]["http_status"], json!(200));
    Ok(())
}

#[tokio::test]
async fn acquire_returns_metadata_and_encoding_warnings_and_import_sets_version_id() -> TestResult {
    let server = MockServer::start().await;
    let crossref_mojibake = json!({
        "message": {
            "DOI": "10.1007/bf01237249",
            "title": ["Die Signatur von Fl\u{fffd}chenb\u{fffd}ndeln and\u{00c2}\u{00a0}curvature"],
            "author": [
                {"given": "B.", "family": "\u{fffd}rsted"}
            ],
            "subject": ["Mathematics"]
        }
    });
    Mock::given(method("GET"))
        .and(path("/works/10.1007%2Fbf01237249"))
        .respond_with(ResponseTemplate::new(200).set_body_json(crossref_mojibake))
        .mount(&server)
        .await;
    let arxiv_atom = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom">
  <entry>
    <id>http://arxiv.org/abs/2601.00001v1</id>
    <title>Sharp Bounds for Grünbaum and Naszódi Bodies</title>
    <summary>Clean UTF-8 abstract.</summary>
    <author><name>Márton Naszódi</name></author>
    <arxiv:primary_category term="math.MG"/>
  </entry>
</feed>"#;
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .respond_with(ResponseTemplate::new(200).set_body_string(arxiv_atom))
        .mount(&server)
        .await;

    let endpoints = RegistryEndpoints {
        crossref_base: server.uri(),
        arxiv_base: server.uri(),
        default_pace_ms: 0,
        arxiv_pace_ms: 0,
        ..RegistryEndpoints::default()
    };
    let ws = TempDir::new()?;
    let cr = acquire_work(
        ws.path(),
        "crossref",
        "10.1007/bf01237249",
        "req-acq-cr",
        0,
        &endpoints,
    )
    .await?;
    let rev = extract_rev(&cr)?;
    assert!(cr["result"]["title"].as_str().is_some());
    assert_eq!(cr["result"]["authors"], json!(["B. \u{fffd}rsted"]));
    assert_eq!(cr["result"]["primary_category"], json!("Mathematics"));
    let enc_warnings = cr["result"]["encoding_warnings"]
        .as_array()
        .ok_or("expected encoding_warnings for Crossref payload containing U+FFFD and mojibake")?;
    assert!(!enc_warnings.is_empty());

    let ax = acquire_work(
        ws.path(),
        "arxiv",
        "2601.00001v1",
        "req-acq-ax",
        rev,
        &endpoints,
    )
    .await?;
    let rev = extract_rev(&ax)?;
    assert_eq!(
        ax["result"]["title"],
        json!("Sharp Bounds for Grünbaum and Naszódi Bodies")
    );
    assert_eq!(ax["result"]["authors"], json!(["Márton Naszódi"]));
    assert_eq!(ax["result"]["primary_category"], json!("math.MG"));
    assert!(ax["result"].get("encoding_warnings").is_none());

    let tex_path = ws.path().join("paper.tex");
    std::fs::write(
        &tex_path,
        "\\documentclass{article}\\begin{document}Hi\\end{document}",
    )?;
    let imp = import_fulltext_file_with_options(
        ws.path(),
        "arxiv:2601.00001v1",
        &tex_path,
        &sample_origin(),
        "req-imp-ax",
        rev,
        FulltextImportOptions::default(),
    )?;
    assert_eq!(imp["result"]["version_id"], json!("arxiv:2601.00001v1"));
    assert_eq!(
        imp["result"]["title"],
        json!("Sharp Bounds for Grünbaum and Naszódi Bodies")
    );
    Ok(())
}

#[test]
fn reading_rejects_cross_work_inspection_link_and_read_batch_explains_root_shape() -> TestResult {
    let ws = TempDir::new()?;
    let rev = init_v7_workspace(ws.path())?;
    let (rev, imp_a) = seed_fulltext_work_and_reading(
        ws.path(),
        rev,
        "arxiv:2604.11922v1",
        "read-a-seed",
        "Paper A body.",
    )?;
    let (rev, _imp_b) = seed_fulltext_work_and_reading(
        ws.path(),
        rev,
        "arxiv:2605.31356v1",
        "read-b-seed",
        "Paper B body.",
    )?;

    let bad_vid = record_reading(
        ws.path(),
        json!({
            "id": "read-b-bad-vid",
            "version_id": "arxiv:2605.31356v1",
            "depth": "fulltext",
            "note": "Read B.",
            "notes": sample_notes(),
            "inspections": [{
                "link": {
                    "version_id": "arxiv:2604.11922v1",
                    "source_id": imp_a["id"],
                    "artifact": imp_a["original"],
                }
            }]
        }),
        rev,
        "req-bad-vid",
    )
    .err()
    .ok_or("expected mismatched inspection link.version_id to fail")?
    .to_string();
    assert!(bad_vid.contains("reading_inspection_mismatch"), "{bad_vid}");

    let bad_sha = record_reading(
        ws.path(),
        json!({
            "id": "read-b-bad-sha",
            "version_id": "arxiv:2605.31356v1",
            "depth": "fulltext",
            "note": "Read B.",
            "notes": sample_notes(),
            "inspections": [{
                "link": {
                    "version_id": "arxiv:2605.31356v1",
                    "artifact": imp_a["original"],
                }
            }]
        }),
        rev,
        "req-bad-sha",
    )
    .err()
    .ok_or("expected mismatched inspection artifact.sha256 to fail")?
    .to_string();
    assert!(bad_sha.contains("reading_inspection_mismatch"), "{bad_sha}");

    let ok_read = record_reading(
        ws.path(),
        json!({
            "id": "read-a-good",
            "version_id": "arxiv:2604.11922v1",
            "depth": "fulltext",
            "note": "Read A.",
            "notes": sample_notes(),
            "inspections": [{
                "link": {
                    "version_id": "arxiv:2604.11922v1",
                    "source_id": imp_a["id"],
                    "artifact": imp_a["original"],
                }
            }]
        }),
        rev,
        "req-good-a",
    )?;
    let rev = extract_rev(&ok_read)?;

    let batch_err = record_reading_batch(ws.path(), json!({"readings": []}), rev, "req-batch-bad")
        .err()
        .ok_or("expected wrapped readings array to fail")?
        .to_string();
    assert!(
        batch_err.contains("items") && batch_err.contains("example read-batch"),
        "expected root-shape error mentioning items and example read-batch, got: {batch_err}"
    );
    Ok(())
}

#[test]
fn isolated_same_family_standing_scarcity_hint_and_multi_error_problem_value() -> TestResult {
    let ws = TempDir::new()?;
    let rev = init_v7_workspace(ws.path())?;
    let (rev, _) = seed_fulltext_work_and_reading(
        ws.path(),
        rev,
        "arxiv:2501.00001v1",
        "full-reading-1",
        "Survey text.",
    )?;
    let (rev, cas_ref) = seed_v7_statement_and_cas(ws.path(), rev)?;

    let mut pv =
        lookup_research_cli_example("problem-value-v7")?.ok_or("missing problem-value-v7")?;
    pv["auxiliary_claims"][0]["verification_standing"] = json!("single_family_degraded");
    pv["auxiliary_claims"][0]["falsification_audit"]["performer_independence"] =
        json!("isolated_same_family");
    pv["auxiliary_claims"][0]["falsification_audit"]["checks"][0]["artifact_ref"] = cas_ref.clone();

    let saved = record_problem_value(ws.path(), pv.clone(), rev, "req-pv-iso")?;
    let _rev = extract_rev(&saved)?;
    let readiness = assess_problem_post_readiness(ws.path())?;
    assert_eq!(
        readiness["auxiliary_claim_standing"],
        json!("single_family_degraded")
    );
    let obligations = readiness["unresolved_obligations"]
        .as_array()
        .or_else(|| readiness["obligations"].as_array())
        .ok_or("missing obligations array")?;
    assert!(
        !obligations
            .iter()
            .any(|item| item["code"] == json!("problem_auxiliary_claim_session_only")),
        "isolated_same_family should not raise problem_auxiliary_claim_session_only: {obligations:?}"
    );
    let exported = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    assert_eq!(
        exported["manifest"]["auxiliary_claim_standing"],
        json!("single_family_degraded")
    );

    let mut bad_multi = pv.clone();
    bad_multi["origin_mode"] = json!("not_a_real_origin");
    bad_multi["community_size"]["band"] = json!("specialist");
    bad_multi["accounts"]["boundaries"][0]["evidence"] = json!([]);
    let multi_err = preview_problem_value(ws.path(), &bad_multi)
        .err()
        .ok_or("expected multi-error preview failure")?
        .to_string();
    assert!(multi_err.contains("origin_mode"), "{multi_err}");
    assert!(multi_err.contains("community_size"), "{multi_err}");
    assert!(
        multi_err.contains("reading") && multi_err.contains("computation"),
        "expected admissible evidence kinds hint in scarcity error: {multi_err}"
    );

    let mut forged = pv;
    forged["auxiliary_claims"][0]["verification_standing"] = json!("cross_family_attested");
    forged["auxiliary_claims"][0]["falsification_audit"]["performer_independence"] =
        json!("isolated_same_family");
    assert!(preview_problem_value(ws.path(), &forged).is_err());
    Ok(())
}

#[tokio::test]
async fn citation_metadata_overlays_export_and_lookup_warns_on_mojibake() -> TestResult {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/works/10.1007%2Fbf01427946"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "message": {
                "DOI": "10.1007/bf01427946",
                "title": ["Die Signatur von Fl\u{fffd}chenb\u{fffd}ndeln"],
                "author": [{"given": "W.", "family": "Meyer"}],
                "issued": {"date-parts": [[1973]]}
            }
        })))
        .mount(&server)
        .await;
    let endpoints = RegistryEndpoints {
        crossref_base: server.uri(),
        default_pace_ms: 0,
        ..RegistryEndpoints::default()
    };

    let ws = TempDir::new()?;
    let rev = init_v7_workspace(ws.path())?;
    let acq = acquire_work(
        ws.path(),
        "crossref",
        "10.1007/bf01427946",
        "req-acq",
        rev,
        &endpoints,
    )
    .await?;
    let rev = extract_rev(&acq)?;

    let clean_tex = ws.path().join("clean-title.txt");
    let clean_body = "Die Signatur von Flächenbündeln by Werner Meyer (1973).";
    std::fs::write(&clean_tex, clean_body)?;
    let store = ResearchStore::open(ws.path(), false)?;
    let clean_art = store
        .build_artifact_store()
        .put_bytes(clean_body.as_bytes(), "text/plain")?;
    let title_str = "Die Signatur von Flächenbündeln";
    let meta = record_problem_citation_metadata(
        ws.path(),
        json!({
            "id": "cm-meyer",
            "work_id": "crossref:10.1007/bf01427946",
            "title": title_str,
            "authors": ["Werner Meyer"],
            "year": "1973",
            "artifact": clean_art,
            "title_byte_start": 0,
            "title_byte_end": title_str.len(),
        }),
        rev,
        "req-cm",
    )?;
    let rev = extract_rev(&meta)?;
    let stmt = record_problem_statement(
        ws.path(),
        json!({
            "id": "statement-1",
            "title": "Uniform bound following Meyer 1973",
            "area": "math.CO",
            "statement": "Following 10.1007/bf01427946, does a uniform bound hold?",
            "resolution_criteria": "Provide either a complete proof of the uniform bound or an explicit finite counterexample.",
            "cited_work_ids": ["crossref:10.1007/bf01427946"],
        }),
        rev,
        "req-stmt",
    )?;
    let _rev = extract_rev(&stmt)?;
    let exported = export_problem_bundle_with_kind(ws.path(), None, "problem-override")?;
    let dest = Path::new(
        exported["destination"]
            .as_str()
            .ok_or("missing destination")?,
    );
    let citations_text = std::fs::read_to_string(dest.join("citations.json"))?;
    assert!(
        citations_text.contains("Die Signatur von Flächenbündeln"),
        "expected UTF-8 override in citations.json, got: {citations_text}"
    );
    assert!(
        citations_text.contains("Werner Meyer") && !citations_text.contains('\u{fffd}'),
        "unexpected mojibake in citations.json: {citations_text}"
    );

    let refs_path = ws.path().join("mojibake-refs.json");
    std::fs::write(
        &refs_path,
        serde_json::to_vec(&json!([{
            "bibliography": {
                "doi": "10.1007/bf01427946",
                "title": "Die Signatur von Fl\u{fffd}chenb\u{fffd}ndeln",
                "authors": ["W. Meyer"],
                "year": 1973
            }
        }]))?,
    )?;
    let out_path = ws.path().join("report.json");
    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        cache_path: Some(ws.path().join("cache.json")),
        out_path: out_path.clone(),
        search_pages: 1,
        endpoints,
    })
    .await?;
    assert!(report.ok);
    assert!(report.all_verified);
    assert!(report.counts.warning >= 1);
    let entry_json = serde_json::to_value(&report.entries[0])?;
    assert!(
        entry_json["warnings"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "expected entry warnings in {entry_json}"
    );
    let formatted = format_lookup_report(&report, &out_path);
    assert!(formatted.contains("[warning]"), "{formatted}");
    Ok(())
}

#[test]
fn openness_supports_whitespace_normalization_and_explicit_coverage_note() -> TestResult {
    let ws = TempDir::new()?;
    let rev = init_v7_workspace(ws.path())?;
    let core_stmt = "For every finite set $A \\subset \\mathbb{Z}$,\n$$m_A \\le c$$ holds.";
    let stmt = record_problem_statement(
        ws.path(),
        json!({
            "id": "statement-1",
            "title": "Weak tiling peak constant",
            "area": "math.CO",
            "statement": core_stmt,
            "statement_details": "Extra proof background.",
            "resolution_criteria": "Provide either a complete proof of the uniform bound or an explicit finite counterexample.",
        }),
        rev,
        "req-stmt",
    )?;
    let rev = extract_rev(&stmt)?;
    let ws_search = record_literature_search(
        ws.path(),
        json!({
            "id": "s-short",
            "profile": "openness",
            "purpose": "direct",
            "question": "weak tiling peak",
            "source": "hexagon",
            "queries": ["weak tiling"],
            "coverage": [{"query": "weak tiling", "kind": "bounded_unordered", "inspected_count": 3}],
            "responses": [],
            "captured_at": "2026-12-11T00:00:00Z",
            "found_work_ids": [],
            "verdict": "novel-confirmed",
            "cited_work_ids": [],
            "impact": "Short keyword screen.",
            "gaps": [],
            "dispositions": {}
        }),
        rev,
        "req-s-short",
    )?;
    let rev = extract_rev(&ws_search)?;
    let _ws_norm = record_literature_search(
        ws.path(),
        json!({
            "id": "s-norm",
            "profile": "openness",
            "purpose": "direct",
            "question": "For every finite set $A \\subset \\mathbb{Z}$, $$m_A \\le c$$ holds.",
            "source": "arxiv",
            "queries": ["weak tiling"],
            "coverage": [{"query": "weak tiling", "kind": "bounded_unordered", "inspected_count": 3}],
            "responses": [],
            "captured_at": "2026-12-11T00:00:00Z",
            "found_work_ids": [],
            "verdict": "novel-confirmed",
            "cited_work_ids": [],
            "impact": "Normalized phrasing.",
            "gaps": [],
            "dispositions": {}
        }),
        rev,
        "req-s-norm",
    )?;

    let snap = ResearchStore::open(ws.path(), false)?.load_snapshot()?;
    let short_digest = compute_canonical_digest(&snap.list_kind("literature_search")["s-short"])?;
    let norm_digest = compute_canonical_digest(&snap.list_kind("literature_search")["s-norm"])?;

    validate_minimum_bindings(
        &json!({
            "schema_version": 2,
            "statement": core_stmt,
            "neighbours": [],
            "searches": [
                {"formulation": core_stmt, "search_digest": norm_digest},
                {
                    "formulation": core_stmt,
                    "search_digest": short_digest,
                    "coverage_note": "Short Hexagon keyword search targeting the weak tiling peak constant."
                }
            ]
        }),
        core_stmt,
        &snap,
    )?;

    let preview = export_openness_packet_with_options(
        ws.path(),
        json!({
            "minimum": {
                "schema_version": 2,
                "searches": [{
                    "formulation": core_stmt,
                    "search_id": "s-short",
                    "coverage_note": "Short Hexagon keyword search targeting the weak tiling peak constant."
                }]
            }
        }),
        None,
        false,
        true,
    )?;
    assert_eq!(preview["preview"], json!(true));

    let missing_err = validate_minimum_bindings(
        &json!({
            "schema_version": 2,
            "statement": core_stmt,
            "neighbours": [],
            "searches": [{"formulation": format!("{core_stmt}\n\n---\n\nExtra proof background."), "search_digest": short_digest}]
        }),
        core_stmt,
        &snap,
    )
    .err()
    .ok_or("expected full statement with details separator to fail formulation check")?
    .to_string();
    assert!(missing_err.contains("---"), "{missing_err}");
    Ok(())
}

#[test]
fn examples_include_expected_aliases_and_v7_fields() -> TestResult {
    assert_eq!(
        lookup_research_cli_example("problem-forming")?,
        lookup_research_cli_example("forming")?
    );
    let assessment =
        lookup_research_cli_example("problem-assessment")?.ok_or("missing problem-assessment")?;
    let nat = assessment["grades"]["naturalness"]
        .as_u64()
        .ok_or("missing integer grades.naturalness in problem-assessment example")?;
    assert!(nat <= 3);

    let outcome = lookup_research_cli_example("problem-form-outcome")?
        .ok_or("missing problem-form-outcome")?;
    assert!(outcome.get("counterexample").is_some());
    let refuted = lookup_research_cli_example("problem-form-outcome-refuted")?
        .ok_or("missing problem-form-outcome-refuted")?;
    assert_eq!(refuted["standing"], json!("refuted"));
    assert!(refuted["counterexample"].as_str().is_some());
    let candidate = lookup_research_cli_example("problem-form-outcome-candidate")?
        .ok_or("missing problem-form-outcome-candidate")?;
    assert_eq!(candidate["disposition"], json!("taken_up_as_candidate"));
    assert!(candidate["candidate_id"].as_str().is_some());

    let stmt =
        lookup_research_cli_example("problem-statement")?.ok_or("missing problem-statement")?;
    assert!(stmt["statement_details"].as_str().is_some());

    let cm = lookup_research_cli_example("problem-citation-metadata")?
        .ok_or("missing problem-citation-metadata")?;
    assert!(cm["work_id"].as_str().is_some());
    assert!(cm["title_byte_end"].as_u64().is_some());

    let import_ft =
        lookup_research_cli_example("import-fulltext")?.ok_or("missing import-fulltext")?;
    assert!(import_ft["usage"].as_str().is_some());
    assert!(import_ft.get("origin").is_none());
    Ok(())
}

#[test]
fn prepare_math_receipt_reuses_rejected_rate_limited_only() -> TestResult {
    let dir = TempDir::new()?;
    let receipt_path = dir.path().join("receipt.json");
    std::fs::write(
        &receipt_path,
        serde_json::to_vec(&json!({
            "submission_state": "rejected_rate_limited",
            "public_id": null,
            "creation_http_status": 429
        }))?,
    )?;
    let (out_path, receipt) = prepare_math_receipt(
        Some(&receipt_path),
        "https://www.exactory.ai",
        &json!({"title": "Retry"}),
        &json!({"valid": true}),
    )?;
    assert_eq!(out_path, receipt_path);
    assert_eq!(receipt["submission_state"], json!("outcome_unknown"));

    // Existing outcome_unknown receipt must still be refused fail-closed.
    assert!(
        prepare_math_receipt(
            Some(&receipt_path),
            "https://www.exactory.ai",
            &json!({"title": "Retry"}),
            &json!({"valid": true}),
        )
        .is_err()
    );
    Ok(())
}
