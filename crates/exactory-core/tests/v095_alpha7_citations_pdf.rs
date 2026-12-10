use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, acquire_work, import_fulltext_file,
    import_fulltext_file_with_options,
};
use exactory_core::check::{LookupOptions, LookupSource, RegistryEndpoints, lookup_citations};
use exactory_core::error::CoreError;
use exactory_core::store::{ArtifactRef, ResearchStore};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn build_endpoints(base: &str) -> RegistryEndpoints {
    RegistryEndpoints {
        crossref_base: base.into(),
        datacite_base: base.into(),
        arxiv_base: base.into(),
        hexagon_base: base.into(),
        openalex_base: base.into(),
        pubmed_base: base.into(),
        contact_email: Some("test@exactory.ai".into()),
        crossref_api_key: None,
        openalex_api_key: None,
        default_pace_ms: 0,
        arxiv_pace_ms: 0,
    }
}

fn build_passer_crossref_body() -> Vec<u8> {
    r#"{
  "message": {
    "DOI": "10.7900/jot.2019dec16.2278",
    "type": "journal-article",
    "title": ["Matrix range characterizations of operator system properties"],
    "author": [
      {"given": "Benjamin W.", "family": "Passer"},
      {"name": "Department of Mathematics, United States Naval Academy, Annapolis, MD, 21402, U.S.A.", "sequence": "first"},
      {"given": "Vern I.", "family": "Paulsen"},
      {"name": "Institute for Quantum Computing and Department of Pure Mathematics, University of Waterloo, Waterloo, ON, Canada"}
    ],
    "published": {"date-parts": [[2021]]}
  }
}"#
    .as_bytes()
    .to_vec()
}

fn build_arxiv_atom_feed(arxiv_id: &str, published: &str, title: &str, authors: &[&str]) -> String {
    let mut author_xml = String::new();
    for author in authors {
        author_xml.push_str("    <author><name>");
        author_xml.push_str(author);
        author_xml.push_str("</name></author>\n");
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<feed xmlns=\"http://www.w3.org/2005/Atom\">\n\
  <entry>\n\
    <id>http://arxiv.org/abs/{arxiv_id}</id>\n\
    <published>{published}</published>\n\
    <title>{title}</title>\n\
{author_xml}\
  </entry>\n\
</feed>\n"
    )
}

fn build_fulltext_origin() -> FulltextOrigin {
    FulltextOrigin {
        saved_by: "test-runner".into(),
        obtained_from: "https://example.org/paper.pdf".into(),
        obtained_at: "2026-12-10T00:00:00Z".into(),
        statement: "Synthetic PDF fixture created for integration testing.".into(),
    }
}

fn write_refs_json(dir: &Path, payload: &Value) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let refs_path = dir.join("refs.json");
    let encoded = serde_json::to_vec_pretty(payload)?;
    fs::write(&refs_path, encoded)?;
    Ok(refs_path)
}

#[tokio::test]
async fn acquires_crossref_work_filtering_affiliation_only_authors_and_preserving_raw_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let raw_body = build_passer_crossref_body();
    Mock::given(method("GET"))
        .and(path("/works/10.7900%2Fjot.2019dec16.2278"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(raw_body.clone(), "application/json"))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let response = acquire_work(
        ws.path(),
        "crossref",
        "10.7900/jot.2019dec16.2278",
        "req-acquire-passer-1",
        0,
        &build_endpoints(&server.uri()),
    )
    .await?;
    assert_eq!(response.get("revision"), Some(&json!(1)));

    let store = ResearchStore::open(ws.path(), false)?;
    let snapshot = store.load_snapshot()?;
    let work = snapshot
        .get_record("work", "crossref:10.7900/jot.2019dec16.2278")
        .ok_or("missing stored crossref work record")?;
    assert_eq!(
        work.get("authors"),
        Some(&json!(["Benjamin W. Passer", "Vern I. Paulsen"]))
    );

    let artifact_value = work
        .get("response")
        .ok_or("missing work response artifact ref")?
        .clone();
    let artifact: ArtifactRef = serde_json::from_value(artifact_value)?;
    let stored_bytes = store.build_artifact_store().read_verified(&artifact)?;
    assert_eq!(stored_bytes, raw_body);
    Ok(())
}

