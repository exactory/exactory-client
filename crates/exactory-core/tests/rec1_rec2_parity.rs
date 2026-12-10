use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use exactory_core::acquisition::{
    FulltextImportOptions, FulltextOrigin, import_fulltext_file_with_options,
    validate_fulltext_import,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::openness::{GAP_BASIS_PROTOCOL, validate_gap_basis_entries};
use exactory_core::problem::{
    check_problem_citations, compute_statement_digest, init_problem_workspace,
    record_problem_candidate, record_problem_citation_metadata, record_problem_slate,
    resolve_export_citation_bindings, verify_problem_export_dir,
};
use exactory_core::research::{
    compute_next_action, compute_workspace_status, record_literature_search,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, PROBLEM_REVIEW_PROTOCOL_V6, adapter_max_media_bytes, adapter_supports_media,
    assess_route_state, compute_capacity_stop_plan, create_review_assignment,
    describe_source_no_progress, is_capacity_probe, preflight_required_displays,
    project_review_chains, record_route_probe, register_review_route,
};
use exactory_core::store::ResearchStore;
use exactory_core::validation::match_normalized_excerpt;
use serde_json::{Value, json};

fn open_init_store(dir: &Path) -> Result<ResearchStore, Box<dyn Error>> {
    let store = ResearchStore::open(dir, true)?;
    let _ = store.load_snapshot()?;
    Ok(store)
}

fn unwrap_result(val: &Value) -> &Value {
    val.get("result")
        .or_else(|| val.get("record"))
        .unwrap_or(val)
}

fn current_rev(dir: &Path) -> Result<u64, Box<dyn Error>> {
    let store = ResearchStore::open(dir, false)?;
    Ok(store.load_snapshot()?.revision)
}

fn base_probe(id: &str, route_id: &str, status: &str, observed: &str) -> Value {
    json!({
        "id": id,
        "route_id": route_id,
        "status": status,
        "allowed_control": "ALLOW-1",
        "evidence_control": "EVID-1",
        "excluded_tokens": {"workspace": "SECRET-TOKEN"},
        "excluded_sources_checked": EXCLUDED_SOURCES,
        "excluded_controls": [],
        "observed_text": observed,
        "request": {
            "tools": [],
            "store": false,
            "retention_control": "sent_store_false",
            "previous_response_id": null,
        },
        "context_evidence": {
            "input_verified": true,
            "isolation_assurance_tier": "harness_constructed_http_wire",
            "details": {},
        },
        "usage": {"input_tokens": 120, "output_tokens": 8},
    })
}

#[test]
fn capacity_probes_isolate_from_ordinary_state_but_propagate_contamination()
-> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let _ = open_init_store(dir.path())?;

    register_review_route(
        dir.path(),
        json!({
            "id": "route-api",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {},
        }),
        current_rev(dir.path())?,
        "req-route-1",
    )?;
    register_review_route(
        dir.path(),
        json!({
            "id": "route-codex",
            "adapter": "codex_cli_v1",
            "model": "gpt-6-astra",
            "endpoint": "codex://local",
            "configuration": {},
        }),
        current_rev(dir.path())?,
        "req-route-2",
    )?;

    // Ordinary verified probe clears route-api.
    record_route_probe(
        dir.path(),
        base_probe("probe-ord", "route-api", "completed", "ALLOW-1 EVID-1"),
        current_rev(dir.path())?,
        "req-p1",
    )?;

    // Failed capacity probe leaves ordinary context_status verified and grants zero credit.
    let mut cap_fail = base_probe("probe-cap-fail", "route-api", "failed", "");
    cap_fail["capacity"] = json!({"input_tokens": 64_000});
    cap_fail["execution_key"] = json!("exec-64k");
    assert!(is_capacity_probe(&cap_fail));
    let fail_rec = record_route_probe(dir.path(), cap_fail, current_rev(dir.path())?, "req-p2")?;
    assert_eq!(unwrap_result(&fail_rec)["capacity_credit"], 0);

    let snap = ResearchStore::open(dir.path(), false)?.load_snapshot()?;
    let state = assess_route_state(&snap, "route-api")?;
    assert_eq!(state["context_status"], "verified_for_route");
    assert!(state["verified_capacity_tokens"].is_null());

    // Verified capacity probe grants credit.
    let mut cap_ok = base_probe("probe-cap-ok", "route-api", "completed", "ALLOW-1 EVID-1");
    cap_ok["capacity"] = json!({"input_tokens": 48_000});
    cap_ok["execution_key"] = json!("exec-48k");
    let ok_rec = record_route_probe(dir.path(), cap_ok, current_rev(dir.path())?, "req-p3")?;
    assert_eq!(unwrap_result(&ok_rec)["capacity_credit"], 48_000);
    let snap = ResearchStore::open(dir.path(), false)?.load_snapshot()?;
    let state = assess_route_state(&snap, "route-api")?;
    assert_eq!(state["context_status"], "verified_for_route");
    assert_eq!(state["verified_capacity_tokens"], 48_000);

    // Completed Codex capacity probes with omitted, malformed, or unverified context_evidence are rejected.
    for (idx, override_ev) in [
        None,
        Some(json!({})),
        Some(json!({"input_verified": "true"})),
        Some(json!({
            "input_verified": false,
            "isolation_assurance_tier": "observed_runtime_rollout",
            "details": {},
        })),
    ]
    .into_iter()
    .enumerate()
    {
        let mut rejected_codex_cap = base_probe(
            &format!("probe-codex-cap-rej-{idx}"),
            "route-codex",
            "completed",
            "ALLOW-1 EVID-1",
        );
        if let Some(obj) = rejected_codex_cap.as_object_mut() {
            match override_ev {
                Some(ev) => {
                    obj.insert("context_evidence".into(), ev);
                }
                None => {
                    obj.remove("context_evidence");
                }
            }
        }
        rejected_codex_cap["capacity"] = json!({"input_tokens": 32_000});
        assert!(
            record_route_probe(
                dir.path(),
                rejected_codex_cap,
                current_rev(dir.path())?,
                &format!("req-p4-rej-{idx}"),
            )
            .is_err(),
            "codex completed capacity probe case {idx} must be rejected"
        );
    }

    // Incomplete Codex capacity probe with unverified rollout evidence succeeds and receives zero credit.
    let mut codex_cap = base_probe(
        "probe-codex-cap",
        "route-codex",
        "incomplete",
        "ALLOW-1 EVID-1",
    );
    codex_cap["context_evidence"] = json!({
        "input_verified": false,
        "isolation_assurance_tier": "observed_runtime_rollout",
        "details": {},
    });
    codex_cap["capacity"] = json!({"input_tokens": 32_000});
    let codex_rec = record_route_probe(dir.path(), codex_cap, current_rev(dir.path())?, "req-p4")?;
    assert_eq!(unwrap_result(&codex_rec)["capacity_credit"], 0);
    let snap = ResearchStore::open(dir.path(), false)?.load_snapshot()?;
    let codex_state = assess_route_state(&snap, "route-codex")?;
    assert_eq!(codex_state["context_status"], "unverified");
    assert!(codex_state["verified_capacity_tokens"].is_null());

    // Contaminated capacity probe poisons route-api immediately.
    let mut cap_bad = base_probe(
        "probe-cap-bad",
        "route-api",
        "completed",
        "ALLOW-1 EVID-1 SECRET-TOKEN",
    );
    cap_bad["capacity"] = json!({"input_tokens": 16_000});
    record_route_probe(dir.path(), cap_bad, current_rev(dir.path())?, "req-p5")?;
    let snap = ResearchStore::open(dir.path(), false)?.load_snapshot()?;
    let contaminated_state = assess_route_state(&snap, "route-api")?;
    assert_eq!(contaminated_state["context_status"], "contaminated");
    assert!(contaminated_state["verified_capacity_tokens"].is_null());

    // Caller-supplied capacity.verified_input_tokens is rejected.
    let mut cap_spoof = base_probe(
        "probe-cap-spoof",
        "route-api",
        "completed",
        "ALLOW-1 EVID-1",
    );
    cap_spoof["capacity"] = json!({"input_tokens": 1, "verified_input_tokens": 999_999});
    assert!(
        record_route_probe(dir.path(), cap_spoof, current_rev(dir.path())?, "req-spoof").is_err()
    );

    let feasible = compute_capacity_stop_plan(100_000, 10_000, 5_000, Some(200_000), Some(48_000));
    assert_eq!(feasible["action"], "run_clearing_probe");
    assert_eq!(feasible["target_input_tokens"], 115_000);
    let infeasible = compute_capacity_stop_plan(100_000, 10_000, 5_000, Some(80_000), Some(48_000));
    assert_eq!(infeasible["action"], "switch_route_or_reduce_packet");
    assert!(infeasible["target_input_tokens"].is_null());
    Ok(())
}

