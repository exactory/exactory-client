use exactory_core::check::{
    AddOptions, AddTarget, LookupOptions, LookupSource, RegistryEndpoints, add_citation,
    compute_sequence_ratio, extract_entry_arxiv_id, extract_entry_hexagon_id, lookup_citations,
    normalize_title_for_match, parse_bibtex, verify_citation_gate,
};
use exactory_core::draft::init_draft_workspace;
use exactory_core::error::CoreError;
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_endpoints(base: &str) -> RegistryEndpoints {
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

fn build_atom_feed(abs_url: &str, published: &str, title: &str, author: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<feed xmlns=\"http://www.w3.org/2005/Atom\">\n\
  <entry>\n\
    <id>{abs_url}</id>\n\
    <published>{published}</published>\n\
    <title>{title}</title>\n\
    <author><name>{author}</name></author>\n\
  </entry>\n\
</feed>\n"
    )
}

#[test]
fn parses_bibtex_and_normalizes_titles_and_similarity() {
    let raw = r#"
@comment{ignore me}
@article{smith2024graph,
  author = {Smith, Alice and {Doe}, Bob},
  title = {On {$\varepsilon$}-Expansion of Caf{\'e} Graphs},
  year = {2024},
  doi = {https://doi.org/10.1000/graph.1.}
}
"#;
    let entries = parse_bibtex(raw);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].key, "smith2024graph");
    assert_eq!(
        normalize_title_for_match("On $\\varepsilon$-Expansion of <i>Café</i> Graphs"),
        "on epsilon expansion of cafe graphs"
    );
    assert!(compute_sequence_ratio("sparse attention", "sparse attention") > 0.99);
    assert!(compute_sequence_ratio("alpha", "omega") < 0.5);
}

#[tokio::test]
async fn lookups_citations_falls_back_to_datacite_caches_and_passes_gate()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;

    // Crossref 404 -> DataCite 200 fallback.
    Mock::given(method("GET"))
        .and(path("/works/10.5281%2Fzenodo.999"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/dois/10.5281%2Fzenodo.999"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "attributes": {
                    "titles": [{"title": "Reliable Verification Markets"}],
                    "creators": [{"name": "Ada Lovelace"}],
                    "publicationYear": 2025,
                    "types": {"citeproc": "article"}
                }
            }
        })))
        .mount(&server)
        .await;

    // Crossref 200 for add_citation.
    Mock::given(method("GET"))
        .and(path("/works/10.1000%2Fxyz"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "message": {
                "DOI": "10.1000/xyz",
                "type": "journal-article",
                "title": ["Bounds & Limits of Proof"],
                "author": [{"given": "Grace", "family": "Hopper"}],
                "published": {"date-parts": [[2026]]},
                "container-title": ["Journal of Testing"]
            }
        })))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    init_draft_workspace(ws.path(), "Paper Title", "cs.LG", "arxiv")?;
    let bib_path = ws.path().join("draft/references.bib");
    std::fs::write(
        &bib_path,
        "@misc{lovelace2025reliable,\n  author = {Lovelace, Ada},\n  title = {Reliable Verification Markets},\n  year = {2025},\n  doi = {10.5281/zenodo.999}\n}\n",
    )?;
    std::fs::write(
        ws.path().join("draft/paper.tex"),
        "\\documentclass{article}\n\\begin{document}\nWe build on \\cite{lovelace2025reliable}.\n\\end{document}\n",
    )?;

    let out_path = ws.path().join(".exactory/citation-check.json");
    let report = lookup_citations(&LookupOptions {
        source: LookupSource::Bib {
            path: bib_path.clone(),
            main_rel: None,
        },
        out_path: out_path.clone(),
        cache_path: None,
        search_pages: 1,
        endpoints: make_endpoints(&server.uri()),
    })
    .await?;
    assert!(report.ok);
    assert_eq!(report.version, 2);
    assert_eq!(report.counts.verified, 1);
    assert!(ws.path().join(".exactory/citation-cache.json").is_file());

    let gate = verify_citation_gate(ws.path())?;
    assert!(gate.all_verified);
    assert_eq!(gate.warnings, 0);

    // Adding a citation appends escaped BibTeX and invalidates stale gate digest.
    let added = add_citation(&AddOptions {
        target: AddTarget::Doi("10.1000/xyz".into()),
        bib_path: bib_path.clone(),
        search_pages: 1,
        endpoints: make_endpoints(&server.uri()),
    })
    .await?;
    assert_eq!(added.key, "hopper2026bounds");
    assert!(added.bibtex.contains(r"Bounds \& Limits of Proof"));
    assert!(verify_citation_gate(ws.path()).is_err());

    // Duplicate add is rejected.
    assert!(
        add_citation(&AddOptions {
            target: AddTarget::Doi("10.1000/xyz".into()),
            bib_path,
            search_pages: 1,
            endpoints: make_endpoints(&server.uri()),
        })
        .await
        .is_err()
    );
    Ok(())
}