#[tokio::test]
async fn acquires_crossref_work_stripping_inline_mathml_and_preserving_raw_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let raw_body = r#"{
  "message": {
    "DOI": "10.1103/PhysRevA.61.062302",
    "type": "journal-article",
    "title": ["Separability in<mml:math xmlns:mml=\"http://www.w3.org/1998/Math/MathML\" display=\"inline\"><mml:mn>2</mml:mn><mml:mo>×</mml:mo><mml:mi>N</mml:mi></mml:math>composite quantum systems"],
    "author": [
      {"given": "Barbara", "family": "Kraus"},
      {"given": "J. I.", "family": "Cirac"},
      {"given": "S.", "family": "Karnas"},
      {"given": "M.", "family": "Lewenstein"}
    ],
    "published": {"date-parts": [[2000]]}
  }
}"#
    .as_bytes()
    .to_vec();
    Mock::given(method("GET"))
        .and(path("/works/10.1103%2FPhysRevA.61.062302"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(raw_body.clone(), "application/json"))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let response = acquire_work(
        ws.path(),
        "crossref",
        "10.1103/PhysRevA.61.062302",
        "req-acquire-mathml-1",
        0,
        &build_endpoints(&server.uri()),
    )
    .await?;
    assert_eq!(response.get("revision"), Some(&json!(1)));

    let store = ResearchStore::open(ws.path(), false)?;
    let snapshot = store.load_snapshot()?;
    let work = snapshot
        .get_record("work", "crossref:10.1103/PhysRevA.61.062302")
        .ok_or("missing stored crossref work record")?;
    let title = work
        .get("title")
        .and_then(Value::as_str)
        .ok_or("missing stored work title")?;
    assert_eq!(title, "Separability in 2×N composite quantum systems");
    assert!(!title.contains("<mml:"));

    let artifact_value = work
        .get("response")
        .ok_or("missing work response artifact ref")?
        .clone();
    let artifact: ArtifactRef = serde_json::from_value(artifact_value)?;
    let stored_bytes = store.build_artifact_store().read_verified(&artifact)?;
    assert_eq!(stored_bytes, raw_body);
    Ok(())
}

#[tokio::test]
async fn verifies_refs_json_crossref_entry_with_affiliation_only_author_records()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/works/10.7900%2Fjot.2019dec16.2278"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(build_passer_crossref_body(), "application/json"),
        )
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let refs_path = write_refs_json(
        ws.path(),
        &json!([
            {
                "bibliography": {
                    "doi": "10.7900/jot.2019dec16.2278",
                    "title": "Matrix range characterizations of operator system properties",
                    "authors": ["Benjamin W. Passer", "Vern I. Paulsen"],
                    "year": 2021
                }
            }
        ]),
    )?;

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: ws.path().join("out/citation-check.json"),
        cache_path: None,
        search_pages: 1,
        endpoints: build_endpoints(&server.uri()),
    })
    .await?;
    let entry = report.entries.first().ok_or("missing citation entry")?;
    assert_eq!(entry.status, "verified");
    assert_eq!(report.counts.verified, 1);
    assert_eq!(report.counts.blocking, 0);
    assert!(report.ok);
    Ok(())
}

