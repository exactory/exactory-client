use std::fs::File;
use std::path::PathBuf;

use exactory_core::package::build_deposit_package;
use exactory_core::research::{
    check_claims_currency, check_store_records, compute_foundation_report, defer_source,
    evaluate_research_gate, put_named_record, query_population, record_availability,
    record_literature_search, record_local_artifact, record_reading_batch, render_output_views,
    require_fulltext, resume_source,
};
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use serde_json::json;
use tempfile::tempdir;
use zip::ZipArchive;

fn make_seven_notes() -> serde_json::Value {
    json!({
        "problem": {"text": "graph bound", "status": "present"},
        "claims": {"text": "upper bound k", "status": "present"},
        "assumptions": {"text": "finite graph", "status": "present"},
        "methods": {"text": "entropy", "status": "present"},
        "evidence": {"text": "theorem 1", "status": "present"},
        "limitations": {"text": "dense only", "status": "present"},
        "relevance": {"text": "baseline", "status": "present"}
    })
}

#[test]
fn exercises_research_engine_and_deterministic_deposit_package()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let artifacts = store.build_artifact_store();

    // Seed a work + terminal 404 source for availability / deferral tests.
    let s1 = store.mutate("seed", json!({}), 0, "seed-1", |tx| {
        tx.put_record(
            "work",
            "arxiv:2501.00001v1",
            json!({"id": "arxiv:2501.00001v1", "title": "Entropy Bounds on Dense Graphs"}),
        )?;
        tx.put_record(
            "source",
            "src-404",
            json!({"id": "src-404", "provider": "fulltext", "http_status": 404, "response_complete": true, "status": "failed"}),
        )?;
        Ok(json!({}))
    })?;
    let mut rev = s1["revision"].as_u64().ok_or("no rev")?;

    // Literature search.
    let sr = record_literature_search(
        ws.path(),
        json!({
            "id": "s-1",
            "profile": "research",
            "purpose": "direct",
            "question": "What are known entropy bounds?",
            "queries": ["entropy bounds dense graphs"],
            "responses": [],
            "captured_at": "2026-12-08T00:00:00Z",
            "found_work_ids": ["arxiv:2501.00001v1"],
            "verdict": "novel-confirmed",
            "cited_work_ids": ["arxiv:2501.00001v1"],
            "impact": "sets baseline",
            "gaps": [],
            "dispositions": {"arxiv:2501.00001v1": "relevant"}
        }),
        rev,
        "req-s1",
    )?;
    rev = sr["revision"].as_u64().ok_or("no rev")?;

    // Reading batch (7 note fields).
    let rb = record_reading_batch(
        ws.path(),
        json!({
            "id": "rb-1",
            "depth": "abstract",
            "items": [{
                "version_id": "arxiv:2501.00001v1",
                "note": "Strong direct baseline",
                "notes": make_seven_notes()
            }]
        }),
        rev,
        "req-rb1",
    )?;
    rev = rb["revision"].as_u64().ok_or("no rev")?;

    // Require fulltext (dependent purpose without depends_on fails).
    assert!(
        require_fulltext(
            ws.path(),
            json!({"id": "ft-bad", "profile": "research", "version_id": "arxiv:2501.00001v1", "purpose": "lineage", "reason": "root"}),
            rev,
            "req-ft-bad"
        )
        .is_err()
    );
    let ft = require_fulltext(
        ws.path(),
        json!({"id": "ft-1", "profile": "research", "version_id": "arxiv:2501.00001v1", "purpose": "major_claim", "reason": "primary baseline"}),
        rev,
        "req-ft1",
    )?;
    rev = ft["revision"].as_u64().ok_or("no rev")?;

    // Terminal 404 availability record.
    let av = record_availability(
        ws.path(),
        json!({
            "id": "av-1",
            "profile": "research",
            "version_id": "arxiv:2501.00001v1",
            "depth": "fulltext",
            "source_ids": ["src-404"],
            "reason": "origin returned 404",
            "policy": {"id": "p1", "minimum_attempts": 1, "allowed_statuses": [404], "rationale": "removed"}
        }),
        rev,
        "req-av1",
    )?;
    assert_eq!(av["result"]["qualification"], "noncritical_only");
    rev = av["revision"].as_u64().ok_or("no rev")?;

    // Source deferral + resume.
    let auth_ref = artifacts.put_bytes(b"owner ok", "text/plain")?;
    let ev_ref = artifacts.put_bytes(b"404 log", "text/plain")?;
    let df = defer_source(
        ws.path(),
        json!({
            "id": "def-1",
            "profile": "research",
            "version_id": "arxiv:2501.00001v1",
            "reason": "temporary outage",
            "authorization": auth_ref,
            "acquisition_evidence": [ev_ref],
            "dependent_claims": ["c1"],
            "continuing_work": ["c2"]
        }),
        rev,
        "req-df1",
    )?;
    assert_eq!(df["result"]["status"], "active");
    rev = df["revision"].as_u64().ok_or("no rev")?;
    let rs = resume_source(
        ws.path(),
        json!({"id": "res-1", "profile": "research", "version_id": "arxiv:2501.00001v1", "deferral_id": "def-1", "reason": "mirror recovered"}),
        rev,
        "req-rs1",
    )?;
    assert_eq!(rs["result"]["status"], "resumed");
    rev = rs["revision"].as_u64().ok_or("no rev")?;

    // Foundation report, gate evaluation, population query, record-check, views.
    let found = compute_foundation_report(ws.path(), "research")?;
    assert_eq!(found["counts"]["searches"], 1);
    assert_eq!(found["counts"]["readings"], 1);
    let pop = query_population(ws.path(), &["entropy".into()], 10, None)?;
    assert_eq!(pop["items"].as_array().map(Vec::len), Some(1));
    assert!(evaluate_research_gate(ws.path(), "foundation").is_ok());
    assert_eq!(check_store_records(ws.path())?["ready"], true);
    let views = render_output_views(ws.path())?;
    assert!(ws.path().join(".exactory/output-views.json").is_file());
    assert!(views["files"].as_array().is_some_and(|a| !a.is_empty()));

    // Register local artifact + publication bundle + check claims + build deterministic ZIP.
    let claims_file = ws.path().join("claims_src.json");
    let claims_doc = json!([{"id": "c1", "statement": "Main bound", "dependencies": [{"kind": "work", "key": "arxiv:2501.00001v1"}]}]);
    std::fs::write(&claims_file, serde_json::to_vec(&claims_doc)?)?;
    assert_eq!(
        check_claims_currency(ws.path(), &claims_doc)?["all_current"],
        true
    );

    let la = record_local_artifact(
        ws.path(),
        "claims-art",
        &claims_file,
        "application/json",
        rev,
        "req-la1",
    )?;
    rev = la["revision"].as_u64().ok_or("no rev")?;
    let claims_ref = la["result"]["artifact"].clone();
    let bundle_digest = compute_canonical_digest(&json!({"id": "b1", "claims": claims_ref}))?;
    let b_rec = put_named_record(
        ws.path(),
        "publication.bundle",
        "publication_bundle",
        json!({
            "id": "b1",
            "digest": bundle_digest,
            "files": {"claims": {"artifact": claims_ref}},
            "claim_evidence": [{"claim_id": "c1", "evidence": []}]
        }),
        rev,
        "req-b1",
    )?;
    rev = b_rec["revision"].as_u64().ok_or("no rev")?;
    let _sel = put_named_record(
        ws.path(),
        "publication.select",
        "bundle_selection",
        json!({"id": "active", "bundle_id": "b1", "digest": bundle_digest}),
        rev,
        "req-sel1",
    )?;

    let extra = ws.path().join("notes.txt");
    std::fs::write(&extra, b"supplemental note")?;
    let zip1 = ws.path().join("pkg1.zip");
    let zip2 = ws.path().join("pkg2.zip");
    let sum1 = build_deposit_package(ws.path(), &zip1, None, &[PathBuf::from("notes.txt")])?;
    let sum2 = build_deposit_package(ws.path(), &zip2, None, &[PathBuf::from("notes.txt")])?;
    assert!(sum1.mechanical_only);
    assert_eq!(sum1.members, sum2.members);
    assert_eq!(std::fs::read(&zip1)?, std::fs::read(&zip2)?);

    // Verify expected ZIP entries and collision refusal.
    let mut archive = ZipArchive::new(File::open(&zip1)?)?;
    assert!(archive.by_name("README.txt").is_ok());
    assert!(archive.by_name("claims.json").is_ok());
    assert!(archive.by_name("claim-evidence.json").is_ok());
    assert!(archive.by_name("data/INDEX.json").is_ok());
    assert!(archive.by_name("package.json").is_ok());
    assert!(archive.by_name("notes.txt").is_ok());

    // Refuses overwriting existing destination.
    assert!(build_deposit_package(ws.path(), &zip1, None, &[]).is_err());
    // Refuses colliding reserved archive path `package.json`.
    std::fs::write(ws.path().join("package.json"), b"{}")?;
    assert!(
        build_deposit_package(
            ws.path(),
            &ws.path().join("pkg3.zip"),
            None,
            &[PathBuf::from("package.json")]
        )
        .is_err()
    );
    Ok(())
}
