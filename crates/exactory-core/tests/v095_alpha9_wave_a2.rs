use std::error::Error;

use exactory_core::acquisition::{FulltextOrigin, acquire_work, import_fulltext_file};
use exactory_core::check::RegistryEndpoints;
use exactory_core::error::CoreError;
use exactory_core::research::{record_availability, record_literature_search, record_reading};
use exactory_core::store::ResearchStore;
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const EMPTY_ATOM_FEED_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"
      xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/">
  <opensearch:totalResults>0</opensearch:totalResults>
</feed>"#;

const HTML_200_BODY_STR: &str = "<!DOCTYPE html><html><body>No matching record</body></html>";
const MALFORMED_ATOM_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"><entry><id>https://hexagonmath.org/abs/2612.01095v1</feed>"#;
const INVALID_UTF8_BYTES: &[u8] = &[0xff, 0xfe, 0x3c, 0x66];

fn build_test_endpoints(base_uri: &str) -> RegistryEndpoints {
    RegistryEndpoints {
        arxiv_base: base_uri.to_string(),
        hexagon_base: base_uri.to_string(),
        crossref_base: base_uri.to_string(),
        datacite_base: base_uri.to_string(),
        openalex_base: base_uri.to_string(),
        pubmed_base: base_uri.to_string(),
        default_pace_ms: 0,
        arxiv_pace_ms: 0,
        ..Default::default()
    }
}

fn build_single_entry_atom(entry_url: &str, title: &str, summary: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"
      xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/"
      xmlns:arxiv="http://arxiv.org/schemas/atom">
  <opensearch:totalResults>1</opensearch:totalResults>
  <entry>
    <id>{entry_url}</id>
    <published>2026-12-01T00:00:00Z</published>
    <updated>2026-12-02T00:00:00Z</updated>
    <title>{title}</title>
    <summary>{summary}</summary>
    <author><name>Emmy Noether</name></author>
    <arxiv:doi>10.1234/hex.2612.01095</arxiv:doi>
  </entry>
</feed>"#
    )
}

fn build_seven_notes() -> Value {
    json!({
        "problem": { "text": "algebraic invariant question", "status": "present" },
        "claims": { "text": "main structural equivalence", "status": "present" },
        "assumptions": { "text": "finite-dimensional space", "status": "present" },
        "methods": { "text": "homological reduction", "status": "present" },
        "evidence": { "text": "theorem 2.1 proof", "status": "present" },
        "limitations": { "text": "characteristic zero only", "status": "present" },
        "relevance": { "text": "direct comparison", "status": "present" }
    })
}

fn build_availability_payload(id: &str, version_id: &str, source_id: &str) -> Value {
    json!({
        "id": id,
        "profile": "research",
        "version_id": version_id,
        "depth": "abstract",
        "source_ids": [source_id],
        "reason": "verified absence in registry feed",
        "policy": {
            "id": "atom-absence-v1",
            "minimum_attempts": 1,
            "allowed_statuses": [200],
            "rationale": "atom query endpoint returns HTTP 200 for absent IDs"
        }
    })
}

fn build_search_payload(id: &str) -> Value {
    json!({
        "id": id,
        "profile": "research",
        "purpose": "direct",
        "question": "Are closely related bounds known?",
        "queries": ["spectral gap invariant"],
        "responses": [],
        "captured_at": "2026-12-10T00:00:00Z",
        "found_work_ids": [],
        "verdict": "novel-confirmed",
        "cited_work_ids": [],
        "impact": "confirms absence of direct overlap",
        "gaps": [],
        "dispositions": {}
    })
}

fn build_captured_http_200_source(
    source_id: &str,
    provider: &str,
    requested_identifier: Option<&str>,
    response: Value,
) -> Value {
    let mut record = json!({
        "id": source_id,
        "provider": provider,
        "http_status": 200,
        "status": "captured",
        "response_complete": true,
        "response": response
    });
    if let Some(req_id) = requested_identifier
        && let Some(obj) = record.as_object_mut()
    {
        obj.insert(
            "requested_identifier".into(),
            Value::String(req_id.to_string()),
        );
    }
    record
}