#[tokio::test]
async fn verifies_dual_identifier_entry_via_arxiv_when_crossref_adds_article()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/works/10.4310%2FMRL.2017.v24.n3.a3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "message": {
                "DOI": "10.4310/MRL.2017.v24.n3.a3",
                "type": "journal-article",
                "title": ["On the Chern\u{2013}Yamabe problem"],
                "author": [
                    {"given": "Daniele", "family": "Angella"},
                    {"given": "Simone", "family": "Calamai"},
                    {"given": "Cristiano", "family": "Spotti"}
                ],
                "published": {"date-parts": [[2017]]}
            }
        })))
        .mount(&server)
        .await;
    let arxiv_body = build_arxiv_atom_feed(
        "1501.02638v2",
        "2015-01-12T00:00:00Z",
        "On Chern-Yamabe problem",
        &["Daniele Angella", "Simone Calamai", "Cristiano Spotti"],
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "1501.02638v2"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(arxiv_body, "application/atom+xml"))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let refs_path = write_refs_json(
        ws.path(),
        &json!([
            {
                "bibliography": {
                    "arxivId": "1501.02638v2",
                    "doi": "10.4310/MRL.2017.v24.n3.a3",
                    "title": "On Chern-Yamabe problem",
                    "authors": ["Daniele Angella", "Simone Calamai", "Cristiano Spotti"]
                }
            }
        ]),
    )?;

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: ws.path().join("out/citation-check.json"),
        cache_path: None,
        search_pages: 1,
        endpoints: build_endpoints(&server.uri()),
    })
    .await?;
    let entry = report.entries.first().ok_or("missing citation entry")?;
    assert_eq!(entry.status, "verified");
    assert_eq!(report.counts.verified, 1);
    assert_eq!(report.counts.blocking, 0);
    assert!(report.ok);
    Ok(())
}

#[tokio::test]
async fn verifies_dual_identifier_entry_via_arxiv_when_crossref_drops_inline_math()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/works/10.1112%2FS0010437X19007796"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "message": {
                "DOI": "10.1112/S0010437X19007796",
                "type": "journal-article",
                "title": ["On the -problem for restrictions of complex reflection arrangements"],
                "author": [
                    {"given": "Nils", "family": "Amend"},
                    {"given": "Pierre", "family": "Deligne"},
                    {"given": "Gerhard", "family": "Röhrle"}
                ],
                "published": {"date-parts": [[2020]]}
            }
        })))
        .mount(&server)
        .await;
    let full_title = "On the $K(π, 1)$-problem for restrictions of complex reflection arrangements";
    let arxiv_body = build_arxiv_atom_feed(
        "1708.05452v4",
        "2017-08-18T00:00:00Z",
        full_title,
        &["Nils Amend", "Pierre Deligne", "Gerhard Röhrle"],
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "1708.05452v4"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(arxiv_body, "application/atom+xml"))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let refs_path = write_refs_json(
        ws.path(),
        &json!([
            {
                "bibliography": {
                    "arxivId": "1708.05452v4",
                    "doi": "10.1112/S0010437X19007796",
                    "title": full_title,
                    "authors": ["Nils Amend", "Pierre Deligne", "Gerhard Röhrle"]
                }
            }
        ]),
    )?;

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: ws.path().join("out/citation-check.json"),
        cache_path: None,
        search_pages: 1,
        endpoints: build_endpoints(&server.uri()),
    })
    .await?;
    let entry = report.entries.first().ok_or("missing citation entry")?;
    assert_eq!(entry.status, "verified");
    assert_eq!(report.counts.verified, 1);
    assert_eq!(report.counts.blocking, 0);
    assert!(report.ok);
    Ok(())
}