#[test]
fn hexagon_archive_prefix_never_resolves_as_arxiv() {
    let raw = r#"
@misc{hex2026,
  title = {Hexagon Paper},
  eprint = {2612.01095v1},
  archivePrefix = {Hexagon}
}
@misc{iacr2026,
  title = {Cryptology Paper},
  eprint = {2612.01095v1},
  archivePrefix = {Cryptology ePrint Archive}
}
@misc{hexurl2026,
  title = {Hexagon URL Paper},
  url = {https://hexagonmath.org/abs/2612.01095v1}
}
@misc{hexprefix2026,
  title = {Hexagon Prefixed Paper},
  eprint = {hexagon:hexagon: 2612.01095v1}
}
@misc{arxiv2026,
  title = {ArXiv Paper},
  eprint = {2612.01095v1},
  archivePrefix = {arXiv}
}
@misc{hexroot2026,
  title = {Hexagon Root URL Paper},
  eprint = {2612.01095v1},
  url = {https://hexagonmath.org/2612.01095v1},
  note = {Not on arXiv}
}
@misc{hexcross2026,
  title = {Cross Namespace Paper},
  eprint = {arxiv:2612.01095v1},
  archivePrefix = {Hexagon}
}
@misc{arxivprefixed2026,
  title = {Prefixed ArXiv Paper},
  eprint = {arXiv:2612.01095v1},
  archivePrefix = {arXiv}
}
@misc{hexpdf2026,
  title = {Hexagon PDF URL Paper},
  eprint = {2612.01095v1},
  url = {https://hexagonmath.org/pdf/2612.01095v1}
}
"#;
    let entries = parse_bibtex(raw);
    assert_eq!(entries.len(), 9);

    assert_eq!(extract_entry_arxiv_id(&entries[0]), "");
    assert_eq!(extract_entry_hexagon_id(&entries[0]), "2612.01095v1");

    assert_eq!(extract_entry_arxiv_id(&entries[1]), "");
    assert_eq!(extract_entry_hexagon_id(&entries[1]), "");

    assert_eq!(extract_entry_arxiv_id(&entries[2]), "");
    assert_eq!(extract_entry_hexagon_id(&entries[2]), "2612.01095v1");

    assert_eq!(extract_entry_arxiv_id(&entries[3]), "");
    assert_eq!(extract_entry_hexagon_id(&entries[3]), "2612.01095v1");

    assert_eq!(extract_entry_arxiv_id(&entries[4]), "2612.01095v1");
    assert_eq!(extract_entry_hexagon_id(&entries[4]), "");

    assert_eq!(extract_entry_arxiv_id(&entries[5]), "");
    assert_eq!(extract_entry_hexagon_id(&entries[5]), "2612.01095v1");

    assert_eq!(extract_entry_arxiv_id(&entries[6]), "");
    assert_eq!(extract_entry_hexagon_id(&entries[6]), "");

    assert_eq!(extract_entry_arxiv_id(&entries[7]), "2612.01095v1");
    assert_eq!(extract_entry_hexagon_id(&entries[7]), "");

    assert_eq!(extract_entry_arxiv_id(&entries[8]), "");
    assert_eq!(extract_entry_hexagon_id(&entries[8]), "");
}

#[tokio::test]
async fn check_lookup_resolves_hexagon_via_wiremock_without_colliding_with_arxiv_cache()
-> Result<(), Box<dyn std::error::Error>> {
    let arxiv_server = MockServer::start().await;
    let hexagon_server = MockServer::start().await;

    let arxiv_xml = build_atom_feed(
        "http://arxiv.org/abs/2612.01095v1",
        "2026-12-01T00:00:00Z",
        "ArXiv Spectral Expansion",
        "Alice Smith",
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2612.01095v1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(arxiv_xml, "application/atom+xml"))
        .expect(1)
        .mount(&arxiv_server)
        .await;

    let hexagon_xml = build_atom_feed(
        "https://hexagonmath.org/abs/2612.01095v1",
        "2026-12-02T00:00:00Z",
        "Hexagon Lattice Invariants",
        "Bob Jones",
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2612.01095v1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(hexagon_xml, "application/atom+xml"))
        .expect(1)
        .mount(&hexagon_server)
        .await;

    let empty_atom = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<feed xmlns=\"http://www.w3.org/2005/Atom\" xmlns:opensearch=\"http://a9.com/-/spec/opensearch/1.1/\">\n\
  <opensearch:totalResults>0</opensearch:totalResults>\n\
</feed>\n";
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2612.99999v1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(empty_atom, "application/atom+xml"))
        .expect(1)
        .mount(&hexagon_server)
        .await;

    let mut endpoints = make_endpoints("http://127.0.0.1:1");
    endpoints.arxiv_base = arxiv_server.uri();
    endpoints.hexagon_base = hexagon_server.uri();

    let ws = tempdir()?;
    let refs_path = ws.path().join("refs.json");
    std::fs::write(
        &refs_path,
        serde_json::to_vec_pretty(&json!([
            {
                "key": "arxiv_ref",
                "bibliography": {
                    "arxivId": "2612.01095v1",
                    "title": "ArXiv Spectral Expansion",
                    "authors": ["Alice Smith"],
                    "year": 2026
                }
            },
            {
                "key": "hex_ref",
                "bibliography": {
                    "hexagonId": "2612.01095v1",
                    "title": "Hexagon Lattice Invariants",
                    "authors": ["Bob Jones"],
                    "year": 2026
                }
            }
        ]))?,
    )?;
    let cache_path = ws.path().join("cache/citation-cache.json");
    let out_path = ws.path().join("out/citation-check.json");

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson {
            path: refs_path.clone(),
        },
        out_path: out_path.clone(),
        cache_path: Some(cache_path.clone()),
        search_pages: 1,
        endpoints: endpoints.clone(),
    })
    .await?;
    assert!(report.ok);
    assert_eq!(report.counts.verified, 2);
    assert_eq!(report.entries[0].status, "verified");
    assert_eq!(report.entries[0].detail, "verified via arxiv");
    assert_eq!(report.entries[0].arxiv_id, "2612.01095v1");
    assert_eq!(report.entries[1].status, "verified");
    assert_eq!(report.entries[1].detail, "verified via hexagon");
    assert_eq!(report.entries[1].arxiv_id, "");
    assert_eq!(report.entries[1].record_id, "hexagon:2612.01095v1");

    let cache_val: Value = serde_json::from_slice(&std::fs::read(&cache_path)?)?;
    assert_eq!(
        cache_val["records"]["arxiv:2612.01095"]["registry_title"],
        "ArXiv Spectral Expansion"
    );
    assert_eq!(
        cache_val["records"]["hexagon:2612.01095"]["registry_title"],
        "Hexagon Lattice Invariants"
    );
    assert_eq!(
        cache_val["records"]["hexagon:2612.01095"]["record_id"],
        "hexagon:2612.01095v1"
    );

    let cached_report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: out_path.clone(),
        cache_path: Some(cache_path.clone()),
        search_pages: 1,
        endpoints: endpoints.clone(),
    })
    .await?;
    assert!(cached_report.ok);
    assert_eq!(cached_report.entries[0].detail, "verified via arxiv");
    assert_eq!(cached_report.entries[1].detail, "verified via hexagon");
    assert_eq!(cached_report.entries[1].arxiv_id, "");
    assert_eq!(cached_report.entries[1].record_id, "hexagon:2612.01095v1");

    let missing_bib = ws.path().join("missing-hex.bib");
    std::fs::write(
        &missing_bib,
        "@misc{hex_missing,\n  title = {Unlisted Hexagon Note},\n  eprint = {2612.99999v1},\n  archivePrefix = {Hexagon}\n}\n",
    )?;
    let missing_report = lookup_citations(&LookupOptions {
        source: LookupSource::Bib {
            path: missing_bib,
            main_rel: None,
        },
        out_path,
        cache_path: Some(cache_path),
        search_pages: 1,
        endpoints,
    })
    .await?;
    assert!(!missing_report.ok);
    assert_eq!(missing_report.counts.verified, 0);
    assert_eq!(missing_report.entries[0].status, "not_found");
    assert_eq!(missing_report.entries[0].arxiv_id, "");
    assert_eq!(missing_report.entries[0].record_id, "hexagon:2612.99999v1");
    Ok(())
}