#[test]
fn validates_review_lineage_displays_no_progress_and_chain_projection() -> Result<(), Box<dyn Error>>
{
    let dir = tempfile::tempdir()?;
    let store = open_init_store(dir.path())?;
    let artifacts = store.build_artifact_store();

    register_review_route(
        dir.path(),
        json!({
            "id": "r1",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {},
        }),
        current_rev(dir.path())?,
        "req-r1",
    )?;
    record_route_probe(
        dir.path(),
        base_probe("p1", "r1", "completed", "ALLOW-1 EVID-1"),
        current_rev(dir.path())?,
        "req-p1",
    )?;

    let missing_parent = create_review_assignment(
        dir.path(),
        json!({
            "id": "asg-orphan",
            "role": "bar",
            "reviewer_id": "rev-1",
            "author_id": "auth-1",
            "route_id": "r1",
            "context": {"parent_assignment_id": "does-not-exist"},
        }),
        current_rev(dir.path())?,
        "req-orphan",
    )
    .err()
    .ok_or("expected missing parent failure")?;
    assert!(missing_parent.to_string().contains("review_record_missing"));

    let bad_refusal = create_review_assignment(
        dir.path(),
        json!({
            "id": "asg-bad-ref",
            "role": "bar",
            "reviewer_id": "rev-1",
            "author_id": "auth-1",
            "route_id": "r1",
            "context": {
                "output_refusal": {
                    "assignment_id": "missing-asg",
                    "attempt_id": "missing-att",
                }
            },
        }),
        current_rev(dir.path())?,
        "req-bad-ref",
    )
    .err()
    .ok_or("expected output_refusal mismatch failure")?;
    assert!(
        bad_refusal
            .to_string()
            .contains("review_refusal_origin_mismatch")
    );

    // Media preflight classification.
    assert!(adapter_supports_media("openai_responses_v1", "image/png"));
    assert!(!adapter_supports_media("codex_cli_v1", "image/png"));
    assert!(adapter_max_media_bytes("openai_responses_v1").is_some());

    let png_bytes = b"\x89PNG\r\n\x1a\nfakebody";
    let png_ref = artifacts.put_bytes(png_bytes, "image/png")?;
    let bogus_ref = artifacts.put_bytes(b"not-a-png", "image/png")?;
    let displays = vec![
        json!({"id": "fig-ok", "artifact": png_ref}),
        json!({"id": "fig-bad", "artifact": bogus_ref}),
    ];
    let visual = preflight_required_displays(
        &json!({"id": "r-vis", "adapter": "openai_responses_v1"}),
        &displays,
        &artifacts,
    );
    assert_eq!(visual["counts"]["deliverable"], 1);
    assert_eq!(visual["counts"]["invalid_bytes"], 1);
    assert_eq!(visual["all_deliverable"], false);

    let text_only = preflight_required_displays(
        &json!({"id": "r-txt", "adapter": "codex_cli_v1"}),
        &displays,
        &artifacts,
    );
    assert_eq!(text_only["counts"]["omitted_by_transport"], 2);

    let ft_hint =
        describe_source_no_progress("fulltext", &["doi:10.1/b".into(), "doi:10.1/a".into()]);
    assert!(ft_hint["commands"].to_string().contains("import-fulltext"));
    let abs_hint = describe_source_no_progress("abstract", &["doi:10.1/a".into()]);
    assert!(abs_hint["commands"].to_string().contains("availability"));

    // Cycle and closed_by_post chain projection terminates cleanly.
    store.mutate(
        "test.seed_cycle",
        json!({}),
        current_rev(dir.path())?,
        "req-cycle",
        |tx| {
            tx.put_record(
                "review_assignment",
                "cyc-a",
                json!({"id": "cyc-a", "slot_id": "s1", "recorded_revision": 1, "context": {"parent_assignment_id": "cyc-b"}}),
            )?;
            tx.put_record(
                "review_assignment",
                "cyc-b",
                json!({"id": "cyc-b", "slot_id": "s1", "recorded_revision": 2, "context": {"parent_assignment_id": "cyc-a"}}),
            )?;
            Ok(json!({}))
        },
    )?;
    let snap = ResearchStore::open(dir.path(), false)?.load_snapshot()?;
    let chains = project_review_chains(
        &snap,
        Some(&json!({"id": "post-1", "recorded_revision": 5})),
    );
    assert!(!chains.is_empty());
    let serialized = serde_json::to_string(&chains)?;
    assert!(serialized.contains("assignment_parent_cycle"));
    assert!(serialized.contains("closed_by_post"));
    Ok(())
}