#[tokio::test]
async fn blocks_dual_identifier_entry_when_both_registries_disagree_on_title()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/works/10.4310%2FMRL.2017.v24.n3.a3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "message": {
                "DOI": "10.4310/MRL.2017.v24.n3.a3",
                "type": "journal-article",
                "title": ["On the Chern-Yamabe problem"],
                "author": [
                    {"given": "Daniele", "family": "Angella"},
                    {"given": "Simone", "family": "Calamai"},
                    {"given": "Cristiano", "family": "Spotti"}
                ],
                "published": {"date-parts": [[2017]]}
            }
        })))
        .mount(&server)
        .await;
    let arxiv_body = build_arxiv_atom_feed(
        "1501.02638v2",
        "2015-01-12T00:00:00Z",
        "On the Chern-Yamabe problem",
        &["Daniele Angella", "Simone Calamai", "Cristiano Spotti"],
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "1501.02638v2"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(arxiv_body, "application/atom+xml"))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let refs_path = write_refs_json(
        ws.path(),
        &json!([
            {
                "bibliography": {
                    "arxivId": "1501.02638v2",
                    "doi": "10.4310/MRL.2017.v24.n3.a3",
                    "title": "Completely unrelated Banach space inequality",
                    "authors": ["Daniele Angella", "Simone Calamai", "Cristiano Spotti"]
                }
            }
        ]),
    )?;

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: ws.path().join("out/citation-check.json"),
        cache_path: None,
        search_pages: 1,
        endpoints: build_endpoints(&server.uri()),
    })
    .await?;
    let entry = report.entries.first().ok_or("missing citation entry")?;
    assert_eq!(entry.status, "title_mismatch");
    assert_eq!(report.counts.blocking, 1);
    assert_eq!(report.counts.verified, 0);
    assert!(!report.ok);
    Ok(())
}

#[tokio::test]
async fn marks_arxiv_stub_with_empty_title_as_incomplete() -> Result<(), Box<dyn std::error::Error>>
{
    let server = MockServer::start().await;
    let arxiv_body = build_arxiv_atom_feed(
        "2401.00001",
        "2024-01-01T00:00:00Z",
        "Registered Preprint Title",
        &["Ada Lovelace"],
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2401.00001"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(arxiv_body, "application/atom+xml"))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let refs_path = write_refs_json(
        ws.path(),
        &json!([
            {
                "bibliography": {
                    "arxivId": "2401.00001",
                    "title": ""
                }
            }
        ]),
    )?;

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: ws.path().join("out/citation-check.json"),
        cache_path: None,
        search_pages: 1,
        endpoints: build_endpoints(&server.uri()),
    })
    .await?;
    let entry = report.entries.first().ok_or("missing citation entry")?;
    assert_eq!(entry.status, "incomplete");
    assert_eq!(report.counts.incomplete, 1);
    assert_eq!(report.counts.verified, 0);
    assert!(!report.lookup_complete);
    assert!(!report.ok);
    Ok(())
}

#[tokio::test]
async fn rejects_unknown_refs_json_bibliography_fields() -> Result<(), Box<dyn std::error::Error>> {
    let accepted_keys = ["arxivId", "doi", "title", "pmid", "year", "authors"];
    for unknown_key in ["arxiv_id", "eprint"] {
        let ws = tempdir()?;
        let refs_path = write_refs_json(
            ws.path(),
            &json!([
                {
                    "bibliography": {
                        unknown_key: "1501.02638v2",
                        "title": "On Chern-Yamabe problem"
                    }
                }
            ]),
        )?;
        let outcome = lookup_citations(&LookupOptions {
            source: LookupSource::RefsJson { path: refs_path },
            out_path: ws.path().join("out/citation-check.json"),
            cache_path: None,
            search_pages: 1,
            endpoints: build_endpoints("http://127.0.0.1:1"),
        })
        .await;
        let err = match outcome {
            Ok(_) => {
                return Err(format!("expected error for unknown field '{unknown_key}'").into());
            }
            Err(err) => err,
        };
        let message = err.to_string();
        assert!(
            message.contains(unknown_key),
            "error for '{unknown_key}' did not name the field: {message}"
        );
        for key in accepted_keys {
            assert!(
                message.contains(key),
                "error for '{unknown_key}' did not list accepted key '{key}': {message}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn records_rate_limited_termination_when_openalex_returns_429()
-> Result<(), Box<dyn std::error::Error>> {
    let crossref_server = MockServer::start().await;
    let openalex_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/works"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "message": {
                "items": [],
                "total-results": 0
            }
        })))
        .mount(&crossref_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/works"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "0")
                .set_body_json(json!({ "error": "rate limit exceeded" })),
        )
        .mount(&openalex_server)
        .await;

    let mut endpoints = build_endpoints(&crossref_server.uri());
    endpoints.openalex_base = openalex_server.uri();

    let ws = tempdir()?;
    let refs_path = write_refs_json(
        ws.path(),
        &json!([
            {
                "bibliography": {
                    "title": "Unmatched Quantum Operator Inequality",
                    "authors": ["Ada Lovelace"]
                }
            }
        ]),
    )?;

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: ws.path().join("out/citation-check.json"),
        cache_path: None,
        search_pages: 1,
        endpoints,
    })
    .await?;
    let entry = report.entries.first().ok_or("missing citation entry")?;
    let openalex_coverage = entry
        .searches
        .iter()
        .find(|cov| cov.provider == "openalex")
        .ok_or("missing OpenAlex search coverage")?;
    assert_eq!(openalex_coverage.termination_reason, "rate_limited");
    assert!(!openalex_coverage.complete);
    Ok(())
}

