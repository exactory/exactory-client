use exactory_core::acquisition::{
    CollectCohortOptions, FulltextOrigin, ResumeCohortOptions, acquire_work, collect_cohort,
    import_fulltext_file, read_collection_status, resume_cohort,
};
use exactory_core::check::RegistryEndpoints;
use exactory_core::cohort::CohortDefinition;
use exactory_core::store::{ResearchStore, compute_canonical_digest, encode_canonical_json};
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn enforces_cas_idempotency_tamper_detection_and_sealed_artifacts()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        encode_canonical_json(&json!({"b": 1, "a": {"d": 2, "c": 3}}))?,
        r#"{"a":{"c":3,"d":2},"b":1}"#
    );
    assert_eq!(compute_canonical_digest(&json!({"x": 1}))?.len(), 64);

    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let r1 = store.mutate("note.add", json!({"id": "n1"}), 0, "req-1", |tx| {
        tx.put_record("note", "n1", json!({"text": "hello"}))?;
        Ok(json!({"saved": "n1"}))
    })?;
    assert_eq!(r1["revision"], 1);

    // Same request_id + same operation/payload replays even with stale expected_revision.
    let replay = store.mutate("note.add", json!({"id": "n1"}), 0, "req-1", |_tx| {
        Ok(json!({"saved": "should-not-run"}))
    })?;
    assert_eq!(replay, r1);

    // Same request_id + different payload fails with conflict.
    assert!(
        store
            .mutate("note.add", json!({"id": "n2"}), 1, "req-1", |_tx| Ok(
                json!({})
            ))
            .is_err()
    );

    // Stale expected_revision fails.
    assert!(
        store
            .mutate("note.add", json!({"id": "n2"}), 0, "req-2", |_tx| Ok(
                json!({})
            ))
            .is_err()
    );

    // Sealed artifact refused by read_verified, accepted by verify_sealed.
    let artifacts = store.build_artifact_store();
    let pub_ref = artifacts.put_bytes(b"public data", "text/plain")?;
    assert_eq!(artifacts.read_verified(&pub_ref)?, b"public data");
    let sealed_ref = artifacts.put_sealed(b"unread probe output", "text/plain")?;
    assert!(sealed_ref.path.starts_with("research/sources/sealed/"));
    assert!(artifacts.read_verified(&sealed_ref).is_err());
    artifacts.verify_sealed(&sealed_ref)?;

    // Tampering with store-v2.json is caught on replay verification.
    let store_path = ws.path().join(".exactory/store-v2.json");
    let raw = std::fs::read_to_string(&store_path)?;
    let tampered = raw.replace("hello", "hacked");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&store_path, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::write(&store_path, tampered)?;
    assert!(store.verify_integrity().is_err());
    Ok(())
}

#[tokio::test]
async fn collects_cohort_splits_ceiling_and_acquires_and_imports_sources()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let atom_page = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom"
      xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/"
      xmlns:arxiv="http://arxiv.org/schemas/atom">
  <opensearch:totalResults>2</opensearch:totalResults>
  <entry>
    <id>http://arxiv.org/abs/2510.00001v1</id>
    <published>2025-10-05T12:00:00Z</published>
    <title>In-Scope Paper</title>
    <summary>Abstract text one.</summary>
    <author><name>Ada Lovelace</name></author>
    <arxiv:primary_category term="cs.LG"/>
  </entry>
  <entry>
    <id>http://arxiv.org/abs/2510.00002v1</id>
    <published>2025-10-06T12:00:00Z</published>
    <title>Other Category Paper</title>
    <summary>Abstract text two.</summary>
    <author><name>Alan Turing</name></author>
    <arxiv:primary_category term="cs.CV"/>
  </entry>