#[tokio::test]
async fn empty_atom_200_never_mutates_store_or_proves_unparsed_absence()
-> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(EMPTY_ATOM_FEED_XML.as_bytes(), "application/atom+xml"),
        )
        .mount(&server)
        .await;

    let endpoints = build_test_endpoints(&server.uri());
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;

    let hex_err = acquire_work(
        ws.path(),
        "hexagon",
        "2612.99991v1",
        "req-hex-empty",
        0,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected empty Hexagon HTTP 200 feed to fail")?;
    assert!(matches!(hex_err, CoreError::Validation(_)));
    assert!(hex_err.to_string().contains("source_not_found:"));

    let arxiv_err = acquire_work(
        ws.path(),
        "arxiv",
        "2501.99991v1",
        "req-arxiv-empty",
        0,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected empty arXiv HTTP 200 feed to fail")?;
    assert!(matches!(arxiv_err, CoreError::Validation(_)));
    assert!(arxiv_err.to_string().contains("source_not_found:"));

    let empty_snapshot = store.load_snapshot()?;
    assert_eq!(empty_snapshot.revision, 0);
    assert!(empty_snapshot.list_kind("source").is_empty());
    assert!(empty_snapshot.list_kind("work").is_empty());

    let artifacts = store.build_artifact_store();
    let html_ref = artifacts.put_bytes(HTML_200_BODY_STR.as_bytes(), "text/html")?;
    let malformed_ref =
        artifacts.put_bytes(MALFORMED_ATOM_XML.as_bytes(), "application/atom+xml")?;
    let invalid_utf8_ref = artifacts.put_bytes(INVALID_UTF8_BYTES, "application/atom+xml")?;
    let empty_ref = artifacts.put_bytes(EMPTY_ATOM_FEED_XML.as_bytes(), "application/atom+xml")?;
    let bom_empty_bytes = format!("\u{feff}{EMPTY_ATOM_FEED_XML}").into_bytes();
    let bom_empty_ref = artifacts.put_bytes(&bom_empty_bytes, "application/atom+xml")?;
    let crossref_json_ref = artifacts.put_bytes(br#"{"status":"ok"}"#, "application/json")?;
    let matching_xml = build_single_entry_atom(
        "https://hexagonmath.org/abs/2612.99999v2",
        "Matching Alias",
        "Same base work ID with newer version suffix.",
    );
    let matching_ref = artifacts.put_bytes(matching_xml.as_bytes(), "application/atom+xml")?;
    let other_xml = build_single_entry_atom(
        "https://hexagonmath.org/abs/2612.88888v1",
        "Different Work",
        "Unrelated Hexagon record.",
    );
    let other_ref = artifacts.put_bytes(other_xml.as_bytes(), "application/atom+xml")?;

    let seeded = store.mutate("seed.sources", json!({}), 0, "req-seed-atom", |tx| {
        tx.put_record(
            "source",
            "src-hex-html",
            build_captured_http_200_source(
                "src-hex-html",
                "hexagon",
                Some("2612.99999v1"),
                json!(html_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-malformed",
            build_captured_http_200_source(
                "src-hex-malformed",
                "hexagon",
                Some("2612.99999v1"),
                json!(malformed_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-utf8",
            build_captured_http_200_source(
                "src-hex-utf8",
                "hexagon",
                Some("2612.99999v1"),
                json!(invalid_utf8_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-missing",
            build_captured_http_200_source(
                "src-hex-missing",
                "hexagon",
                Some("2612.99999v1"),
                Value::Null,
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-matching",
            build_captured_http_200_source(
                "src-hex-matching",
                "hexagon",
                Some("2612.99999v1"),
                json!(matching_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-wrong-target",
            build_captured_http_200_source(
                "src-hex-wrong-target",
                "hexagon",
                Some("2612.88888v1"),
                json!(empty_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-unbound",
            build_captured_http_200_source("src-hex-unbound", "hexagon", None, json!(empty_ref)),
        )?;
        tx.put_record(
            "source",
            "src-crossref-200",
            build_captured_http_200_source(
                "src-crossref-200",
                "crossref",
                Some("10.1234/hex.2612.99999"),
                json!(crossref_json_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-empty",
            build_captured_http_200_source(
                "src-hex-empty",
                "hexagon",
                Some("2612.99999v1"),
                json!(empty_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-bom-empty",
            build_captured_http_200_source(
                "src-hex-bom-empty",
                "hexagon",
                Some("2612.99999v1"),
                json!(bom_empty_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-hex-other",
            build_captured_http_200_source(
                "src-hex-other",
                "hexagon",
                Some("2612.99999v1"),
                json!(other_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-arxiv-html",
            build_captured_http_200_source(
                "src-arxiv-html",
                "arxiv",
                Some("2501.00001v1"),
                json!(html_ref),
            ),
        )?;
        tx.put_record(
            "source",
            "src-arxiv-empty",
            build_captured_http_200_source(
                "src-arxiv-empty",
                "arxiv",
                Some("2501.00001v1"),
                json!(empty_ref),
            ),
        )?;
        Ok(json!({}))
    })?;
    let mut rev = seeded["revision"].as_u64().ok_or("missing seed revision")?;

    for (case_id, version_id, source_id) in [
        ("av-hex-html", "hexagon:2612.99999v1", "src-hex-html"),
        (
            "av-hex-malformed",
            "hexagon:2612.99999v1",
            "src-hex-malformed",
        ),
        ("av-hex-utf8", "hexagon:2612.99999v1", "src-hex-utf8"),
        ("av-hex-missing", "hexagon:2612.99999v1", "src-hex-missing"),
        (
            "av-hex-matching",
            "hexagon:2612.99999v1",
            "src-hex-matching",
        ),
        (
            "av-hex-wrong-target",
            "hexagon:2612.99999v1",
            "src-hex-wrong-target",
        ),
        ("av-hex-unbound", "hexagon:2612.99999v1", "src-hex-unbound"),
        (
            "av-hex-crossref-200",
            "hexagon:2612.99999v1",
            "src-crossref-200",
        ),
        ("av-arxiv-html", "arxiv:2501.00001v1", "src-arxiv-html"),
    ] {
        let err = record_availability(
            ws.path(),
            build_availability_payload(case_id, version_id, source_id),
            rev,
            &format!("req-{case_id}"),
        )
        .err()
        .ok_or_else(|| format!("expected availability case '{case_id}' to fail"))?;
        assert!(matches!(err, CoreError::Validation(_)));
    }
    assert_eq!(store.load_snapshot()?.revision, rev);

    for (case_id, version_id, source_id) in [
        ("av-hex-empty", "hexagon:2612.99999v1", "src-hex-empty"),
        (
            "av-hex-bom-empty",
            "hexagon:2612.99999v1",
            "src-hex-bom-empty",
        ),
        ("av-hex-other", "hexagon:2612.99999v1", "src-hex-other"),
        ("av-arxiv-empty", "arxiv:2501.00001v1", "src-arxiv-empty"),
    ] {
        let receipt = record_availability(
            ws.path(),
            build_availability_payload(case_id, version_id, source_id),
            rev,
            &format!("req-{case_id}"),
        )?;
        let next_rev = receipt["revision"]
            .as_u64()
            .ok_or("missing availability revision")?;
        assert_eq!(next_rev, rev + 1);
        rev = next_rev;
    }

    Ok(())
}

#[tokio::test]
async fn acquire_work_strips_redundant_hexagon_prefix() -> Result<(), Box<dyn Error>> {
    let server = MockServer::start().await;
    let body = build_single_entry_atom(
        "https://hexagonmath.org/abs/2612.01095v1",
        "Sample Hexagon Result",
        "Abstract body for hexagon entry.",
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2612.01095v1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "application/atom+xml"),
        )
        .mount(&server)
        .await;

    let endpoints = build_test_endpoints(&server.uri());
    let ws = tempdir()?;

    let receipt = acquire_work(
        ws.path(),
        "hexagon",
        "hexagon:2612.01095v1",
        "req-hex-prefixed",
        0,
        &endpoints,
    )
    .await?;
    assert_eq!(receipt["revision"], json!(1));
    assert_eq!(receipt["result"]["provider"], json!("hexagon"));
    assert_eq!(receipt["result"]["work_id"], json!("hexagon:2612.01095v1"));

    let store = ResearchStore::open(ws.path(), false)?;
    let snapshot = store.load_snapshot()?;
    assert!(
        snapshot
            .get_record("work", "hexagon:hexagon:2612.01095v1")
            .is_none()
    );
    let work = snapshot
        .get_record("work", "hexagon:2612.01095v1")
        .ok_or("missing normalized Hexagon work record")?;
    assert_eq!(work["provider"], json!("hexagon"));
    assert_eq!(
        work["url"],
        json!("https://hexagonmath.org/abs/2612.01095v1")
    );
    assert_eq!(work["title"], json!("Sample Hexagon Result"));
    assert_eq!(work["authors"], json!(["Emmy Noether"]));
    assert_eq!(work["summary"], json!("Abstract body for hexagon entry."));
    assert_eq!(work["published"], json!("2026-12-01T00:00:00Z"));
    assert_eq!(work["updated"], json!("2026-12-02T00:00:00Z"));
    assert_eq!(work["doi"], json!("10.1234/hex.2612.01095"));

    let foreign_hex_err = acquire_work(
        ws.path(),
        "hexagon",
        "arxiv:2612.01095v1",
        "req-hex-foreign",
        1,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected foreign arxiv: prefix on hexagon provider to fail")?;
    assert!(matches!(foreign_hex_err, CoreError::Validation(_)));

    let empty_hex_err = acquire_work(
        ws.path(),
        "hexagon",
        "hexagon:   ",
        "req-hex-blank",
        1,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected blank hexagon: identifier to fail")?;
    assert!(matches!(empty_hex_err, CoreError::Validation(_)));

    let foreign_arxiv_err = acquire_work(
        ws.path(),
        "arxiv",
        "hexagon:2612.01095v1",
        "req-arxiv-foreign",
        1,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected foreign hexagon: prefix on arxiv provider to fail")?;
    assert!(matches!(foreign_arxiv_err, CoreError::Validation(_)));

    let dup_hex_err = acquire_work(
        ws.path(),
        "hexagon",
        "hexagon:hexagon:2612.01095v1",
        "req-hex-duplicate",
        1,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected duplicate hexagon: prefix to fail")?;
    assert!(matches!(dup_hex_err, CoreError::Validation(_)));
    assert!(dup_hex_err.to_string().contains("duplicate"));

    let arxiv_url_err = acquire_work(
        ws.path(),
        "hexagon",
        "https://arxiv.org/abs/2612.01095v1",
        "req-hex-arxiv-url",
        1,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected arXiv URL on hexagon provider to fail")?;
    assert!(matches!(arxiv_url_err, CoreError::Validation(_)));

    let url_prefix_err = acquire_work(
        ws.path(),
        "hexagon",
        "url:2612.01095v1",
        "req-hex-url-prefix",
        1,
        &endpoints,
    )
    .await
    .err()
    .ok_or("expected url: prefix on hexagon provider to fail")?;
    assert!(matches!(url_prefix_err, CoreError::Validation(_)));

    assert_eq!(store.load_snapshot()?.revision, 1);
    Ok(())
}

#[test]
fn import_fulltext_and_capture_matching_support_hexagon_version_aliases_and_reject_pubmed()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let text_path = ws.path().join("hexagon-paper.txt");
    std::fs::write(&text_path, "Full text of the Hexagon preprint.")?;
    let origin = FulltextOrigin {
        saved_by: "researcher".into(),
        obtained_from: "https://hexagonmath.org/abs/2612.01095v1".into(),
        obtained_at: "2026-12-10T00:00:00Z".into(),
        statement: "Saved open-access text locally.".into(),
    };

    let imported = import_fulltext_file(
        ws.path(),
        "hexagon:2612.01095v1",
        &text_path,
        &origin,
        "req-import-hex",
        0,
    )?;
    let rev_after_import = imported["revision"]
        .as_u64()
        .ok_or("missing import revision")?;

    // P1-6: Unversioned and cross-revision aliases must NOT match a versioned fulltext capture.
    for (bad_id, bad_ver) in [
        ("read-hex-unversioned", "hexagon:2612.01095"),
        ("read-hex-v2", "hexagon:2612.01095v2"),
    ] {
        let rev_mismatch_err = record_reading(
            ws.path(),
            json!({
                "id": bad_id,
                "version_id": bad_ver,
                "depth": "fulltext",
                "note": "Checked main theorem and proof steps.",
                "notes": build_seven_notes()
            }),
            rev_after_import,
            &format!("req-{bad_id}"),
        )
        .err()
        .ok_or_else(|| format!("expected {bad_ver} not to match hexagon:2612.01095v1 capture"))?;
        assert!(matches!(rev_mismatch_err, CoreError::Validation(_)));
        assert!(
            rev_mismatch_err
                .to_string()
                .contains("fulltext_capture_missing"),
            "{bad_ver}: expected fulltext_capture_missing, got: {rev_mismatch_err}"
        );
    }

    // Exact version_id match succeeds.
    let reading = record_reading(
        ws.path(),
        json!({
            "id": "read-hex-exact",
            "version_id": "hexagon:2612.01095v1",
            "depth": "fulltext",
            "note": "Checked main theorem and proof steps.",
            "notes": build_seven_notes()
        }),
        rev_after_import,
        "req-read-hex-exact",
    )?;
    let rev_after_reading = reading["revision"]
        .as_u64()
        .ok_or("missing reading revision")?;

    let cross_registry_err = record_reading(
        ws.path(),
        json!({
            "id": "read-arxiv-cross",
            "version_id": "arxiv:2612.01095",
            "depth": "fulltext",
            "note": "Should not match a Hexagon fulltext capture.",
            "notes": build_seven_notes()
        }),
        rev_after_reading,
        "req-read-arxiv-cross",
    )
    .err()
    .ok_or("expected arxiv: reading not to match hexagon: fulltext capture")?;
    assert!(matches!(cross_registry_err, CoreError::Validation(_)));
    assert!(
        cross_registry_err
            .to_string()
            .contains("fulltext_capture_missing")
    );

    let pubmed_err = import_fulltext_file(
        ws.path(),
        "pubmed:12345678",
        &text_path,
        &origin,
        "req-import-pubmed",
        rev_after_reading,
    )
    .err()
    .ok_or("expected pubmed: fulltext import to be rejected")?;
    assert!(matches!(pubmed_err, CoreError::Validation(_)));

    let nested_err = import_fulltext_file(
        ws.path(),
        "hexagon:pubmed:12345678",
        &text_path,
        &origin,
        "req-import-nested-pubmed",
        rev_after_reading,
    )
    .err()
    .ok_or("expected nested registered prefix fulltext import to be rejected")?;
    assert!(matches!(nested_err, CoreError::Validation(_)));

    Ok(())
}

#[test]
fn record_literature_search_defaults_provenance_and_rejects_external_cli_captured()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;

    let legacy_payload = build_search_payload("search-legacy");
    let seeded = store.mutate(
        "literature.search",
        legacy_payload.clone(),
        0,
        "req-search-legacy",
        |tx| {
            tx.put_record("literature_search", "search-legacy", legacy_payload.clone())?;
            Ok(legacy_payload.clone())
        },
    )?;
    let mut rev = seeded["revision"]
        .as_u64()
        .ok_or("missing legacy revision")?;

    let replayed = record_literature_search(ws.path(), legacy_payload, 0, "req-search-legacy")?;
    assert_eq!(replayed["result"].get("provenance"), None);
    assert_eq!(replayed["result"].get("registry"), None);

    let mut legacy_cli_payload = build_search_payload("search-legacy-cli");
    if let Some(obj) = legacy_cli_payload.as_object_mut() {
        obj.insert("provenance".into(), json!("cli_captured"));
    }
    let seeded_cli = store.mutate(
        "literature.search",
        legacy_cli_payload.clone(),
        rev,
        "req-search-legacy-cli",
        |tx| {
            tx.put_record(
                "literature_search",
                "search-legacy-cli",
                legacy_cli_payload.clone(),
            )?;
            Ok(legacy_cli_payload.clone())
        },
    )?;
    rev = seeded_cli["revision"]
        .as_u64()
        .ok_or("missing legacy cli revision")?;
    let replayed_cli =
        record_literature_search(ws.path(), legacy_cli_payload, 0, "req-search-legacy-cli")?;
    assert_eq!(replayed_cli["result"]["provenance"], json!("cli_captured"));

    let default_receipt = record_literature_search(
        ws.path(),
        build_search_payload("search-default"),
        rev,
        "req-search-default",
    )?;
    assert_eq!(
        default_receipt["result"]["provenance"],
        json!("caller_supplied")
    );
    assert_eq!(default_receipt["result"].get("registry"), None);
    rev = default_receipt["revision"]
        .as_u64()
        .ok_or("missing default search revision")?;

    let mut hex_payload = build_search_payload("search-hexagon");
    if let Some(obj) = hex_payload.as_object_mut() {
        obj.insert("registry".into(), json!("HEXAGON"));
    }
    let hex_receipt = record_literature_search(ws.path(), hex_payload, rev, "req-search-hexagon")?;
    assert_eq!(hex_receipt["result"]["registry"], json!("hexagon"));
    assert_eq!(
        hex_receipt["result"]["provenance"],
        json!("caller_supplied")
    );
    rev = hex_receipt["revision"]
        .as_u64()
        .ok_or("missing hexagon search revision")?;

    let mut other_payload = build_search_payload("search-other");
    if let Some(obj) = other_payload.as_object_mut() {
        obj.insert("registry".into(), json!("other"));
        obj.insert("provenance".into(), json!("caller_supplied"));
    }
    let other_receipt =
        record_literature_search(ws.path(), other_payload, rev, "req-search-other")?;
    assert_eq!(other_receipt["result"]["registry"], json!("other"));
    assert_eq!(
        other_receipt["result"]["provenance"],
        json!("caller_supplied")
    );
    rev = other_receipt["revision"]
        .as_u64()
        .ok_or("missing other search revision")?;

    let mut bogus_registry = build_search_payload("search-bogus");
    if let Some(obj) = bogus_registry.as_object_mut() {
        obj.insert("registry".into(), json!("bogus"));
    }
    let bogus_err = record_literature_search(ws.path(), bogus_registry, rev, "req-search-bogus")
        .err()
        .ok_or("expected unknown registry to fail")?;
    assert!(matches!(bogus_err, CoreError::Validation(_)));

    let mut cli_captured = build_search_payload("search-cli-captured");
    if let Some(obj) = cli_captured.as_object_mut() {
        obj.insert("provenance".into(), json!("cli_captured"));
    }
    let prov_err = record_literature_search(ws.path(), cli_captured, rev, "req-search-cli")
        .err()
        .ok_or("expected external cli_captured provenance to fail")?;
    assert!(matches!(prov_err, CoreError::Validation(_)));

    let snapshot = store.load_snapshot()?;
    assert_eq!(snapshot.revision, rev);
    let stored_default = snapshot
        .get_record("literature_search", "search-default")
        .ok_or("missing stored default search")?;
    assert_eq!(stored_default["provenance"], json!("caller_supplied"));
    Ok(())
}