#[tokio::test]
async fn writes_citation_cache_to_custom_cache_path() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/works/10.7900%2Fjot.2019dec16.2278"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(build_passer_crossref_body(), "application/json"),
        )
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let refs_path = write_refs_json(
        ws.path(),
        &json!([
            {
                "bibliography": {
                    "doi": "10.7900/jot.2019dec16.2278",
                    "title": "Matrix range characterizations of operator system properties",
                    "authors": ["Benjamin W. Passer", "Vern I. Paulsen"],
                    "year": 2021
                }
            }
        ]),
    )?;
    let out_path = ws.path().join("out/citation-check.json");
    let custom_cache_path = ws.path().join("custom-cache/nested/citation-cache.json");
    let default_cache_path = ws.path().join("out/citation-cache.json");
    let workspace_cache_path = ws.path().join(".exactory/citation-cache.json");
    let cwd_cache_path = std::env::current_dir()?.join(".exactory/citation-cache.json");
    let existed_in_cwd_before = cwd_cache_path.exists();

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path,
        cache_path: Some(custom_cache_path.clone()),
        search_pages: 1,
        endpoints: build_endpoints(&server.uri()),
    })
    .await?;
    assert_eq!(report.counts.verified, 1);
    assert!(custom_cache_path.is_file());
    assert!(!default_cache_path.exists());
    assert!(!workspace_cache_path.exists());
    if !existed_in_cwd_before {
        assert!(!cwd_cache_path.exists());
    }
    Ok(())
}

#[test]
fn imports_searchable_pdf_extracting_text_when_pdftotext_is_available()
-> Result<(), Box<dyn std::error::Error>> {
    if Command::new("pdftotext").arg("-v").output().is_err() {
        eprintln!("skipping searchable PDF extraction assertion: pdftotext is not on PATH");
        return Ok(());
    }

    let content = "BT\n/F1 12 Tf\n72 720 Td\n(Hello exactory fulltext extraction) Tj\nET";
    let objects = [
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n".to_string(),
        "4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
        format!(
            "5 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        ),
    ];
    let mut pdf_bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for obj in &objects {
        offsets.push(pdf_bytes.len());
        pdf_bytes.extend_from_slice(obj.as_bytes());
    }
    let xref_offset = pdf_bytes.len();
    let object_count = objects.len() + 1;
    pdf_bytes.extend_from_slice(format!("xref\n0 {object_count}\n").as_bytes());
    pdf_bytes.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf_bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf_bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {object_count} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        )
        .as_bytes(),
    );

    let ws = tempdir()?;
    let pdf_path = ws.path().join("searchable.pdf");
    fs::write(&pdf_path, &pdf_bytes)?;

    let response = import_fulltext_file(
        ws.path(),
        "doi:10.1000/searchable",
        &pdf_path,
        &build_fulltext_origin(),
        "req-pdf-searchable-1",
        0,
    )?;
    assert_eq!(response.get("revision"), Some(&json!(1)));
    let result = response.get("result").ok_or("missing mutation result")?;
    let text_value = result
        .get("text")
        .ok_or("missing fulltext text field")?
        .clone();
    assert!(
        !text_value.is_null(),
        "expected extracted text artifact for searchable PDF"
    );
    let text_artifact: ArtifactRef = serde_json::from_value(text_value)?;
    assert_eq!(text_artifact.media_type, "text/plain");

    let store = ResearchStore::open(ws.path(), false)?;
    let artifacts = store.build_artifact_store();
    let extracted_bytes = artifacts.read_verified(&text_artifact)?;
    let extracted_text = String::from_utf8(extracted_bytes)?;
    assert!(
        extracted_text.contains("Hello exactory fulltext extraction"),
        "unexpected extracted text: {extracted_text:?}"
    );
    let original_value = result
        .get("original")
        .ok_or("missing original artifact ref")?
        .clone();
    let original_artifact: ArtifactRef = serde_json::from_value(original_value)?;
    assert_eq!(artifacts.read_verified(&original_artifact)?, pdf_bytes);
    Ok(())
}