#[tokio::test]
async fn check_lookup_rejects_malformed_html_mismatched_id_and_invalid_refs_json()
-> Result<(), Box<dyn std::error::Error>> {
    let hexagon_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2612.33333v1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "<!DOCTYPE html><html><body>Bad Gateway</body></html>",
            "text/html",
        ))
        .expect(1)
        .mount(&hexagon_server)
        .await;

    let mismatched_xml = build_atom_feed(
        "https://hexagonmath.org/abs/2612.55555v1",
        "2026-12-04T00:00:00Z",
        "Requested Hexagon Title",
        "Ada Lovelace",
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2612.44444v1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(mismatched_xml, "application/atom+xml"),
        )
        .expect(1)
        .mount(&hexagon_server)
        .await;

    let mut endpoints = make_endpoints("http://127.0.0.1:1");
    endpoints.hexagon_base = hexagon_server.uri();

    let ws = tempdir()?;
    let refs_path = ws.path().join("edge-refs.json");
    std::fs::write(
        &refs_path,
        serde_json::to_vec_pretty(&json!([
            {
                "key": "hex_html",
                "bibliography": {
                    "hexagonId": "2612.33333v1",
                    "title": "Any Hexagon Title",
                    "authors": ["Ada Lovelace"],
                    "year": 2026
                }
            },
            {
                "key": "hex_mismatch_id",
                "bibliography": {
                    "hexagonId": "2612.44444v1",
                    "title": "Requested Hexagon Title",
                    "authors": ["Ada Lovelace"],
                    "year": 2026
                }
            }
        ]))?,
    )?;

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: ws.path().join("out/citation-check.json"),
        cache_path: Some(ws.path().join("cache/citation-cache.json")),
        search_pages: 1,
        endpoints: endpoints.clone(),
    })
    .await?;
    assert!(!report.ok);
    assert_eq!(report.counts.verified, 0);
    assert_eq!(report.entries[0].status, "network_error");
    assert_eq!(report.entries[1].status, "not_found");

    for bad_bib in [
        json!({"hexagonId": 2612, "title": "Non-string Hexagon ID"}),
        json!({"arxivId": true, "title": "Non-string arXiv ID"}),
        json!({"hexagonId": "arxiv:2612.01095v1", "title": "Cross-namespace Hexagon ID"}),
        json!({"arxivId": "hexagon:2612.01095v1", "title": "Cross-namespace arXiv ID"}),
    ] {
        let bad_path = ws.path().join("bad-refs.json");
        std::fs::write(
            &bad_path,
            serde_json::to_vec_pretty(&json!([{ "bibliography": bad_bib }]))?,
        )?;
        let result = lookup_citations(&LookupOptions {
            source: LookupSource::RefsJson { path: bad_path },
            out_path: ws.path().join("out/bad-check.json"),
            cache_path: None,
            search_pages: 1,
            endpoints: endpoints.clone(),
        })
        .await;
        assert!(
            matches!(result, Err(CoreError::Usage(_))),
            "expected CoreError::Usage for {bad_bib}, got {result:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn check_client_allows_same_origin_and_rejects_cross_origin_redirect()
-> Result<(), Box<dyn std::error::Error>> {
    let origin_server = MockServer::start().await;
    let other_server = MockServer::start().await;

    let same_origin_xml = build_atom_feed(
        "https://hexagonmath.org/abs/2612.11111v1",
        "2026-12-03T00:00:00Z",
        "Same Origin Hexagon Result",
        "Ada Lovelace",
    );
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2612.11111v1"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/redirected/2612"))
        .expect(1)
        .mount(&origin_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redirected/2612"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(same_origin_xml, "application/atom+xml"),
        )
        .expect(1)
        .mount(&origin_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2612.22222v1"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/cross-origin", other_server.uri())),
        )
        .expect(1)
        .mount(&origin_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cross-origin"))
        .respond_with(ResponseTemplate::new(200).set_body_string("should not be reached"))
        .expect(0)
        .mount(&other_server)
        .await;

    let mut endpoints = make_endpoints("http://127.0.0.1:1");
    endpoints.hexagon_base = origin_server.uri();

    let ws = tempdir()?;
    let refs_path = ws.path().join("redirect-refs.json");
    std::fs::write(
        &refs_path,
        serde_json::to_vec_pretty(&json!([
            {
                "key": "same_origin_ref",
                "bibliography": {
                    "hexagonId": "2612.11111v1",
                    "title": "Same Origin Hexagon Result",
                    "authors": ["Ada Lovelace"],
                    "year": 2026
                }
            },
            {
                "key": "cross_origin_ref",
                "bibliography": {
                    "hexagonId": "2612.22222v1",
                    "title": "Cross Origin Target",
                    "authors": ["Eve Mallory"],
                    "year": 2026
                }
            }
        ]))?,
    )?;

    let report = lookup_citations(&LookupOptions {
        source: LookupSource::RefsJson { path: refs_path },
        out_path: ws.path().join("out/citation-check.json"),
        cache_path: Some(ws.path().join("cache/citation-cache.json")),
        search_pages: 1,
        endpoints,
    })
    .await?;
    assert!(!report.ok);
    assert!(!report.lookup_complete);
    assert_eq!(report.entries[0].status, "verified");
    assert_eq!(report.entries[0].detail, "verified via hexagon");
    assert_eq!(report.entries[1].status, "network_error");
    assert!(
        report.entries[1]
            .detail
            .contains("refused cross-origin redirect"),
        "unexpected redirect detail: {}",
        report.entries[1].detail
    );
    Ok(())
}