#[test]
fn validates_fulltext_options_search_caps_and_gap_basis() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let _ = open_init_store(dir.path())?;

    let txt_path = dir.path().join("paper.txt");
    fs::write(&txt_path, "Plain UTF-8 proof notes for testing.")?;
    let dry = validate_fulltext_import(&txt_path, "text/plain")?;
    assert_eq!(dry["valid"], true);
    assert!(validate_fulltext_import(&txt_path, "text/html").is_err());
    assert!(validate_fulltext_import(&txt_path, "application/pdf").is_err());
    let html_disguised = dir.path().join("fake.txt");
    fs::write(
        &html_disguised,
        "<!doctype html><html><body>oops</body></html>",
    )?;
    assert!(validate_fulltext_import(&html_disguised, "text/plain").is_err());

    let origin = FulltextOrigin {
        saved_by: "author-name".into(),
        obtained_from: "https://example.org/paper.txt".into(),
        obtained_at: "2026-12-09T00:00:00Z".into(),
        statement: "Author copy".into(),
    };
    let rev_before = current_rev(dir.path())?;
    let preview = import_fulltext_file_with_options(
        dir.path(),
        "url:https://example.org/paper.txt",
        &txt_path,
        &origin,
        "req-ft-check",
        rev_before,
        FulltextImportOptions {
            check_only: true,
            ocr: true,
            visual_inspection_required: true,
        },
    )?;
    assert_eq!(preview["check_only"], true);
    assert_eq!(preview["imported"], false);
    assert_eq!(current_rev(dir.path())?, rev_before);

    let imported = import_fulltext_file_with_options(
        dir.path(),
        "url:https://example.org/paper.txt",
        &txt_path,
        &origin,
        "req-ft-save",
        rev_before,
        FulltextImportOptions {
            check_only: false,
            ocr: true,
            visual_inspection_required: true,
        },
    )?;
    let imported_rec = unwrap_result(&imported);
    assert!(
        imported_rec["supplied"]["note"]
            .as_str()
            .unwrap_or("")
            .contains("author-name")
    );
    assert_eq!(imported_rec["extraction_options"]["ocr"], true);
    assert_eq!(imported_rec["visual_inspection_required"], true);

    // hits_per_query enforcement and url_only_work_ids exposure.
    let over_cap = record_literature_search(
        dir.path(),
        json!({
            "id": "ls-over",
            "profile": "research",
            "purpose": "direct",
            "question": "What are known ramsey bounds?",
            "queries": ["ramsey bounds"],
            "hits_per_query": 1,
            "captured_at": "2026-12-09T00:00:00Z",
            "found_work_ids": ["doi:10.1/a", "doi:10.1/b"],
            "verdict": "novel-confirmed",
            "cited_work_ids": [],
            "impact": "baseline",
            "gaps": [],
            "responses": [],
            "dispositions": {"doi:10.1/a": "relevant", "doi:10.1/b": "relevant"},
        }),
        current_rev(dir.path())?,
        "req-ls-over",
    )
    .err()
    .ok_or("expected hits_per_query error")?;
    assert!(over_cap.to_string().contains("hits_per_query"));

    let ok_search = record_literature_search(
        dir.path(),
        json!({
            "id": "ls-ok",
            "profile": "research",
            "purpose": "direct",
            "question": "Check preprint page",
            "queries": ["preprint page"],
            "hits_per_query": 2,
            "captured_at": "2026-12-09T00:00:00Z",
            "found_work_ids": ["url:https://example.org/note", "doi:10.1/a"],
            "verdict": "novel-confirmed",
            "cited_work_ids": [],
            "impact": "baseline",
            "gaps": [],
            "responses": [],
            "dispositions": {
                "url:https://example.org/note": "relevant",
                "doi:10.1/a": "relevant",
            },
        }),
        current_rev(dir.path())?,
        "req-ls-ok",
    )?;
    let ok_search_rec = unwrap_result(&ok_search);
    assert_eq!(
        ok_search_rec["url_only_work_ids"],
        json!(["url:https://example.org/note"])
    );

    // Normalized excerpt and gap basis validator.
    assert_eq!(GAP_BASIS_PROTOCOL, "exactory-openness-gap-basis-v1");
    let units = BTreeMap::from([(
        "u1".to_string(),
        "Theorem 1 (Erd\u{0151}s):\n\tevery\u{00a0}  \"finite\" graph admits a bound.".to_string(),
    )]);
    assert!(
        match_normalized_excerpt(
            &units["u1"],
            "Theorem 1 (Erd\u{0151}s): every \"finite\" graph"
        )
        .is_ok()
    );
    let valid_gaps = vec![json!({
        "formulation": "No lower bound covers k >= 4.",
        "basis": [{"unit": "u1", "text": "every \"finite\" graph admits a bound."}],
    })];
    assert!(validate_gap_basis_entries(&valid_gaps, &units).is_ok());

    let bad_key_gaps = vec![json!({
        "formulation": "No lower bound covers k >= 4.",
        "basis": [{"unit": "u1", "text": "every \"finite\" graph", "bogus_key": 1}],
    })];
    let gap_err = validate_gap_basis_entries(&bad_key_gaps, &units)
        .err()
        .ok_or("expected unknown key gap error")?;
    assert_eq!(gap_err["check"], "gap_basis");
    assert!(
        gap_err["path"]
            .as_str()
            .unwrap_or("")
            .contains("gaps[0].basis[0]")
    );
    let unknown_unit_gaps = vec![json!({
        "formulation": "No lower bound covers k >= 4.",
        "basis": [{"unit": "undelivered-unit", "text": "anything"}],
    })];
    assert!(validate_gap_basis_entries(&unknown_unit_gaps, &units).is_err());
    Ok(())
}