#[test]
fn rejects_unextractable_pdf_without_advancing_store_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let initial_revision = store.load_snapshot()?.revision;
    assert_eq!(initial_revision, 0);

    let pdf_path = ws.path().join("unextractable.pdf");
    fs::write(&pdf_path, b"%PDF-1.4\nnot extractable\n")?;

    let outcome = import_fulltext_file(
        ws.path(),
        "doi:10.1000/unextractable",
        &pdf_path,
        &build_fulltext_origin(),
        "req-pdf-unextractable-1",
        initial_revision,
    );
    let err = match outcome {
        Ok(value) => {
            return Err(format!("expected CoreError::Validation, got Ok({value})").into());
        }
        Err(err) => err,
    };
    assert!(
        matches!(err, CoreError::Validation(_)),
        "expected CoreError::Validation, got {err:?}"
    );

    let snapshot = store.load_snapshot()?;
    assert_eq!(snapshot.revision, initial_revision);
    assert!(
        snapshot
            .get_record("fulltext_capture", "doi:10.1000/unextractable")
            .is_none()
    );
    Ok(())
}

#[test]
fn imports_unextractable_pdf_when_visual_inspection_is_required()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let raw_pdf = b"%PDF-1.4\nnot extractable\n";
    let pdf_path = ws.path().join("scanned.pdf");
    fs::write(&pdf_path, raw_pdf)?;

    let response = import_fulltext_file_with_options(
        ws.path(),
        "doi:10.1000/scanned",
        &pdf_path,
        &build_fulltext_origin(),
        "req-pdf-scanned-1",
        0,
        FulltextImportOptions {
            visual_inspection_required: true,
            ..FulltextImportOptions::default()
        },
    )?;
    assert_eq!(response.get("revision"), Some(&json!(1)));
    let result = response.get("result").ok_or("missing mutation result")?;
    assert_eq!(result.get("text"), Some(&Value::Null));
    assert_eq!(
        result.get("visual_inspection_required"),
        Some(&Value::Bool(true))
    );

    let store = ResearchStore::open(ws.path(), false)?;
    let snapshot = store.load_snapshot()?;
    assert_eq!(snapshot.revision, 1);
    let capture = snapshot
        .get_record("fulltext_capture", "doi:10.1000/scanned")
        .ok_or("missing stored fulltext_capture record")?;
    assert_eq!(capture.get("text"), Some(&Value::Null));
    let original_value = capture
        .get("original")
        .ok_or("missing original artifact ref")?
        .clone();
    let original_artifact: ArtifactRef = serde_json::from_value(original_value)?;
    assert_eq!(
        store
            .build_artifact_store()
            .read_verified(&original_artifact)?,
        raw_pdf
    );
    Ok(())
}