</feed>"#;
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("start", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_string(atom_page))
        .mount(&server)
        .await;

    let ws = tempdir()?;
    let def = CohortDefinition {
        corpus: "arxiv".into(),
        primary_category: "cs.LG".into(),
        window_start: "2025-10-01".into(),
        window_end: "2025-10-31".into(),
    };
    let paused = collect_cohort(
        ws.path(),
        &CollectCohortOptions {
            definition: def.clone(),
            request_id: "col-pause".into(),
            expected_revision: 0,
            max_requests: Some(0),
            page_size: 100,
            arxiv_base_url: server.uri(),
            pace_ms: 0,
        },
    )
    .await?;
    assert_eq!(paused["status"], "paused");
    assert_eq!(paused["attempts_used"], 0);
    let cid = paused["collection_id"]
        .as_str()
        .ok_or("no cid")?
        .to_string();
    let rev = paused["revision"].as_u64().ok_or("no rev")?;

    let done = resume_cohort(
        ws.path(),
        &ResumeCohortOptions {
            collection_id: cid.clone(),
            request_id: "col-resume".into(),
            expected_revision: rev,
            max_requests: Some(5),
            recheck: false,
            arxiv_base_url: server.uri(),
            pace_ms: 0,
        },
    )
    .await?;
    assert_eq!(done["status"], "complete");
    assert_eq!(done["member_count"], 1);
    assert_eq!(done["exclusion_count"], 1);
    assert_eq!(done["exclusion_reasons"]["other_primary_category"], 1);
    assert_eq!(
        done["reading_obligations"].as_array().map(Vec::len),
        Some(1)
    );

    let status = read_collection_status(ws.path(), Some(&cid))?;
    assert_eq!(status["member_count"], 1);

    // Split partition when arXiv reports totalResults > 10000.
    let ceil_server = MockServer::start().await;
    let ceil_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/">
  <opensearch:totalResults>15000</opensearch:totalResults>
</feed>"#;
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ceil_xml))
        .mount(&ceil_server)
        .await;
    let ws_ceil = tempdir()?;
    let split_res = collect_cohort(
        ws_ceil.path(),
        &CollectCohortOptions {
            definition: CohortDefinition {
                corpus: "arxiv".into(),
                primary_category: "cs.LG".into(),
                window_start: "2025-10-01".into(),
                window_end: "2025-10-02".into(),
            },
            request_id: "col-ceil".into(),
            expected_revision: 0,
            max_requests: Some(1),
            page_size: 100,
            arxiv_base_url: ceil_server.uri(),
            pace_ms: 0,
        },
    )
    .await?;
    assert_eq!(split_res["status"], "paused");
    assert_eq!(split_res["pending_partitions"], 2);

    // acquire_work (Crossref 404 -> DataCite 200 fallback) + import_fulltext_file (rejects HTML).
    Mock::given(method("GET"))
        .and(path("/works/10.5281%2Fzenodo.7"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/dois/10.5281%2Fzenodo.7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"attributes": {"titles": [{"title": "Captured Work"}], "publicationYear": 2025}}
        })))
        .mount(&server)
        .await;

    let rev2 = done["revision"].as_u64().ok_or("no rev2")?;
    let ep = RegistryEndpoints {
        crossref_base: server.uri(),
        datacite_base: server.uri(),
        arxiv_base: server.uri(),
        openalex_base: server.uri(),
        pubmed_base: server.uri(),
        default_pace_ms: 0,
        arxiv_pace_ms: 0,
        ..Default::default()
    };
    let acq = acquire_work(
        ws.path(),
        "crossref",
        "10.5281/zenodo.7",
        "acq-1",
        rev2,
        &ep,
    )
    .await?;
    assert_eq!(acq["result"]["provider"], "datacite");

    let rev3 = acq["revision"].as_u64().ok_or("no rev3")?;
    let txt = ws.path().join("paper.txt");
    std::fs::write(&txt, "Plain UTF-8 full text of paper.")?;
    let origin = FulltextOrigin {
        saved_by: "operator".into(),
        obtained_from: "publisher".into(),
        obtained_at: "2026-12-08T00:00:00Z".into(),
        statement: "Downloaded from OA mirror".into(),
    };
    let imp = import_fulltext_file(
        ws.path(),
        "doi:10.5281/zenodo.7",
        &txt,
        &origin,
        "imp-1",
        rev3,
    )?;
    assert_eq!(imp["result"]["capture_method"], "supplied_file");
    assert_eq!(imp["result"]["origin_verified"], false);

    let html = ws.path().join("bad.html");
    std::fs::write(&html, "<!DOCTYPE html><html><body>paywall</body></html>")?;
    let rev4 = imp["revision"].as_u64().ok_or("no rev4")?;
    assert!(
        import_fulltext_file(
            ws.path(),
            "doi:10.5281/zenodo.7",
            &html,
            &origin,
            "imp-2",
            rev4
        )
        .is_err()
    );
    Ok(())
}