#[test]
fn enforces_v6_candidate_fields_strict_slate_arrays_citations_and_export_verify()
-> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let store = open_init_store(dir.path())?;
    let artifacts = store.build_artifact_store();

    init_problem_workspace(
        dir.path(),
        json!({
            "slug": "sample-v6",
            "title": "Sample v6 problem",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["Alice"],
            "review_protocol": PROBLEM_REVIEW_PROTOCOL_V6,
        }),
        current_rev(dir.path())?,
        "req-init",
    )?;

    let status = compute_workspace_status(dir.path())?;
    assert!(status.get("milestone").is_some());
    let next = compute_next_action(dir.path())?;
    assert!(next.get("action").and_then(Value::as_str).is_some());

    let missing_v6 = record_problem_candidate(
        dir.path(),
        json!({
            "id": "cand-1",
            "previous": null,
            "statement": "Every X satisfies Y.",
            "source": {"kind": "literature", "reference": "arxiv:2501.00002v1"},
            "observation": "gap",
            "neighbours": [],
            "disposition": {"status": "open", "reason": "strong", "evidence_needed": null},
            "potential": {"significance": {"B1": 2, "B2": 2}, "priority": 2, "readiness": "pass"},
        }),
        current_rev(dir.path())?,
        "req-cand-1",
    )
    .err()
    .ok_or("expected v6 missing field error")?;
    assert!(
        missing_v6.to_string().contains("problem_v6_field_missing"),
        "unexpected error: {missing_v6}"
    );

    let bad_slate = record_problem_slate(
        dir.path(),
        json!({
            "id": "slate-1",
            "selected": ["cand-1", 42],
            "review_ids": ["rev-1"],
            "bar_review_ids": ["bar-1"],
        }),
        current_rev(dir.path())?,
        "req-slate-bad",
    )
    .err()
    .ok_or("expected non-string array rejection")?;
    assert!(!bad_slate.to_string().is_empty());

    // Exact UTF-8 byte-slice citation metadata (with multi-byte Unicode prefix).
    let body =
        "Note by Erd\u{0151}s \u{2014} On Hypergraph Discrepancy Bounds\nAuthors: Alice Smith\n";
    let title = "On Hypergraph Discrepancy Bounds";
    let start = body.find(title).ok_or("title offset")?;
    let end = start + title.len();
    let art = artifacts.put_bytes(body.as_bytes(), "text/plain")?;
    let work_id = "url:https://example.org/discrepancy";
    record_problem_citation_metadata(
        dir.path(),
        json!({
            "work_id": work_id,
            "url": "https://example.org/discrepancy",
            "title": title,
            "authors": ["Alice Smith"],
            "artifact": art,
            "title_byte_start": start,
            "title_byte_end": end,
        }),
        current_rev(dir.path())?,
        "req-cit-meta",
    )?;
    let checked = check_problem_citations(
        dir.path(),
        &[json!({
            "work_id": work_id,
            "url": "https://example.org/discrepancy",
            "title": title,
            "authors": ["Alice Smith"],
        })],
    )?;
    assert!(serde_json::to_string(&checked)?.contains("verified_by_record"));
    let bare_doi = check_problem_citations(dir.path(), &[json!({"work_id": "doi:"})])?;
    assert!(!serde_json::to_string(&bare_doi)?.contains("verified_by_record"));

    // Export citation bindings keep exact acquired identifier without unrelated DOI substitution.
    store.mutate(
        "test.seed_works",
        json!({}),
        current_rev(dir.path())?,
        "req-works",
        |tx| {
            tx.put_record(
                "work",
                "arxiv:2601.00001v1",
                json!({"id": "arxiv:2601.00001v1", "title": "Exact Preprint", "authors": ["Bob"]}),
            )?;
            tx.put_record(
                "work",
                "doi:10.9999/other",
                json!({"id": "doi:10.9999/other", "doi": "10.9999/other", "title": "Other Paper"}),
            )?;
            Ok(json!({}))
        },
    )?;
    let snap = ResearchStore::open(dir.path(), false)?.load_snapshot()?;
    let bindings = resolve_export_citation_bindings(&snap, &["arxiv:2601.00001v1".into()]);
    assert_eq!(bindings.len(), 1);
    assert!(!serde_json::to_string(&bindings[0])?.contains("10.9999/other"));

    // Verify export directory required files, forged empty manifest, tamper, and stray-file rejection.
    let export_dir = dir
        .path()
        .join("final")
        .join("problem")
        .join("exports")
        .join("exp-1");
    fs::create_dir_all(&export_dir)?;
    let stmt_val = json!({
        "id": "st-1",
        "statement": "Statement text",
        "resolution_criteria": "Proof or counterexample.",
    });
    let stmt_bytes = serde_json::to_vec(&stmt_val)?;
    let readiness_bytes = br#"{"ready":true}"#;
    let value_bytes = br#"{"accounts_version":2}"#;
    let stmt_digest = compute_statement_digest(&stmt_val)?;

    // Empty forged manifest without required files is rejected.
    fs::write(
        export_dir.join("manifest.json"),
        serde_json::to_vec(&json!({
            "export_kind": "problem",
            "statement_digest": stmt_digest,
            "files": {},
        }))?,
    )?;
    assert!(
        verify_problem_export_dir(dir.path(), &export_dir, Some(&stmt_digest), None, true).is_err()
    );

    fs::write(export_dir.join("statement.json"), &stmt_bytes)?;
    fs::write(export_dir.join("readiness.json"), readiness_bytes)?;
    fs::write(export_dir.join("value.json"), value_bytes)?;
    fs::write(
        export_dir.join("manifest.json"),
        serde_json::to_vec(&json!({
            "export_kind": "problem",
            "statement_digest": stmt_digest,
            "files": {
                "statement.json": compute_sha256_hex(&stmt_bytes),
                "readiness.json": compute_sha256_hex(readiness_bytes),
                "value.json": compute_sha256_hex(value_bytes),
            },
        }))?,
    )?;
    verify_problem_export_dir(dir.path(), &export_dir, Some(&stmt_digest), None, true)?;
    fs::write(export_dir.join("stray.txt"), b"unexpected")?;
    assert!(
        verify_problem_export_dir(dir.path(), &export_dir, Some(&stmt_digest), None, true).is_err()
    );
    fs::remove_file(export_dir.join("stray.txt"))?;
    fs::write(export_dir.join("statement.json"), b"{\"tampered\":true}")?;
    assert!(
        verify_problem_export_dir(dir.path(), &export_dir, Some(&stmt_digest), None, true).is_err()
    );
    Ok(())
}
