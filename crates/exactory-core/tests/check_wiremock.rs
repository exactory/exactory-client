use exactory_core::check::{
    AddOptions, AddTarget, LookupOptions, LookupSource, RegistryEndpoints, add_citation,
    compute_sequence_ratio, lookup_citations, normalize_title_for_match, parse_bibtex,
    verify_citation_gate,
};
use exactory_core::draft::init_draft_workspace;
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_endpoints(base: &str) -> RegistryEndpoints {
    RegistryEndpoints {
        crossref_base: base.into(),
        datacite_base: base.into(),
        arxiv_base: base.into(),
        openalex_base: base.into(),
        pubmed_base: base.into(),
        contact_email: Some("test@exactory.ai".into()),
        crossref_api_key: None,
        openalex_api_key: None,
        default_pace_ms: 0,
        arxiv_pace_ms: 0,
    }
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
