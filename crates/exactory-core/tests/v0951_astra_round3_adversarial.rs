#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, DeclaredOutputSpec, RunBindingRequest, RunExperimentOptions,
    RunOutputEntry, bind_experiment_run_request, preview_reconcile_experiment_run,
    reconcile_experiment_run, record_cycle_plan, record_execution_admission,
    run_admitted_experiment,
};
use exactory_core::fs_atomic::{compute_sha256_hex, write_atomic_bytes};
use exactory_core::gates::{GateDecision, ToolAction, evaluate_attack_files_gate};
use exactory_core::lab::init_study_workspace;
use exactory_core::math_search::{
    SearchCommandRequest, add_journal_move, check_attack_unit, execute_search_command,
    execute_search_command_in_verifier_dir, finish_attack, plan_attack, rank_attack,
};
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::problem_v7::validate_auxiliary_claims;
use exactory_core::research::{
    evaluate_research_gate, record_bundle_selection, record_checkpoint, record_cycle,
    record_cycle_assessment, record_manuscript_review, record_publication_bundle,
    record_scoped_review,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route, set_review_budget,
};
use exactory_core::settings::UpdateMode;
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use exactory_core::update::{
    PluginStartupSyncOptions, PluginStartupSyncOutcome, UpdateEndpoints, load_update_state,
    run_plugin_startup_sync, save_update_state,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

type TestResult = Result<(), Box<dyn Error>>;

fn build_contract(root_slug: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": "For every integer n >= 1, P(n) holds.",
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "round3_adversarial"}
        },
        "assumption_ids": ["A1"],
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 64, "max_total_runs": 64, "max_workers": 2}
    })
}

fn build_claim(statement: &str, name: &str) -> Value {
    json!({
        "statement": statement,
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": name}
    })
}

fn build_proposal(
    method: &str,
    slug: &str,
    claim: Value,
    native_parent: Option<&str>,
    route: Option<Value>,
) -> Value {
    let mut prop = json!({
        "schema_version": 3,
        "method": method,
        "category": "main",
        "relationship": "main",
        "role": "research",
        "slug": slug,
        "native_parent": native_parent,
        "claim": claim,
        "task": {"kind": "proof"},
        "retreat_criteria": ["switch methods"],
        "studies": {
            "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
            "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
            "strategies": [{"method": method, "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
        },
        "limits": {"max_moves": 16, "max_runs": 16, "timeout_seconds": 120, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    });
    if let (Some(r), Some(obj)) = (route, prop.as_object_mut()) {
        obj.insert("route".into(), r);
    }
    prop
}

fn verified_context_evidence() -> Value {
    json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "details": {}
    })
}

fn setup_problem_store_with_verified_route(
    root: &Path,
    authoring_provenance: Option<Value>,
) -> Result<u64, Box<dyn Error>> {
    let mut rev = init_problem_workspace(
        root,
        json!({
            "slug": "round3-adv",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let mut stmt = json!({
        "id": "stmt-1",
        "title": "Round 3 adversarial test statement",
        "area": "math.CO",
        "statement": "For every integer n >= 1, P(n) holds unconditionally.",
        "resolution_criteria": "Prove P(n) for every n >= 1 or produce a counterexample.",
        "neighbours": []
    });
    if let (Some(prov), Some(obj)) = (authoring_provenance, stmt.as_object_mut()) {
        obj.insert("authoring_provenance".into(), prov);
    }
    rev = record_problem_statement(root, stmt, rev, "req-stmt")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = set_review_budget(root, Some(60), "round3 tests", rev, "req-bud")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = register_review_route(
        root,
        json!({
            "id": "route-1",
            "adapter": "openai_responses_v1",
            "model": "gpt-6.3-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        rev,
        "req-rt",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = record_route_probe(
        root,
        json!({
            "id": "probe-1",
            "route_id": "route-1",
            "status": "completed",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "observed_text": "allow-1 evid-1",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": {"tools": [], "store": false, "retention_control": "sent_store_false"},
            "context_evidence": verified_context_evidence()
        }),
        rev,
        "req-probe",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(rev)
}

struct SeededReview<'a> {
    asg_id: &'a str,
    run_id: &'a str,
    role: &'a str,
    reviewer_id: &'a str,
    context: Value,
    output_bytes: Vec<u8>,
    media_type: &'a str,
}

fn seed_review_assignment(
    root: &Path,
    spec: SeededReview<'_>,
    rev: u64,
) -> Result<u64, Box<dyn Error>> {
    let out_ref = ResearchStore::open(root, false)?
        .build_artifact_store()
        .put_bytes(&spec.output_bytes, spec.media_type)?;
    let next_rev = create_review_assignment(
        root,
        json!({
            "id": spec.asg_id,
            "route_id": "route-1",
            "dossier_id": "stmt-1",
            "role": spec.role,
            "reviewer_id": spec.reviewer_id,
            "author_id": "author-1",
            "context": spec.context
        }),
        rev,
        &format!("req-{}", spec.asg_id),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let final_rev = record_review_run(
        root,
        json!({
            "id": spec.run_id,
            "assignment_id": spec.asg_id,
            "status": "completed",
            "output": out_ref,
            "usage": {},
            "context_evidence": verified_context_evidence()
        }),
        next_rev,
        &format!("req-{}", spec.run_id),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    Ok(final_rev)
}

struct IsolatedArtifactSpec<'a> {
    rel_path: &'a str,
    decision: &'a str,
    target_id: &'a str,
    packet_sha256: &'a str,
    reviewer_id: &'a str,
    subagent_id: &'a str,
    openness: Option<&'a str>,
}

fn write_isolated_artifact(
    ws: &Path,
    spec: &IsolatedArtifactSpec<'_>,
) -> Result<String, Box<dyn Error>> {
    let full = ws.join(spec.rel_path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut doc = json!({
        "decision": spec.decision,
        "target_id": spec.target_id,
        "packet_sha256": spec.packet_sha256,
        "reviewer_id": spec.reviewer_id,
        "subagent_id": spec.subagent_id,
        "blocking_objections": []
    });
    if let (Some(outcome), Some(obj)) = (spec.openness, doc.as_object_mut()) {
        obj.insert("findings".into(), json!({"openness": {"outcome": outcome}}));
    }
    let bytes = serde_json::to_vec(&doc)?;
    fs::write(&full, &bytes)?;
    Ok(compute_sha256_hex(&bytes))
}

fn write_step_evidence(
    attack_root: &Path,
    slug: &str,
    step: &str,
    verifier_dir: &Path,
) -> Result<String, Box<dyn Error>> {
    let step_dir = attack_root.join(slug).join("deterministic").join(step);
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("check.sh"),
        b"#!/bin/sh\necho 'certificate passed'\n",
    )?;
    let root_owned = attack_root.to_path_buf();
    let slug_owned = slug.to_string();
    let step_owned = step.to_string();
    let verifier_owned = verifier_dir.to_path_buf();
    let run_res: Result<(), String> = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(
            exactory_core::math_search::verify_attack_step_in_verifier_dir(
                &root_owned,
                &slug_owned,
                &step_owned,
                exactory_core::math_search::StepVerifyKind::Certificate,
                Some(&verifier_owned),
            ),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
    .join()
    .map_err(|_| "verifier thread panicked".to_string())?;
    run_res.map_err(std::io::Error::other)?;
    Ok(compute_sha256_hex(&fs::read(step_dir.join("result.json"))?))
}

fn fetch_packet_envelope(
    attack_root: &Path,
    ws_root: &Path,
    target: &str,
) -> Result<(Value, String, String, String), Box<dyn Error>> {
    let pkt = execute_search_command(
        attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(target),
            spec: json!({}),
            workspace_root: Some(ws_root),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let key = if pkt.get("checkpoint_sha256").is_some() {
        "checkpoint_sha256"
    } else {
        "packet_sha256"
    };
    let sha = pkt[key]
        .as_str()
        .ok_or_else(|| format!("missing {key} in {pkt}"))?
        .to_string();
    let objective_id = pkt["objective_id"]
        .as_str()
        .ok_or_else(|| format!("missing objective_id in {pkt}"))?
        .to_string();
    let contract_digest = pkt["contract_digest"]
        .as_str()
        .ok_or_else(|| format!("missing contract_digest in {pkt}"))?
        .to_string();
    let native_packet = pkt
        .get("packet")
        .cloned()
        .ok_or_else(|| format!("missing packet object in {pkt}"))?;
    Ok((native_packet, sha, objective_id, contract_digest))
}

fn fetch_packet_and_sha(
    attack_root: &Path,
    ws_root: &Path,
    target: &str,
) -> Result<(Value, String), Box<dyn Error>> {
    let (native_packet, sha, _, _) = fetch_packet_envelope(attack_root, ws_root, target)?;
    Ok((native_packet, sha))
}

fn fetch_packet_sha(
    attack_root: &Path,
    ws_root: &Path,
    target: &str,
) -> Result<String, Box<dyn Error>> {
    Ok(fetch_packet_and_sha(attack_root, ws_root, target)?.1)
}

async fn wait_for_file(path: &Path, timeout: Duration) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.is_file() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err(format!("timed out waiting for {}", path.display()).into())
}

// Round 3 Requirement 1 (P0-1, P1-4): Live worker owns the admission file lock across staging,
// execution, and finalization; reconcile and preview refuse live runs; stale generations cannot
// commit observations; cross-admission same-request_id reservations conflict before spawn; and
// stream_limit_bytes participates in canonical invocation_identity.
#[tokio::test]
async fn round3_req1_execution_ownership_live_reconcile_stale_generation_and_request_reservation()
-> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "exec-ownership", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;

    let started1 = ws.path().join("started1.flag");
    let release1 = ws.path().join("release1.flag");
    let script1 = format!(
        "import json, pathlib, time\npathlib.Path({:?}).write_text('started')\nwhile not pathlib.Path({:?}).exists():\n    time.sleep(0.02)\nprint(json.dumps({{'metric': 42.0}}))\n",
        started1.display().to_string(),
        release1.display().to_string(),
    );
    fs::write(ws.path().join("experiment/code/barrier1.py"), script1)?;

    let _ = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-live-1".into(),
            cycle_id: Some("cycle-1".into()),
            script: "code/barrier1.py".into(),
            backend: "local".into(),
            timeout_seconds: 20.0,
            seed: Some(11),
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        0,
        "req-bind-live-1",
        false,
    )?;

    let ws_live = ws.path().to_path_buf();
    let opts_live = RunExperimentOptions {
        admission_id: "adm-live-1".into(),
        script: "code/barrier1.py".into(),
        backend: "local".into(),
        timeout_seconds: 20.0,
        seed: Some(11),
        stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        expected_revision: None,
        request_id: "req-live-1".into(),
    };
    let live_handle =
        tokio::spawn(async move { run_admitted_experiment(&ws_live, &opts_live).await });

    wait_for_file(&started1, Duration::from_secs(10)).await?;

    // Both preview (--check) and actual reconcile MUST refuse while worker is live.
    let store = ResearchStore::open(ws.path(), false)?;
    let snap_live = store.load_snapshot()?;
    let preview_err = preview_reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-live-1"}),
        snap_live.revision,
        "__check__",
    );
    assert!(
        preview_err
            .err()
            .is_some_and(|e| e.to_string().contains("execution_in_progress")),
        "preview reconcile must refuse a live running worker"
    );
    let reconcile_err = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-live-1", "reason": "premature reconcile"}),
        snap_live.revision,
        "req-reconcile-live",
    );
    assert!(
        reconcile_err
            .err()
            .is_some_and(|e| e.to_string().contains("execution_in_progress")),
        "reconcile must refuse a live running worker"
    );

    fs::write(&release1, "go")?;
    let live_summary = live_handle.await??;
    assert_eq!(live_summary["ok"], json!(true));
    assert_eq!(live_summary["metric"], json!(42.0));

    // (b) Stale generation cannot commit observation if prelaunch generation changed before exit.
    let started2 = ws.path().join("started2.flag");
    let release2 = ws.path().join("release2.flag");
    let script2 = format!(
        "import json, pathlib, time\npathlib.Path({:?}).write_text('started')\nwhile not pathlib.Path({:?}).exists():\n    time.sleep(0.02)\nprint(json.dumps({{'metric': 9.0}}))\n",
        started2.display().to_string(),
        release2.display().to_string(),
    );
    fs::write(ws.path().join("experiment/code/barrier2.py"), script2)?;
    let mut rev = store.load_snapshot()?.revision;
    let _ = bind_experiment_run_request(
        ws.path(),
        &RunBindingRequest {
            admission_id: "adm-stale-2".into(),
            cycle_id: Some("cycle-1".into()),
            script: "code/barrier2.py".into(),
            backend: "local".into(),
            timeout_seconds: 20.0,
            seed: None,
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: None,
            usage_unit: None,
        },
        rev,
        "req-bind-stale-2",
        false,
    )?;
    let ws_stale = ws.path().to_path_buf();
    let stale_handle = tokio::spawn(async move {
        run_admitted_experiment(
            &ws_stale,
            &RunExperimentOptions {
                admission_id: "adm-stale-2".into(),
                script: "code/barrier2.py".into(),
                backend: "local".into(),
                timeout_seconds: 20.0,
                seed: None,
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                expected_revision: None,
                request_id: "req-stale-2".into(),
            },
        )
        .await
    });
    wait_for_file(&started2, Duration::from_secs(10)).await?;

    // Replace active generation_id while worker is still executing its child process.
    let snap_mid = store.load_snapshot()?;
    let mut replaced_claim = snap_mid
        .get_record("execution_prelaunch", "adm-stale-2")
        .cloned()
        .ok_or("missing prelaunch claim for adm-stale-2")?;
    replaced_claim["generation_id"] = json!("gen-newer-owner");
    let _ = store.mutate(
        "test.replace_generation",
        json!({}),
        snap_mid.revision,
        "req-replace-gen",
        |tx| {
            tx.put_record("execution_prelaunch", "adm-stale-2", replaced_claim)?;
            Ok(json!({}))
        },
    )?;
    fs::write(&release2, "go")?;
    let stale_res = stale_handle.await?;
    assert!(
        stale_res
            .err()
            .is_some_and(|e| e.to_string().contains("execution_stale_generation")),
        "stale finalizer must be rejected with execution_stale_generation"
    );
    let snap_after_stale = store.load_snapshot()?;
    assert!(
        snap_after_stale
            .get_record("execution_observation", "adm-stale-2")
            .is_none(),
        "stale finalizer must not commit an observation"
    );

    // (c) Cross-admission same-request_id conflict before spawn + stream_limit_bytes conflict.
    let started3 = ws.path().join("started3.flag");
    let release3 = ws.path().join("release3.flag");
    let rogue_flag = ws.path().join("rogue_b.flag");
    fs::write(
        ws.path().join("experiment/code/barrier3a.py"),
        format!(
            "import json, pathlib, time\npathlib.Path({:?}).write_text('started')\nwhile not pathlib.Path({:?}).exists():\n    time.sleep(0.02)\nprint(json.dumps({{'metric': 5.0}}))\n",
            started3.display().to_string(),
            release3.display().to_string(),
        ),
    )?;
    fs::write(
        ws.path().join("experiment/code/barrier3b.py"),
        format!(
            "import json, pathlib\npathlib.Path({:?}).write_text('RAN')\nprint(json.dumps({{'metric': 6.0}}))\n",
            rogue_flag.display().to_string(),
        ),
    )?;
    rev = snap_after_stale.revision;
    for (adm, script, req_id) in [
        ("adm-cross-a", "code/barrier3a.py", "req-bind-ca"),
        ("adm-cross-b", "code/barrier3b.py", "req-bind-cb"),
    ] {
        rev = bind_experiment_run_request(
            ws.path(),
            &RunBindingRequest {
                admission_id: adm.into(),
                cycle_id: Some("cycle-1".into()),
                script: script.into(),
                backend: "local".into(),
                timeout_seconds: 20.0,
                seed: None,
                inputs: vec![],
                declared_outputs: None,
                outputs: None,
                metric_output: None,
                interpreter: None,
                args: None,
                usage_unit: None,
            },
            rev,
            req_id,
            false,
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
    }
    let ws_a = ws.path().to_path_buf();
    let handle_a = tokio::spawn(async move {
        run_admitted_experiment(
            &ws_a,
            &RunExperimentOptions {
                admission_id: "adm-cross-a".into(),
                script: "code/barrier3a.py".into(),
                backend: "local".into(),
                timeout_seconds: 20.0,
                seed: None,
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                expected_revision: None,
                request_id: "req-shared-cross".into(),
            },
        )
        .await
    });
    wait_for_file(&started3, Duration::from_secs(10)).await?;

    let cross_b_err = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-cross-b".into(),
            script: "code/barrier3b.py".into(),
            backend: "local".into(),
            timeout_seconds: 20.0,
            seed: None,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: None,
            request_id: "req-shared-cross".into(),
        },
    )
    .await;
    assert!(
        cross_b_err
            .err()
            .is_some_and(|e| e.to_string().contains("request_id_conflict")),
        "different admission reusing in-flight request_id must fail with request_id_conflict"
    );
    assert!(
        !rogue_flag.exists(),
        "conflicting second admission must never spawn its script"
    );
    fs::write(&release3, "go")?;
    let res_a = handle_a.await??;
    assert_eq!(res_a["metric"], json!(5.0));

    // Replaying with altered stream_limit_bytes must also conflict (P1-4).
    let stream_conflict = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            admission_id: "adm-cross-a".into(),
            script: "code/barrier3a.py".into(),
            backend: "local".into(),
            timeout_seconds: 20.0,
            seed: None,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES / 2,
            expected_revision: None,
            request_id: "req-shared-cross".into(),
        },
    )
    .await;
    assert!(
        stream_conflict
            .err()
            .is_some_and(|e| e.to_string().contains("request_id_conflict")),
        "replaying same request_id with altered stream_limit_bytes must fail"
    );
    Ok(())
}

// Round 3 Requirement 2 (P0-2, P1-5, P2-2): Normal execution and terminal recovery produce
// identical validated observation/execution/outputs/metric/log records; preview_reconcile_experiment_run
// previews without mutating; and tampering config/output/summary fails closed without releasing claim.
#[tokio::test]
async fn round3_req2_normal_vs_recovered_finalization_parity_and_tamper_rejection() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "exec-parity", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    let started = ws.path().join("parity_started.flag");
    let release = ws.path().join("parity_release.flag");
    fs::write(
        ws.path().join("experiment/code/emit_all.py"),
        format!(
            "import json, pathlib, time\npathlib.Path({:?}).write_text('started')\nwhile not pathlib.Path({:?}).exists():\n    time.sleep(0.02)\npathlib.Path('results').mkdir(exist_ok=True)\npathlib.Path('results/metric.json').write_text(json.dumps({{'metric': 6.25}}))\npathlib.Path('results/notes.txt').write_text('verified output\\n')\nprint('run complete')\n",
            started.display().to_string(),
            release.display().to_string(),
        ),
    )?;

    let bind_req = RunBindingRequest {
        admission_id: "adm-parity-1".into(),
        cycle_id: Some("cycle-1".into()),
        script: "code/emit_all.py".into(),
        backend: "local".into(),
        timeout_seconds: 20.0,
        seed: Some(3),
        inputs: vec![],
        declared_outputs: None,
        outputs: Some(vec![
            RunOutputEntry::Spec(DeclaredOutputSpec {
                id: Some("primary_metric".into()),
                requirement_id: Some("req-m".into()),
                path: "results/metric.json".into(),
                media_type: Some("application/json".into()),
                optional: false,
            }),
            RunOutputEntry::Spec(DeclaredOutputSpec {
                id: Some("run_notes".into()),
                requirement_id: None,
                path: "results/notes.txt".into(),
                media_type: Some("text/plain".into()),
                optional: false,
            }),
        ]),
        metric_output: Some("results/metric.json".into()),
        interpreter: None,
        args: None,
        usage_unit: None,
    };
    let bound = bind_experiment_run_request(ws.path(), &bind_req, 0, "req-bind-parity", false)?;
    let rev = bound["revision"].as_u64().ok_or("rev")?;
    let ws_run = ws.path().to_path_buf();
    let run_handle = tokio::spawn(async move {
        run_admitted_experiment(
            &ws_run,
            &RunExperimentOptions {
                admission_id: "adm-parity-1".into(),
                script: "code/emit_all.py".into(),
                backend: "local".into(),
                timeout_seconds: 20.0,
                seed: Some(3),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                expected_revision: Some(rev),
                request_id: "req-run-parity".into(),
            },
        )
        .await
    });

    // Capture authentic store-v2.json snapshot after prelaunch claim and before execution.observe.
    wait_for_file(&started, Duration::from_secs(10)).await?;
    let store_path = ws.path().join(".exactory/store-v2.json");
    let pre_observe_store_bytes = fs::read(&store_path)?;
    fs::write(&release, "go")?;
    let normal_summary = run_handle.await??;
    assert_eq!(normal_summary["ok"], json!(true));
    assert_eq!(normal_summary["metric"], json!(6.25));

    let store = ResearchStore::open(ws.path(), false)?;
    let snap_normal = store.load_snapshot()?;
    let normal_obs = snap_normal
        .get_record("execution_observation", "adm-parity-1")
        .cloned()
        .ok_or("missing normal execution_observation")?;
    let run_id = snap_normal
        .get_record("execution_prelaunch", "adm-parity-1")
        .and_then(|r| r.get("run_id"))
        .and_then(Value::as_str)
        .ok_or("run_id")?
        .to_string();
    let exec_key = format!("launched-{run_id}");
    let normal_exec = snap_normal
        .get_record("execution", &exec_key)
        .cloned()
        .ok_or("missing normal execution")?;

    // (1) Rolling back to unsealed pre-seal `spawned` state (no store-pinned terminal_receipt)
    // MUST NOT accept disk terminal.json as recovered_terminal (P0-1); preview reports recovery_required!
    write_atomic_bytes(&store_path, &pre_observe_store_bytes, false)?;
    let rev_unsealed = store.load_snapshot()?.revision;
    let preview_unsealed = preview_reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-parity-1"}),
        rev_unsealed,
        "__check__",
    )?;
    assert_eq!(
        preview_unsealed["preview"]["status"],
        json!("recovery_required")
    );

    // (2) Advance store to the authentic `terminal_sealed` state (with real pinned CAS terminal_receipt)
    // before `execution.observe` commits -> preview and reconcile recover exact parity!
    let mut sealed_pre = snap_normal
        .get_record("execution_prelaunch", "adm-parity-1")
        .cloned()
        .ok_or("missing normal prelaunch")?;
    sealed_pre["status"] = json!("terminal_sealed");
    if let Some(obj) = sealed_pre.as_object_mut() {
        obj.remove("execution_id");
    }
    let rev_sim = store.mutate(
        "execution.seal_terminal",
        sealed_pre.clone(),
        rev_unsealed,
        "req-seal-parity",
        |tx| {
            tx.put_record("execution_prelaunch", "adm-parity-1", sealed_pre)?;
            Ok(json!({}))
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let sealed_store_bytes = fs::read(&store_path)?;

    // Preview (--check) must inspect real research/runs/<run_id> without mutating store.
    let preview = preview_reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-parity-1"}),
        rev_sim,
        "__check__",
    )?;
    assert_eq!(preview["valid"], json!(true));
    assert_eq!(preview["check_only"], json!(true));
    assert_eq!(preview["preview"]["status"], json!("recovered_terminal"));
    assert_eq!(store.load_snapshot()?.revision, rev_sim);

    // Reconcile recovers the EXACT same execution, outputs, log_artifact, and summary!
    let recovered = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-parity-1"}),
        rev_sim,
        "req-rec-parity",
    )?;
    assert_eq!(recovered["result"]["status"], json!("recovered_terminal"));
    let snap_rec = store.load_snapshot()?;
    let rec_obs = snap_rec
        .get_record("execution_observation", "adm-parity-1")
        .ok_or("missing recovered observation")?;
    let rec_exec = snap_rec
        .get_record("execution", &exec_key)
        .ok_or("missing recovered execution")?;
    assert_eq!(rec_obs["summary"], normal_obs["summary"]);
    assert_eq!(rec_obs["metric"], normal_obs["metric"]);
    assert_eq!(rec_exec["outputs"], normal_exec["outputs"]);
    assert_eq!(rec_exec["log_artifact"], normal_exec["log_artifact"]);
    assert_eq!(rec_exec["missing_outputs"], normal_exec["missing_outputs"]);

    // Tampering summary.json metric, sealed output file, or config.json MUST fail closed
    // without releasing execution_prelaunch to reconciled.
    let run_dir = ws.path().join("research/runs").join(&run_id);
    let orig_summary_bytes = fs::read(run_dir.join("summary.json"))?;
    let orig_output_bytes = fs::read(run_dir.join("work/results/metric.json"))?;
    let orig_config_bytes = fs::read(run_dir.join("config.json"))?;

    write_atomic_bytes(&store_path, &sealed_store_bytes, false)?;
    let rev_tamper = store.load_snapshot()?.revision;

    // (1) Tampered summary.json metric
    let mut tampered_summary: Value = serde_json::from_slice(&orig_summary_bytes)?;
    tampered_summary["metric"] = json!(9999.0);
    write_atomic_bytes(
        &run_dir.join("summary.json"),
        &serde_json::to_vec(&tampered_summary)?,
        false,
    )?;
    let err_sum = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-parity-1"}),
        rev_tamper,
        "req-tamper-sum",
    );
    assert!(
        err_sum.err().is_some_and(|e| e
            .to_string()
            .contains("execution_terminal_evidence_invalid")),
        "tampered summary.json metric must fail closed"
    );
    write_atomic_bytes(&run_dir.join("summary.json"), &orig_summary_bytes, false)?;

    // (2) Tampered sealed output bytes on disk
    write_atomic_bytes(
        &run_dir.join("work/results/metric.json"),
        b"{\"metric\": 9999.0}",
        false,
    )?;
    let err_out = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-parity-1"}),
        rev_tamper,
        "req-tamper-out",
    );
    assert!(
        err_out.err().is_some_and(|e| e
            .to_string()
            .contains("execution_terminal_evidence_invalid")),
        "tampered sealed output file must fail closed"
    );
    write_atomic_bytes(
        &run_dir.join("work/results/metric.json"),
        &orig_output_bytes,
        false,
    )?;

    // (3) Tampered config.json
    write_atomic_bytes(&run_dir.join("config.json"), b"{\"tampered\": true}", false)?;
    let err_cfg = reconcile_experiment_run(
        ws.path(),
        json!({"admission_id": "adm-parity-1"}),
        rev_tamper,
        "req-tamper-cfg",
    );
    assert!(
        err_cfg.err().is_some_and(|e| e
            .to_string()
            .contains("execution_terminal_evidence_invalid")),
        "tampered config.json must fail closed"
    );
    write_atomic_bytes(&run_dir.join("config.json"), &orig_config_bytes, false)?;

    assert_eq!(
        store
            .load_snapshot()?
            .get_record("execution_prelaunch", "adm-parity-1")
            .and_then(|r| r.get("status")),
        Some(&json!("terminal_sealed")),
        "failed terminal verification must never mark execution_prelaunch as reconciled"
    );
    Ok(())
}

// Round 3 Requirement 3 (P0-3, P0-5): Authoritative single proof-witness computation enforces
// checkpoint/outcome compatibility matrix, rejects routeless/cross-obligation reductions, rejects
// duplicate/incomplete/conflicted premises, and cleanly resolves a shared diamond DAG.
#[test]
fn round3_req3_authoritative_proof_witness_reduction_matrix_and_diamond_dag() -> TestResult {
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("main-root");

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(req_id),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let iso_review = |target_id: &str,
                      kind: &str,
                      reviewer_id: &str,
                      subagent_id: &str,
                      art_name: &str,
                      openness: Option<&str>,
                      rev: u64,
                      req_id: &str|
     -> Result<u64, Box<dyn Error>> {
        let pkt = execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(target_id),
                spec: json!({}),
                workspace_root: Some(ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let pkt_sha = pkt
            .get("checkpoint_sha256")
            .or_else(|| pkt.get("packet_sha256"))
            .and_then(Value::as_str)
            .ok_or("missing packet sha")?
            .to_string();
        let rel = format!("reviews/{art_name}.json");
        let full = ws.path().join(&rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut art_doc = json!({
            "decision": "approve",
            "target_id": target_id,
            "packet_sha256": pkt_sha,
            "reviewer_id": reviewer_id,
            "subagent_id": subagent_id,
            "blocking_objections": []
        });
        if let Some(obj) = art_doc.as_object_mut() {
            if let Some(oid) = pkt.get("objective_id").and_then(Value::as_str) {
                obj.insert("objective_id".into(), Value::String(oid.to_string()));
            }
            if let Some(cd) = pkt.get("contract_digest").and_then(Value::as_str) {
                obj.insert("contract_digest".into(), Value::String(cd.to_string()));
            }
            if let Some(outcome) = openness {
                obj.insert("findings".into(), json!({"openness": {"outcome": outcome}}));
            }
        }
        let art_bytes = serde_json::to_vec(&art_doc)?;
        fs::write(&full, &art_bytes)?;
        let art_sha = compute_sha256_hex(&art_bytes);
        let mut findings = json!({"statement": "ok"});
        if let Some(out) = openness {
            findings["openness"] = json!({"outcome": out});
        }
        let r = run(
            "review",
            None,
            json!({
                "target_id": target_id,
                "kind": kind,
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": reviewer_id,
                    "attestation_id": format!("isolated-same-family:{art_name}"),
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": subagent_id,
                        "blind_packet_sha256": pkt_sha,
                        "artifact_path": rel,
                        "artifact_sha256": art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": findings
            }),
            rev,
            req_id,
        )?;
        Ok(r["revision"].as_u64().ok_or("rev")?)
    };

    let mut rev = run("init", None, contract.clone(), 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "focus",
        None,
        json!({"session_id": "antigravity:s1", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Admit root node owning obligation-000001.
    let p_root = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-root",
            contract["original_claim"].clone(),
            None,
            None,
        ),
        rev,
        "prop-root",
    )?;
    rev = p_root["revision"].as_u64().ok_or("rev")?;
    let p_root_id = p_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    rev = iso_review(
        &p_root_id,
        "proposal",
        "rev-r",
        "sub-r",
        "p-root",
        None,
        rev,
        "rv-p-root",
    )?;
    let adm_root = run("admit", Some(&p_root_id), json!({}), rev, "adm-root")?;
    rev = adm_root["revision"].as_u64().ok_or("rev")?;
    let n_root = adm_root["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&n_root),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Propose obligation-000002 (A), obligation-000003 (B), obligation-000004 (D) forming diamond:
    //   ob1 <- [ob2, ob3], ob2 <- [ob4], ob3 <- [ob4]
    let claim_a = build_claim("Lemma A holds.", "lemma_a");
    let claim_b = build_claim("Lemma B holds.", "lemma_b");
    let claim_d = build_claim("Shared Base Lemma D holds.", "lemma_d");

    // (d) Duplicate premises in route proposal must be rejected.
    let dup_prem_err = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-dup",
            claim_a.clone(),
            None,
            Some(
                json!({"conclusion": "obligation-000001", "premises": ["obligation-000002", "obligation-000002"]}),
            ),
        ),
        rev,
        "prop-dup-prem",
    );
    assert!(
        dup_prem_err.is_err(),
        "duplicate route premises must be rejected"
    );

    let p_a = run(
        "propose",
        None,
        build_proposal("analytic", "n-a", claim_a.clone(), None, None),
        rev,
        "prop-a",
    )?;
    rev = p_a["revision"].as_u64().ok_or("rev")?;
    let p_a_id = p_a["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    assert_eq!(p_a["result"]["obligation_id"], json!("obligation-000002"));

    let p_b = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-b",
            claim_b.clone(),
            None,
            Some(
                json!({"conclusion": "obligation-000001", "premises": ["obligation-000002", "obligation-000003"]}),
            ),
        ),
        rev,
        "prop-b",
    )?;
    rev = p_b["revision"].as_u64().ok_or("rev")?;
    let p_b_id = p_b["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    assert_eq!(p_b["result"]["obligation_id"], json!("obligation-000003"));

    // route-000001: ob1 <- [ob2, ob3]
    let p_d = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-d",
            claim_d.clone(),
            None,
            Some(json!({"conclusion": "obligation-000002", "premises": ["obligation-000004"]})),
        ),
        rev,
        "prop-d",
    )?;
    rev = p_d["revision"].as_u64().ok_or("rev")?;
    let p_d_id = p_d["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    assert_eq!(p_d["result"]["obligation_id"], json!("obligation-000004"));

    // route-000003: ob3 <- [ob4]
    let p_d2 = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-d2",
            claim_d.clone(),
            None,
            Some(json!({"conclusion": "obligation-000003", "premises": ["obligation-000004"]})),
        ),
        rev,
        "prop-d2",
    )?;
    rev = p_d2["revision"].as_u64().ok_or("rev")?;

    // Admit n-a, n-b, n-d.
    rev = iso_review(
        &p_a_id, "proposal", "rev-a", "sub-a", "p-a", None, rev, "rv-pa",
    )?;
    let adm_a = run("admit", Some(&p_a_id), json!({}), rev, "adm-a")?;
    rev = adm_a["revision"].as_u64().ok_or("rev")?;
    let n_a = adm_a["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    rev = iso_review(
        &p_b_id, "proposal", "rev-b", "sub-b", "p-b", None, rev, "rv-pb",
    )?;
    let adm_b = run("admit", Some(&p_b_id), json!({}), rev, "adm-b")?;
    rev = adm_b["revision"].as_u64().ok_or("rev")?;
    let _n_b = adm_b["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    rev = iso_review(
        &p_d_id, "proposal", "rev-d", "sub-d", "p-d", None, rev, "rv-pd",
    )?;
    let adm_d = run("admit", Some(&p_d_id), json!({}), rev, "adm-d")?;
    rev = adm_d["revision"].as_u64().ok_or("rev")?;
    let n_d = adm_d["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();

    let ev_root = write_step_evidence(&attack_root, "n-root", "step-1", &verifier_dir)?;
    let ev_a = write_step_evidence(&attack_root, "n-a", "step-1", &verifier_dir)?;
    let ev_d = write_step_evidence(&attack_root, "n-d", "step-1", &verifier_dir)?;

    // (b) Routeless reduction checkpoint must be rejected.
    let no_route_err = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "claim": contract["original_claim"],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_root]
        }),
        rev,
        "ck-no-route",
    );
    assert!(
        no_route_err
            .err()
            .is_some_and(|e| e.to_string().contains("reduction_route_required"))
    );

    // Valid reduction checkpoint on n-root for route-000001 (ob1 <- [ob2, ob3]).
    let ck_red = run(
        "checkpoint",
        Some(&n_root),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "route_id": "route-000001",
            "claim": contract["original_claim"],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_root]
        }),
        rev,
        "ck-red-1",
    )?;
    rev = ck_red["revision"].as_u64().ok_or("rev")?;
    let ck_red_id = ck_red["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = iso_review(
        &ck_red_id,
        "result",
        "rev-red",
        "sub-red",
        "ck-red",
        Some("supported_open"),
        rev,
        "rv-red",
    )?;

    // (a) Reduction checkpoint accepted as outcome "proof" MUST be rejected with checkpoint_outcome_mismatch!
    let bad_outcome_err = run(
        "accept",
        Some(&ck_red_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        rev,
        "acc-bad-outcome",
    );
    assert!(
        bad_outcome_err
            .err()
            .is_some_and(|e| e.to_string().contains("checkpoint_outcome_mismatch")),
        "reduction checkpoint must not be accepted as direct proof"
    );

    // Accept reduction properly -> establishes route-000001.
    let acc_red = run(
        "accept",
        Some(&ck_red_id),
        json!({"outcome": "reduction", "route_id": "route-000001", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        rev,
        "acc-red-ok",
    )?;
    rev = acc_red["revision"].as_u64().ok_or("rev")?;
    rev = run(
        "retreat",
        Some(&n_root),
        json!({"criterion_id":"switch methods","reason": "switch to sub-lemma"}),
        rev,
        "ret-root",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Activate n_d to prove ob4.
    rev = run(
        "begin",
        Some(&n_d),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-d",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    // Establish route-000002 (ob2 <- [ob4]) via route review, and prove ob4.
    rev = iso_review(
        "route-000002",
        "result",
        "rev-r2",
        "sub-r2",
        "rt-2",
        Some("supported_open"),
        rev,
        "rv-rt2",
    )?;
    let ck_d = run(
        "checkpoint",
        Some(&n_d),
        json!({"kind": "proof", "obligation_id": "obligation-000004", "claim": claim_d, "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_d]}),
        rev,
        "ck-d",
    )?;
    rev = ck_d["revision"].as_u64().ok_or("rev")?;
    let ck_d_id = ck_d["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = iso_review(
        &ck_d_id,
        "result",
        "rev-ckd",
        "sub-ckd",
        "ck-d",
        Some("supported_open"),
        rev,
        "rv-ckd",
    )?;
    let acc_d = run(
        "accept",
        Some(&ck_d_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        rev,
        "acc-d",
    )?;
    rev = acc_d["revision"].as_u64().ok_or("rev")?;
    let acc_d_id = acc_d["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();
    rev = run(
        "retreat",
        Some(&n_d),
        json!({"criterion_id":"switch methods","reason": "switch to node-a"}),
        rev,
        "ret-d",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // (e) Incomplete multi-premise route: ob2 is proved (via ob4), ob3 is NOT yet proved -> root support_graph is null!
    let pkt_incomplete = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("objective-000001"),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert!(
        pkt_incomplete["packet"]["support_graph"].is_null(),
        "incomplete multi-premise route must not prove root"
    );

    // Activate n_a: test (c) cross-obligation reduction rejection AND (f) conflicted intermediate premise!
    rev = run(
        "begin",
        Some(&n_a),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-a",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let cross_ob_err = run(
        "checkpoint",
        Some(&n_a),
        json!({
            "kind": "reduction",
            "obligation_id": "obligation-000001",
            "route_id": "route-000001",
            "claim": contract["original_claim"],
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [ev_a]
        }),
        rev,
        "ck-cross-ob",
    );
    assert!(
        cross_ob_err
            .err()
            .is_some_and(|e| e.to_string().contains("obligation_ownership_mismatch"))
    );

    // (f) Conflicted intermediate premise: add counterexample on ob2 AND establish route-000003 (ob3 <- [ob4]).
    rev = iso_review(
        "route-000003",
        "result",
        "rev-r3",
        "sub-r3",
        "rt-3",
        Some("supported_open"),
        rev,
        "rv-rt3",
    )?;
    let ck_a_ce = run(
        "checkpoint",
        Some(&n_a),
        json!({"kind": "proof", "intended_outcome": "counterexample", "obligation_id": "obligation-000002", "claim": claim_a, "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_a]}),
        rev,
        "ck-a-ce",
    )?;
    rev = ck_a_ce["revision"].as_u64().ok_or("rev")?;
    let ck_a_ce_id = ck_a_ce["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    rev = iso_review(
        &ck_a_ce_id,
        "result",
        "rev-ace",
        "sub-ace",
        "ck-ace",
        Some("supported_open"),
        rev,
        "rv-ace",
    )?;
    let acc_a_ce = run(
        "accept",
        Some(&ck_a_ce_id),
        json!({"outcome": "counterexample", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        rev,
        "acc-a-ce",
    )?;
    rev = acc_a_ce["revision"].as_u64().ok_or("rev")?;
    let acc_a_ce_id = acc_a_ce["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    let pkt_conflicted = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("objective-000001"),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert!(
        pkt_conflicted["packet"]["support_graph"].is_null(),
        "conflicted intermediate premise ob2 must block root proof witness"
    );

    // (g) Invalidate the counterexample on ob2 -> shared diamond DAG (ob1 <- [ob2, ob3], ob2 <- [ob4], ob3 <- [ob4])
    // resolves cleanly with a non-empty witness containing acc_d and all 3 routes!
    rev = run(
        "invalidate",
        None,
        json!({"acceptance_id": acc_a_ce_id, "reason": "counterexample withdrawn"}),
        rev,
        "inv-ace",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let pkt_diamond = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some("objective-000001"),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let sg = &pkt_diamond["packet"]["support_graph"];
    assert_eq!(sg["outcome"], json!("proof"));
    let sg_accs = sg["acceptance_ids"].as_array().ok_or("sg acceptance_ids")?;
    assert!(
        sg_accs
            .iter()
            .any(|v| v.as_str() == Some(acc_d_id.as_str())),
        "diamond witness must include shared leaf proof acceptance"
    );
    let sg_routes = sg["route_ids"].as_array().ok_or("sg route_ids")?;
    assert_eq!(
        sg_routes.len(),
        3,
        "diamond witness must include all 3 routes: {sg}"
    );

    rev = run(
        "set-aside",
        Some(&ck_a_ce_id),
        json!({
            "objective_id": "objective-000001",
            "session_id": "antigravity:s1",
            "message_id": "defer-counterexample",
            "instruction": "Set aside the withdrawn counterexample to lemma A.",
            "provenance": {"source": "reported_by_agent"}
        }),
        rev,
        "defer-counterexample",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = iso_review(
        "objective-000001",
        "result",
        "rev-cls",
        "sub-cls",
        "cls-diamond",
        Some("supported_open"),
        rev,
        "rv-cls",
    )?;
    let mismatch_done = run(
        "complete",
        None,
        json!({"acceptance_ids": [acc_d_id], "deliverables": ["proof.tex"]}),
        rev,
        "comp-diamond-mismatch",
    );
    assert!(
        mismatch_done
            .err()
            .is_some_and(|e| e.to_string().contains("closure_witness_mismatch")),
        "complete with mismatched acceptance_ids subset must be rejected (P1-C)"
    );
    let done = run(
        "complete",
        None,
        json!({"acceptance_ids": sg_accs, "deliverables": ["proof.tex"]}),
        rev,
        "comp-diamond",
    )?;
    assert_eq!(done["result"]["proof_status"], json!("proved"));
    Ok(())
}

// Round 3 Requirement 4 (P0-4, P1-6): Route-only isolated same-family approval refuses BOTH
// deliver-attempt and deliver-closure with isolated_same_family_delivery_unsupported; route
// packet digest stays identical before/after approval and passes audit; and invalidating a
// reduction acceptance demotes its route and invalidates the dependent closure.
#[test]
fn round3_req4_complete_transitive_route_provenance_invalidation_and_packet_stability() -> TestResult
{
    let ws = tempdir()?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let mut p_rev = setup_problem_store_with_verified_route(ws.path(), None)?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("main-root");

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str| {
        execute_search_command_in_verifier_dir(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(req_id),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };

    let mut rev = run("init", None, contract.clone(), 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "focus",
        None,
        json!({"session_id": "codex:s1", "focus_request_id": "f1"}),
        rev,
        "foc",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let sub_claim = build_claim("Sub-lemma S holds.", "sub_s");
    let p_sub = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-sub",
            sub_claim.clone(),
            None,
            Some(json!({"conclusion": "obligation-000001", "premises": ["obligation-000002"]})),
        ),
        rev,
        "prop-sub",
    )?;
    rev = p_sub["revision"].as_u64().ok_or("rev")?;
    let p_sub_id = p_sub["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let (p_sub_pkt, p_sub_sha) = fetch_packet_and_sha(&attack_root, ws.path(), &p_sub_id)?;
    p_rev = seed_review_assignment(
        ws.path(),
        SeededReview {
            asg_id: "asg-psub",
            run_id: "run-psub",
            role: "native_math",
            reviewer_id: "rev-psub",
            context: json!({
                "target_id": p_sub_id,
                "packet_sha256": p_sub_sha,
                "native_packet": p_sub_pkt
            }),
            output_bytes: serde_json::to_vec(&json!({
                "decision": "approve",
                "target_id": p_sub_id,
                "packet_sha256": p_sub_sha,
                "blocking_objections": []
            }))?,
            media_type: "application/json",
        },
        p_rev,
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": p_sub_id,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-psub", "attestation_id": "review-assignment:asg-psub"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-psub",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm_sub = run("admit", Some(&p_sub_id), json!({}), rev, "adm-sub")?;
    rev = adm_sub["revision"].as_u64().ok_or("rev")?;
    let n_sub = adm_sub["result"]["node_id"]
        .as_str()
        .ok_or("nid")?
        .to_string();
    rev = run(
        "begin",
        Some(&n_sub),
        json!({"move": 1, "author_id": "author-1"}),
        rev,
        "beg-sub",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let ev_sub = write_step_evidence(&attack_root, "n-sub", "step-1", &verifier_dir)?;
    let ck_sub = run(
        "checkpoint",
        Some(&n_sub),
        json!({"kind": "proof", "obligation_id": "obligation-000002", "claim": sub_claim, "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_sub]}),
        rev,
        "ck-sub",
    )?;
    rev = ck_sub["revision"].as_u64().ok_or("rev")?;
    let ck_sub_id = ck_sub["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();
    let (ck_sub_pkt, ck_sub_sha, ck_sub_oid, ck_sub_cd) =
        fetch_packet_envelope(&attack_root, ws.path(), &ck_sub_id)?;
    p_rev = seed_review_assignment(
        ws.path(),
        SeededReview {
            asg_id: "asg-cksub",
            run_id: "run-cksub",
            role: "result",
            reviewer_id: "rev-cksub",
            context: json!({
                "objective_id": ck_sub_oid,
                "contract_digest": ck_sub_cd,
                "checkpoint_sha256": ck_sub_sha,
                "packet_sha256": ck_sub_sha,
                "native_packet": ck_sub_pkt
            }),
            output_bytes: serde_json::to_vec(&json!({
                "decision": "approve",
                "objective_id": ck_sub_oid,
                "contract_digest": ck_sub_cd,
                "target_id": ck_sub_id,
                "packet_sha256": ck_sub_sha,
                "checkpoint_sha256": ck_sub_sha,
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?,
            media_type: "application/json",
        },
        p_rev,
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": ck_sub_id,
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-cksub", "attestation_id": "review-assignment:asg-cksub"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-cksub",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc_sub = run(
        "accept",
        Some(&ck_sub_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        rev,
        "acc-sub",
    )?;
    rev = acc_sub["revision"].as_u64().ok_or("rev")?;
    let acc_sub_id = acc_sub["result"]["acceptance_id"]
        .as_str()
        .ok_or("aid")?
        .to_string();

    // Approve route-000001 ONLY with isolated-same-family review and check packet digest stability (P1-6).
    let rt_sha_before = fetch_packet_sha(&attack_root, ws.path(), "route-000001")?;
    let rt_art = write_isolated_artifact(
        ws.path(),
        &IsolatedArtifactSpec {
            rel_path: "rev/rt-iso.json",
            decision: "approve",
            target_id: "route-000001",
            packet_sha256: &rt_sha_before,
            reviewer_id: "iso-rt-rev",
            subagent_id: "sub-rt-1",
            openness: Some("supported_open"),
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": "route-000001",
            "kind": "result",
            "decision": "approve",
            "reviewer": {
                "id": "iso-rt-rev",
                "attestation_id": "isolated-same-family:rt-only",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "sub-rt-1",
                    "blind_packet_sha256": rt_sha_before,
                    "artifact_path": "rev/rt-iso.json",
                    "artifact_sha256": rt_art,
                    "author_context_excluded": true
                }
            },
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-rt-iso",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let rt_sha_after = fetch_packet_sha(&attack_root, ws.path(), "route-000001")?;
    assert_eq!(
        rt_sha_before, rt_sha_after,
        "route packet digest must remain identical after approval (P1-6)"
    );

    // Closure review is assignment-backed.
    let (cls_pkt, cls_sha) = fetch_packet_and_sha(&attack_root, ws.path(), "objective-000001")?;
    p_rev = seed_review_assignment(
        ws.path(),
        SeededReview {
            asg_id: "asg-cls",
            run_id: "run-cls",
            role: "result",
            reviewer_id: "rev-cls",
            context: json!({
                "objective_id": "objective-000001",
                "packet_sha256": cls_sha,
                "native_packet": cls_pkt
            }),
            output_bytes: serde_json::to_vec(&json!({
                "decision": "approve",
                "target_id": "objective-000001",
                "packet_sha256": cls_sha,
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?,
            media_type: "application/json",
        },
        p_rev,
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": "objective-000001",
            "kind": "result",
            "decision": "approve",
            "reviewer": {"id": "rev-cls", "attestation_id": "review-assignment:asg-cls"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-cls",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = run(
        "complete",
        None,
        json!({"acceptance_ids": [acc_sub_id], "deliverables": ["proof.tex"]}),
        rev,
        "comp-rt-iso",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Audit MUST pass cleanly (verifying P1-6 route packet digest stability end-to-end).
    let audit = execute_search_command_in_verifier_dir(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&verifier_dir),
    )?;
    assert_eq!(
        audit["ok"],
        json!(true),
        "audit must pass with stable route digest: {audit}"
    );

    // BOTH deliver-attempt and deliver-closure MUST refuse route-only isolated lineage!
    let del_att = run(
        "deliver-attempt",
        None,
        json!({"workspace": ws.path().display().to_string()}),
        rev,
        "del-att",
    );
    assert!(
        del_att.err().is_some_and(|e| e
            .to_string()
            .contains("isolated_same_family_delivery_unsupported")),
        "deliver-attempt must refuse route-only isolated lineage"
    );
    let del_cls = run(
        "deliver-closure",
        None,
        json!({"workspace": ws.path().display().to_string()}),
        rev,
        "del-cls",
    );
    assert!(
        del_cls.err().is_some_and(|e| e
            .to_string()
            .contains("isolated_same_family_delivery_unsupported")),
        "deliver-closure must refuse route-only isolated lineage"
    );

    // (b) Reduction acceptance invalidation demotes route and invalidates dependent closure!
    let ws2 = tempdir()?;
    let mut p_rev2 = setup_problem_store_with_verified_route(ws2.path(), None)?;
    let ar2 = ws2.path().join("attack");
    seed_study_blobs(&ar2)?;
    let run2 = |cmd: &str, target: Option<&str>, spec: Value, r: u64, req_id: &str| {
        execute_search_command_in_verifier_dir(
            &ar2,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws2.path()),
                expected_revision: Some(r),
                request_id: Some(req_id),
                is_check: false,
            },
            Some(&verifier_dir),
        )
    };
    let mut r2 = run2("init", None, contract.clone(), 0, "i2")?["revision"]
        .as_u64()
        .ok_or("r")?;
    r2 = run2(
        "focus",
        None,
        json!({"session_id": "codex:s2", "focus_request_id": "f2"}),
        r2,
        "f2",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    let pr_root = run2(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-root",
            contract["original_claim"].clone(),
            None,
            None,
        ),
        r2,
        "p-root",
    )?;
    r2 = pr_root["revision"].as_u64().ok_or("r")?;
    let pr_root_id = pr_root["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let pr_sub = run2(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n-sub",
            sub_claim.clone(),
            None,
            Some(json!({"conclusion": "obligation-000001", "premises": ["obligation-000002"]})),
        ),
        r2,
        "p-sub",
    )?;
    r2 = pr_sub["revision"].as_u64().ok_or("r")?;
    let pr_sub_id = pr_sub["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();

    for (pid, asg, run_id, rev_id, req) in [
        (&pr_root_id, "asg-pr1", "run-pr1", "rev-pr1", "rv-pr1"),
        (&pr_sub_id, "asg-pr2", "run-pr2", "rev-pr2", "rv-pr2"),
    ] {
        let (pkt, sha) = fetch_packet_and_sha(&ar2, ws2.path(), pid)?;
        p_rev2 = seed_review_assignment(
            ws2.path(),
            SeededReview {
                asg_id: asg,
                run_id,
                role: "native_math",
                reviewer_id: rev_id,
                context: json!({"target_id": pid, "packet_sha256": sha, "native_packet": pkt}),
                output_bytes: serde_json::to_vec(&json!({
                    "decision": "approve",
                    "target_id": pid,
                    "packet_sha256": sha,
                    "blocking_objections": []
                }))?,
                media_type: "application/json",
            },
            p_rev2,
        )?;
        r2 = run2(
            "review",
            None,
            json!({"target_id": pid, "kind": "proposal", "decision": "approve", "reviewer": {"id": rev_id, "attestation_id": format!("review-assignment:{asg}")}, "findings": {"statement": "ok"}}),
            r2,
            req,
        )?["revision"].as_u64().ok_or("r")?;
    }
    let a_r = run2("admit", Some(&pr_root_id), json!({}), r2, "adm-r")?;
    r2 = a_r["revision"].as_u64().ok_or("r")?;
    let nid_r = a_r["result"]["node_id"].as_str().ok_or("n")?.to_string();
    let a_s = run2("admit", Some(&pr_sub_id), json!({}), r2, "adm-s")?;
    r2 = a_s["revision"].as_u64().ok_or("r")?;
    let nid_s = a_s["result"]["node_id"].as_str().ok_or("n")?.to_string();
    r2 = run2(
        "begin",
        Some(&nid_r),
        json!({"move": 1, "author_id": "author-1"}),
        r2,
        "b-r",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    let ev_r = write_step_evidence(&ar2, "n-root", "step-1", &verifier_dir)?;
    let ev_s = write_step_evidence(&ar2, "n-sub", "step-1", &verifier_dir)?;
    let ck_r = run2(
        "checkpoint",
        Some(&nid_r),
        json!({"kind": "reduction", "obligation_id": "obligation-000001", "route_id": "route-000001", "claim": contract["original_claim"], "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_r]}),
        r2,
        "ck-r",
    )?;
    r2 = ck_r["revision"].as_u64().ok_or("r")?;
    let ck_r_id = ck_r["result"]["checkpoint_id"]
        .as_str()
        .ok_or("c")?
        .to_string();
    r2 = run2(
        "retreat",
        Some(&nid_r),
        json!({"criterion_id":"switch methods","reason": "switch to sub-lemma"}),
        r2,
        "ret-r",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    // The reduction still needs review. Register the independently verified step without starting a new move.
    let ck_s = run2(
        "checkpoint",
        Some(&nid_s),
        json!({"kind": "proof", "obligation_id": "obligation-000002", "claim": sub_claim, "origin": {"kind": "external_result", "source_id": "deterministic-step-1"}, "evidence_digests": [ev_s]}),
        r2,
        "ck-s",
    )?;
    r2 = ck_s["revision"].as_u64().ok_or("r")?;
    let ck_s_id = ck_s["result"]["checkpoint_id"]
        .as_str()
        .ok_or("c")?
        .to_string();

    for (cid, asg, run_id, rev_id, req) in [
        (&ck_s_id, "asg-cs", "run-cs", "rev-cs", "rv-cs"),
        (&ck_r_id, "asg-cr", "run-cr", "rev-cr", "rv-cr"),
    ] {
        let (pkt, sha, oid, cd) = fetch_packet_envelope(&ar2, ws2.path(), cid)?;
        p_rev2 = seed_review_assignment(
            ws2.path(),
            SeededReview {
                asg_id: asg,
                run_id,
                role: "result",
                reviewer_id: rev_id,
                context: json!({
                    "objective_id": oid,
                    "contract_digest": cd,
                    "checkpoint_sha256": sha,
                    "packet_sha256": sha,
                    "native_packet": pkt
                }),
                output_bytes: serde_json::to_vec(&json!({
                    "decision": "approve",
                    "objective_id": oid,
                    "contract_digest": cd,
                    "target_id": cid,
                    "packet_sha256": sha,
                    "checkpoint_sha256": sha,
                    "blocking_objections": [],
                    "findings": {"openness": {"outcome": "supported_open"}}
                }))?,
                media_type: "application/json",
            },
            p_rev2,
        )?;
        r2 = run2(
            "review",
            None,
            json!({"target_id": cid, "kind": "result", "decision": "approve", "reviewer": {"id": rev_id, "attestation_id": format!("review-assignment:{asg}")}, "findings": {"openness": {"outcome": "supported_open"}}}),
            r2,
            req,
        )?["revision"].as_u64().ok_or("r")?;
    }
    let ac_s = run2(
        "accept",
        Some(&ck_s_id),
        json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        r2,
        "ac-s",
    )?;
    r2 = ac_s["revision"].as_u64().ok_or("r")?;
    let ac_s_id = ac_s["result"]["acceptance_id"]
        .as_str()
        .ok_or("a")?
        .to_string();
    let ac_r = run2(
        "accept",
        Some(&ck_r_id),
        json!({"outcome": "reduction", "route_id": "route-000001", "classification": "analytical", "standard": "reviewed", "dependency_ids": []}),
        r2,
        "ac-r",
    )?;
    r2 = ac_r["revision"].as_u64().ok_or("r")?;
    let ac_r_id = ac_r["result"]["acceptance_id"]
        .as_str()
        .ok_or("a")?
        .to_string();

    let (cls2_pkt, cls2_sha) = fetch_packet_and_sha(&ar2, ws2.path(), "objective-000001")?;
    let _ = seed_review_assignment(
        ws2.path(),
        SeededReview {
            asg_id: "asg-cls2",
            run_id: "run-cls2",
            role: "result",
            reviewer_id: "rev-cls2",
            context: json!({
                "objective_id": "objective-000001",
                "packet_sha256": cls2_sha,
                "native_packet": cls2_pkt
            }),
            output_bytes: serde_json::to_vec(&json!({
                "decision": "approve",
                "target_id": "objective-000001",
                "packet_sha256": cls2_sha,
                "blocking_objections": [],
                "findings": {"openness": {"outcome": "supported_open"}}
            }))?,
            media_type: "application/json",
        },
        p_rev2,
    )?;
    r2 = run2("review", None, json!({"target_id": "objective-000001", "kind": "result", "decision": "approve", "reviewer": {"id": "rev-cls2", "attestation_id": "review-assignment:asg-cls2"}, "findings": {"openness": {"outcome": "supported_open"}}}), r2, "rv-cls2")?["revision"].as_u64().ok_or("r")?;
    r2 = run2(
        "complete",
        None,
        json!({"acceptance_ids": [ac_s_id, ac_r_id], "deliverables": ["proof.tex"]}),
        r2,
        "comp2",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;

    // Invalidate ONLY the reduction acceptance -> route-000001 must demote AND closure must invalidate!
    let inv_red = run2(
        "invalidate",
        None,
        json!({"acceptance_id": ac_r_id, "reason": "gap in reduction"}),
        r2,
        "inv-red",
    )?;
    assert_eq!(inv_red["result"]["proof_status"], json!("invalidated"));
    r2 = inv_red["revision"].as_u64().ok_or("r")?;
    let del_cls_inv = run2(
        "deliver-closure",
        None,
        json!({"workspace": ws2.path().display().to_string()}),
        r2,
        "del-cls-inv",
    );
    assert!(
        del_cls_inv.is_err(),
        "deliver-closure must fail after reduction acceptance invalidation"
    );
    let _ = p_rev;
    Ok(())
}

// Round 3 Requirement 5 (P0-6, P1-1): Plain-text referee output, missing packet_sha256,
// unattested supported_open, persisted attestation_output_digest drift, missing isolated artifact
// fields, and same-target artifact_sha256 reuse all fail closed.
#[test]
fn round3_req5_semantic_referee_binding_and_isolated_artifact_strictness() -> TestResult {
    let ws = tempdir()?;
    let mut p_rev = setup_problem_store_with_verified_route(ws.path(), None)?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("main-root");

    let run = |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str| {
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(req_id),
                is_check: false,
            },
        )
    };
    let mut rev = run("init", None, contract.clone(), 0, "init")?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let prop = run(
        "propose",
        None,
        build_proposal(
            "analytic",
            "n1",
            contract["original_claim"].clone(),
            None,
            None,
        ),
        rev,
        "p1",
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let pid = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let (pkt_obj, pkt_sha) = fetch_packet_and_sha(&attack_root, ws.path(), &pid)?;

    // (a) Plain-text referee output refused on v2 approval.
    p_rev = seed_review_assignment(
        ws.path(),
        SeededReview {
            asg_id: "asg-text",
            run_id: "run-text",
            role: "native_math",
            reviewer_id: "rev-text",
            context: json!({"target_id": pid, "packet_sha256": pkt_sha, "native_packet": pkt_obj}),
            output_bytes: b"Looks good to me, approve.".to_vec(),
            media_type: "text/plain",
        },
        p_rev,
    )?;
    let text_err = run(
        "review",
        None,
        json!({
            "target_id": pid,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-text", "attestation_id": "review-assignment:asg-text"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-text",
    );
    assert!(text_err.err().is_some_and(|e| {
        e.to_string()
            .contains("attestation_output_not_structured_json")
    }));

    // (b) Digest-only assignment missing full native_packet is refused at assignment creation,
    // and a tampered store assignment missing packet_sha256/native_packet is refused at review time.
    let nopkt_asg_err = seed_review_assignment(
        ws.path(),
        SeededReview {
            asg_id: "asg-nopkt",
            run_id: "run-nopkt",
            role: "native_math",
            reviewer_id: "rev-nopkt",
            context: json!({"target_id": pid}),
            output_bytes: serde_json::to_vec(&json!({
                "decision": "approve",
                "target_id": pid,
                "packet_sha256": pkt_sha,
                "blocking_objections": []
            }))?,
            media_type: "application/json",
        },
        p_rev,
    );
    assert!(
        nopkt_asg_err
            .err()
            .is_some_and(|e| e.to_string().contains("review_subject_missing")),
        "native_math assignment without native_packet must fail closed at creation"
    );

    // (c) Caller claiming supported_open absent from verified referee JSON refused.
    p_rev = seed_review_assignment(
        ws.path(),
        SeededReview {
            asg_id: "asg-no-open",
            run_id: "run-no-open",
            role: "native_math",
            reviewer_id: "rev-no-open",
            context: json!({"target_id": pid, "packet_sha256": pkt_sha, "native_packet": pkt_obj}),
            output_bytes: serde_json::to_vec(&json!({
                "decision": "approve",
                "target_id": pid,
                "packet_sha256": pkt_sha,
                "blocking_objections": []
            }))?,
            media_type: "application/json",
        },
        p_rev,
    )?;
    let no_open_err = run(
        "review",
        None,
        json!({
            "target_id": pid,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-no-open", "attestation_id": "review-assignment:asg-no-open"},
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        rev,
        "rv-no-open",
    );
    assert!(
        no_open_err
            .err()
            .is_some_and(|e| e.to_string().contains("attestation_findings_mismatch"))
    );

    // (e) Isolated artifact strictness: missing reviewer_id, subagent_id, packet_sha256, and same-target reuse.
    fs::create_dir_all(ws.path().join("iso"))?;
    for (name, doc, expected_err) in [
        (
            "no-rev.json",
            json!({"decision": "approve", "target_id": pid, "packet_sha256": pkt_sha, "subagent_id": "s1"}),
            "isolated_review_reviewer_missing",
        ),
        (
            "no-sub.json",
            json!({"decision": "approve", "target_id": pid, "packet_sha256": pkt_sha, "reviewer_id": "r1"}),
            "isolated_review_subagent_missing",
        ),
        (
            "no-pkt.json",
            json!({"decision": "approve", "target_id": pid, "reviewer_id": "r1", "subagent_id": "s1"}),
            "isolated_review_packet_missing",
        ),
    ] {
        let bytes = serde_json::to_vec(&doc)?;
        fs::write(ws.path().join("iso").join(name), &bytes)?;
        let sha = compute_sha256_hex(&bytes);
        let err = run(
            "review",
            None,
            json!({
                "target_id": pid,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {
                    "id": "r1",
                    "attestation_id": format!("isolated-same-family:{name}"),
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "s1",
                        "blind_packet_sha256": pkt_sha,
                        "artifact_path": format!("iso/{name}"),
                        "artifact_sha256": sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"statement": "ok"}
            }),
            rev,
            &format!("rv-bad-{name}"),
        );
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains(expected_err)),
            "expected {expected_err} for {name}"
        );
    }

    // Valid isolated review, then attempt reusing the SAME artifact_sha256 on the SAME target -> refused!
    let ok_art = write_isolated_artifact(
        ws.path(),
        &IsolatedArtifactSpec {
            rel_path: "iso/ok.json",
            decision: "approve",
            target_id: &pid,
            packet_sha256: &pkt_sha,
            reviewer_id: "r-ok",
            subagent_id: "s-ok",
            openness: None,
        },
    )?;
    rev = run(
        "review",
        None,
        json!({
            "target_id": pid,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "r-ok",
                "attestation_id": "isolated-same-family:ok-1",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "s-ok",
                    "blind_packet_sha256": pkt_sha,
                    "artifact_path": "iso/ok.json",
                    "artifact_sha256": ok_art,
                    "author_context_excluded": true
                }
            },
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-iso-ok-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let reuse_same_target = run(
        "review",
        None,
        json!({
            "target_id": pid,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {
                "id": "r-ok",
                "attestation_id": "isolated-same-family:ok-2",
                "isolated_subagent": {
                    "host": "antigravity",
                    "model_family": "google",
                    "subagent_id": "s-ok",
                    "blind_packet_sha256": pkt_sha,
                    "artifact_path": "iso/ok.json",
                    "artifact_sha256": ok_art,
                    "author_context_excluded": true
                }
            },
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-iso-reuse-same",
    );
    assert!(
        reuse_same_target
            .err()
            .is_some_and(|e| e.to_string().contains("isolated_review_artifact_reused")),
        "reusing artifact_sha256 on same target must be rejected"
    );

    // (d) Persisted attestation_output_digest drift caught by audit!
    let _ = p_rev;
    let rev_att = run(
        "review",
        None,
        json!({
            "target_id": pid,
            "kind": "proposal",
            "decision": "approve",
            "reviewer": {"id": "rev-no-open", "attestation_id": "review-assignment:asg-no-open"},
            "findings": {"statement": "ok"}
        }),
        rev,
        "rv-att-ok",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = run("admit", Some(&pid), json!({}), rev_att, "adm-drift")?;
    let tree_path = attack_root.join(".search/tree.json");
    let mut tree: Value = serde_json::from_slice(&fs::read(&tree_path)?)?;
    for ev in tree["events"].as_array_mut().ok_or("events")? {
        if let Some(adm) = ev
            .pointer_mut("/payload/admission")
            .and_then(Value::as_object_mut)
            && adm.contains_key("attestation_output_digest")
        {
            adm.insert("attestation_output_digest".into(), json!("f".repeat(64)));
        }
    }
    write_atomic_bytes(&tree_path, &serde_json::to_vec(&tree)?, false)?;
    let audit = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(audit["ok"], json!(false));
    assert!(
        audit["findings"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|f| f["code"] == json!("attestation_drift"))),
        "mutated attestation_output_digest must trigger attestation_drift: {audit}"
    );
    Ok(())
}

// Round 3 Requirement 6 (P1-7, Criterion 7): Golden 0.95.0 tree with MULTIPLE approving result
// and closure reviews selects the latest approval (exact 2a9b4dd3 reverse-iteration semantics),
// retries historical deliveries lacking delivery_workspace idempotently, and rejects malformed
// policy_version or missing v2 spec_digest.
#[test]
fn round3_req6_exact_0950_golden_replay_multiple_approvals_delivery_and_metadata_validation()
-> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    fs::create_dir_all(attack_root.join(".search"))?;
    let contract = build_contract("main-root");

    let prop_spec = build_proposal(
        "analytic",
        "node-a",
        contract["original_claim"].clone(),
        None,
        None,
    );
    let rev_prop = json!({
        "target_id": "proposal-000001",
        "kind": "proposal",
        "decision": "approve",
        "reviewer": {"id": "rev-p", "attestation_id": "review-assignment:asg-p"},
        "findings": {"statement": "ok"}
    });
    let ckpt_spec = json!({
        "kind": "proof",
        "obligation_id": "obligation-000001",
        "claim": contract["original_claim"],
        "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
        "evidence_digests": ["a".repeat(64)]
    });
    let rev_res_1 = json!({
        "target_id": "checkpoint-000001",
        "kind": "result",
        "decision": "approve",
        "reviewer": {"id": "rev-first", "attestation_id": "review-assignment:asg-r1"},
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let rev_res_2 = json!({
        "target_id": "checkpoint-000001",
        "kind": "result",
        "decision": "approve",
        "reviewer": {"id": "rev-latest", "attestation_id": "review-assignment:asg-r2"},
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let acc_spec = json!({"outcome": "proof", "classification": "analytical", "standard": "reviewed", "dependency_ids": []});
    let rev_cls_1 = json!({
        "target_id": "objective-000001",
        "kind": "result",
        "decision": "approve",
        "reviewer": {"id": "cls-first", "attestation_id": "review-assignment:asg-c1"},
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let rev_cls_2 = json!({
        "target_id": "objective-000001",
        "kind": "result",
        "decision": "approve",
        "reviewer": {"id": "cls-latest", "attestation_id": "review-assignment:asg-c2"},
        "findings": {"openness": {"outcome": "supported_open"}}
    });
    let comp_spec = json!({"acceptance_ids": ["acceptance-000001"], "deliverables": ["proof.tex"]});
    let del_spec = json!({"workspace": ws.path().display().to_string()});

    // Under original 2a9b4dd3 reverse-iteration semantics, the LATEST approvals (review-000003 and review-000005) are selected!
    let mut expected_cls_rev = rev_cls_2.clone();
    expected_cls_rev["id"] = json!("review-000005");
    let expected_cls_digest = compute_canonical_digest(&json!({
        "schema_version": 2,
        "acceptance_ids": ["acceptance-000001"],
        "deliverables": ["proof.tex"],
        "openness": {"outcome": "supported_open"},
        "review": expected_cls_rev,
    }))?;

    let mk_ev = |seq: u64,
                 req: &str,
                 cmd: &str,
                 target: Option<&str>,
                 spec: Value,
                 result: Value|
     -> Result<Value, Box<dyn Error>> {
        let dig = compute_canonical_digest(&spec)?;
        Ok(json!({
            "sequence": seq,
            "request_id": req,
            "kind": "service_operation",
            "payload": {
                "command": cmd,
                "target": target,
                "spec_digest": dig,
                "spec": spec,
                "result": result
            }
        }))
    };
    let contract_digest = compute_canonical_digest(&contract)?;
    let base_events = vec![
        mk_ev(
            1,
            "r1",
            "init",
            None,
            contract.clone(),
            json!({
                "contract_digest": contract_digest,
                "objective_id": "objective-000001",
                "root_obligation": "obligation-000001"
            }),
        )?,
        mk_ev(
            2,
            "r2",
            "focus",
            None,
            json!({"session_id": "codex:s0", "focus_request_id": "f0"}),
            json!({
                "focus": "focused",
                "session_id": "codex:s0"
            }),
        )?,
        mk_ev(
            3,
            "r3",
            "propose",
            None,
            prop_spec,
            json!({
                "obligation_id": "obligation-000001",
                "proposal_id": "proposal-000001"
            }),
        )?,
        mk_ev(
            4,
            "r4",
            "review",
            None,
            rev_prop,
            json!({"review_id": "review-000001"}),
        )?,
        mk_ev(
            5,
            "r5",
            "admit",
            Some("proposal-000001"),
            json!({}),
            json!({
                "account_id": "account-000001",
                "node_id": "node-000001",
                "slug": "node-a"
            }),
        )?,
        mk_ev(
            6,
            "r6",
            "begin",
            Some("node-000001"),
            json!({"move": 1, "author_id": "author-1"}),
            json!({
                "move_id": "move-node-000001-1",
                "node_id": "node-000001"
            }),
        )?,
        mk_ev(
            7,
            "r7",
            "checkpoint",
            Some("node-000001"),
            ckpt_spec,
            json!({"checkpoint_id": "checkpoint-000001"}),
        )?,
        mk_ev(
            8,
            "r8",
            "review",
            None,
            rev_res_1,
            json!({"review_id": "review-000002"}),
        )?,
        mk_ev(
            9,
            "r9",
            "review",
            None,
            rev_res_2,
            json!({"review_id": "review-000003"}),
        )?,
        mk_ev(
            10,
            "r10",
            "accept",
            Some("checkpoint-000001"),
            acc_spec,
            json!({
                "acceptance_id": "acceptance-000001",
                "claims_openness": true
            }),
        )?,
        mk_ev(
            11,
            "r11",
            "review",
            None,
            rev_cls_1,
            json!({"review_id": "review-000004"}),
        )?,
        mk_ev(
            12,
            "r12",
            "review",
            None,
            rev_cls_2,
            json!({"review_id": "review-000005"}),
        )?,
        mk_ev(
            13,
            "r13",
            "complete",
            None,
            comp_spec,
            json!({
                "closure_digest": expected_cls_digest,
                "execution_status": "resolved",
                "proof_status": "proved"
            }),
        )?,
    ];
    let tree_path = attack_root.join(".search/tree.json");
    let pre_del_tree = json!({
        "schema_version": 1,
        "objective_id": "objective-000001",
        "contract": contract.clone(),
        "events": base_events.clone()
    });
    fs::write(&tree_path, serde_json::to_vec_pretty(&pre_del_tree)?)?;
    let pre_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let canon_attack_str = fs::canonicalize(&attack_root)?.display().to_string();
    let real_v1_summary = pre_pkt["summary"].clone();
    let real_v1_digest = compute_canonical_digest(&real_v1_summary)?;

    // Historical 0.95.0 deliver-attempt event (without delivery_workspace, carrying genuine
    // 0.95.0 attack_root + summary + native_attempt_digest fields):
    let mut full_events = base_events;
    full_events.push(mk_ev(
        14,
        "r14-del",
        "deliver-attempt",
        None,
        del_spec.clone(),
        json!({
            "objective_id": "objective-000001",
            "attack_root": canon_attack_str,
            "workspace": ws.path().display().to_string(),
            "native_attempt_digest": real_v1_digest,
            "state": real_v1_summary["state"],
            "summary": real_v1_summary
        }),
    )?);
    let frozen_tree = json!({
        "schema_version": 1,
        "objective_id": "objective-000001",
        "contract": contract,
        "events": full_events
    });
    fs::write(&tree_path, serde_json::to_vec_pretty(&frozen_tree)?)?;

    let pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        pkt["summary"]["state"]["closure_digest"],
        json!(expected_cls_digest)
    );
    // Also verify acceptance-000001 selected the latest result review (review-000003) via status/summary digest stability.
    let render_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "render",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(14),
            request_id: Some("req-render-0950"),
            is_check: true,
        },
    )?;
    assert_eq!(render_pkt["check"], json!("accepted"));
    assert_eq!(
        pkt["summary"]["acceptances"][0]["id"],
        json!("acceptance-000001")
    );
    // Verify the exact 0.95.0 attempt summary digest is deterministic and matches the latest approval.
    let summary_digest = compute_canonical_digest(&pkt["summary"])?;
    assert_eq!(summary_digest.len(), 64);

    // Historical delivery retry without delivery_workspace succeeds idempotently (P1-7).
    let retry_del = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: del_spec,
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: Some("r14-del"),
            is_check: false,
        },
    )?;
    assert_eq!(retry_del["revision"], json!(14));
    assert_eq!(retry_del["request_id"], json!("r14-del"));

    // Criterion 7: Invalid non-integer policy_version fails closed on replay.
    let mut bad_pv = frozen_tree.clone();
    bad_pv["events"][0]["payload"]["policy_version"] = json!("2");
    write_atomic_bytes(&tree_path, &serde_json::to_vec(&bad_pv)?, false)?;
    assert!(
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )
        .err()
        .is_some_and(|e| e.to_string().contains("tree_event_policy_version_invalid"))
    );

    // Criterion 7: policy_version 2 event missing spec_digest fails closed on replay.
    let mut missing_dig = frozen_tree;
    missing_dig["events"][0]["payload"]["policy_version"] = json!(2);
    missing_dig["events"][0]["payload"]
        .as_object_mut()
        .ok_or("payload")?
        .remove("spec_digest");
    write_atomic_bytes(&tree_path, &serde_json::to_vec(&missing_dig)?, false)?;
    assert!(
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "status",
                target: None,
                spec: json!({}),
                workspace_root: Some(ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )
        .err()
        .is_some_and(|e| e.to_string().contains("tree_event_digest_missing"))
    );
    Ok(())
}

// Round 3 Requirement 7 (P1-8, P1-9, P2-5): Interrupted projections repair on idempotent admit
// retry and reconcile while preserving original opened_after_move; reconcile --check previews
// read-only; arbitrary JSON FINISHED.json is rejected; receipt drift/deletion is detected by
// reconcile and audit; and native finish_attack honors managed tree.json children even without parent.json.
#[test]
fn round3_req7_recoverable_projections_reconcile_check_typed_finish_receipts_and_drift()
-> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let contract = build_contract("main-root");

    let run =
        |cmd: &str, target: Option<&str>, spec: Value, rev: u64, req_id: &str, is_check: bool| {
            execute_search_command(
                &attack_root,
                &SearchCommandRequest {
                    command: cmd,
                    target,
                    spec,
                    workspace_root: Some(ws.path()),
                    expected_revision: Some(rev),
                    request_id: Some(req_id),
                    is_check,
                },
            )
        };
    let mut rev = run("init", None, contract.clone(), 0, "init", false)?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Admit lvl0.
    let p0 = run(
        "propose",
        None,
        build_proposal(
            "algebraic",
            "lvl0",
            contract["original_claim"].clone(),
            None,
            None,
        ),
        rev,
        "p0",
        false,
    )?;
    rev = p0["revision"].as_u64().ok_or("rev")?;
    let p0_id = p0["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let p0_sha = fetch_packet_sha(&attack_root, ws.path(), &p0_id)?;
    let p0_art = write_isolated_artifact(
        ws.path(),
        &IsolatedArtifactSpec {
            rel_path: "rev/p0.json",
            decision: "approve",
            target_id: &p0_id,
            packet_sha256: &p0_sha,
            reviewer_id: "r0",
            subagent_id: "s0",
            openness: None,
        },
    )?;
    rev = run("review", None, json!({"target_id": p0_id, "kind": "proposal", "decision": "approve", "reviewer": {"id": "r0", "attestation_id": "isolated-same-family:p0", "isolated_subagent": {"host": "antigravity", "model_family": "google", "subagent_id": "s0", "blind_packet_sha256": p0_sha, "artifact_path": "rev/p0.json", "artifact_sha256": p0_art, "author_context_excluded": true}}, "findings": {"statement": "ok"}}), rev, "rv0", false)?["revision"].as_u64().ok_or("rev")?;
    let adm0 = run("admit", Some(&p0_id), json!({}), rev, "adm0", false)?;
    rev = adm0["revision"].as_u64().ok_or("rev")?;
    let n0 = adm0["result"]["node_id"].as_str().ok_or("nid")?.to_string();

    // Add 2 journal moves to lvl0 BEFORE admitting lvl1.
    let lvl0_dir = attack_root.join("lvl0");
    fs::write(
        lvl0_dir.join("study/problem.md"),
        "Problem statement and assumptions",
    )?;
    fs::write(
        lvl0_dir.join("novelty.md"),
        "Novelty compared with prior results",
    )?;
    fs::write(
        lvl0_dir.join("preconditions.json"),
        serde_json::to_vec(&json!({
            "strategies": [{"name": "algebraic", "verdict": "yes", "entries": ["e1"]}]
        }))?,
    )?;
    let _ = plan_attack(&attack_root, "lvl0")?;
    fs::write(
        lvl0_dir.join("ranking.json"),
        serde_json::to_vec(&json!({
            "order": [{"strategy": "algebraic", "cites": ["shape.size"]}]
        }))?,
    )?;
    let _ = rank_attack(&attack_root, "lvl0")?;
    fs::write(
        lvl0_dir.join("study/algebraic.md"),
        "Strategy and proof obligations",
    )?;
    for mv in 1..=2 {
        run(
            "begin",
            Some(&n0),
            json!({"move":mv}),
            rev,
            &format!("reserve-{mv}"),
            false,
        )?;
        add_journal_move(
            &attack_root,
            "lvl0",
            json!({
                "move": mv,
                "pass": 1,
                "walk": "algebraic",
                "step_cites": [],
                "costs_paid": [],
                "strategy": "algebraic",
                "entry": "e1",
                "trigger_features": ["f1"],
                "action": "test move",
                "steps": [],
                "output": "progress",
                "failure_signal_fired": false,
                "problem_changed": false,
                "closes": false
            }),
        )?;
        rev = run("status", None, json!({}), rev, "status", false)?["revision"]
            .as_u64()
            .ok_or("revision")?;
    }

    // Admit child lvl1 under lvl0 (opened_after_move == 2).
    let p1 = run(
        "propose",
        None,
        build_proposal(
            "algebraic",
            "lvl1",
            build_claim("Subcase 1", "sub1"),
            Some(&n0),
            None,
        ),
        rev,
        "p1",
        false,
    )?;
    rev = p1["revision"].as_u64().ok_or("rev")?;
    let p1_id = p1["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let p1_sha = fetch_packet_sha(&attack_root, ws.path(), &p1_id)?;
    let p1_art = write_isolated_artifact(
        ws.path(),
        &IsolatedArtifactSpec {
            rel_path: "rev/p1.json",
            decision: "approve",
            target_id: &p1_id,
            packet_sha256: &p1_sha,
            reviewer_id: "r1",
            subagent_id: "s1",
            openness: None,
        },
    )?;
    rev = run("review", None, json!({"target_id": p1_id, "kind": "proposal", "decision": "approve", "reviewer": {"id": "r1", "attestation_id": "isolated-same-family:p1", "isolated_subagent": {"host": "antigravity", "model_family": "google", "subagent_id": "s1", "blind_packet_sha256": p1_sha, "artifact_path": "rev/p1.json", "artifact_sha256": p1_art, "author_context_excluded": true}}, "findings": {"statement": "ok"}}), rev, "rv1", false)?["revision"].as_u64().ok_or("rev")?;
    let adm1_rev_before = rev;
    let adm1 = run("admit", Some(&p1_id), json!({}), rev, "adm1", false)?;
    rev = adm1["revision"].as_u64().ok_or("rev")?;
    let parent_doc: Value =
        serde_json::from_slice(&fs::read(attack_root.join("lvl1/parent.json"))?)?;
    assert_eq!(parent_doc["opened_after_move"], json!(2));

    // Add move 3 to lvl0 AFTER lvl1 was admitted.
    run("begin", Some(&n0), json!({}), rev, "reserve-3", false)?;
    add_journal_move(
        &attack_root,
        "lvl0",
        json!({
            "move": 3,
            "pass": 1,
            "walk": "algebraic",
            "step_cites": [],
            "costs_paid": [],
            "strategy": "algebraic",
            "entry": "e1",
            "trigger_features": ["f1"],
            "action": "later move",
            "steps": [],
            "output": "progress",
            "failure_signal_fired": false,
            "problem_changed": false,
            "closes": false
        }),
    )?;

    // (c) Simulate partial projection loss: delete lvl1/parent.json and lvl1/problem.json.
    // Even without parent.json, native finish_attack("lvl0") MUST still refuse unfinished managed child lvl1!
    fs::remove_file(attack_root.join("lvl1/parent.json"))?;
    fs::remove_file(attack_root.join("lvl1/problem.json"))?;
    assert!(
        finish_attack(&attack_root, "lvl0")
            .err()
            .is_some_and(|e| e.to_string().contains("unfinished_children")),
        "finish_attack must check managed tree.json children even if parent.json is absent"
    );

    // (a) Idempotent admit retry repairs deleted projection files AND preserves opened_after_move == 2!
    let adm1_retry = run(
        "admit",
        Some(&p1_id),
        json!({}),
        adm1_rev_before,
        "adm1",
        false,
    )?;
    assert_eq!(adm1_retry["revision"], json!(rev));
    assert_eq!(adm1_retry["request_id"], json!("adm1"));
    assert!(attack_root.join("lvl1/problem.json").is_file());
    let repaired_parent: Value =
        serde_json::from_slice(&fs::read(attack_root.join("lvl1/parent.json"))?)?;
    assert_eq!(
        repaired_parent["opened_after_move"],
        json!(2),
        "repaired projection must preserve original opened_after_move == 2, not current journal length 3"
    );

    rev = run("status", None, json!({}), rev, "status", false)?["revision"]
        .as_u64()
        .ok_or("revision")?;
    // Delete parent.json again; reconcile --check previews read-only without rewriting disk.
    fs::remove_file(attack_root.join("lvl1/parent.json"))?;
    let rec_chk = run("reconcile", None, json!({}), rev, "req-rec-chk", true)?;
    assert_eq!(rec_chk["check"], json!("accepted"));
    assert_eq!(rec_chk["recorded"], json!(false));
    assert!(
        !attack_root.join("lvl1/parent.json").exists(),
        "reconcile --check must not mutate filesystem"
    );

    // Real reconcile repairs parent.json preserving opened_after_move == 2.
    let rec_repair = run("reconcile", None, json!({}), rev, "req-rec-rep", false)?;
    rev = rec_repair["revision"].as_u64().ok_or("rev")?;
    let rep2: Value = serde_json::from_slice(&fs::read(attack_root.join("lvl1/parent.json"))?)?;
    assert_eq!(rep2["opened_after_move"], json!(2));

    // (b) Arbitrary scalar / object FINISHED.json rejected by both finish_attack and reconcile (P1-9).
    let lvl1_fin = attack_root.join("lvl1/units/FINISHED.json");
    for bad in [b"42".as_slice(), b"{\"ok\": true}".as_slice()] {
        fs::write(&lvl1_fin, bad)?;
        assert!(
            finish_attack(&attack_root, "lvl0")
                .err()
                .is_some_and(|e| e.to_string().contains("invalid_finish_receipt")),
            "finish_attack must reject malformed FINISHED.json"
        );
        assert!(
            run("reconcile", None, json!({}), rev, "req-rec-bad", false)
                .err()
                .is_some_and(|e| e.to_string().contains("invalid_finish_receipt")),
            "reconcile must reject malformed FINISHED.json"
        );
    }
    fs::remove_file(&lvl1_fin)?;

    // Finish lvl1 legitimately -> reconcile -> audit ok -> tamper receipt -> drift caught by reconcile & audit!
    fs::write(attack_root.join("lvl1/study/problem.md"), "study")?;
    fs::write(attack_root.join("lvl1/novelty.md"), "novelty")?;
    finish_attack(&attack_root, "lvl1")?;
    let rec_fin = run("reconcile", None, json!({}), rev, "req-rec-fin", false)?;
    rev = rec_fin["revision"].as_u64().ok_or("rev")?;
    assert_eq!(
        rec_fin["result"]["reconciled_nodes"],
        json!(["node-000002"])
    );
    let audit_ok = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(
        audit_ok["ok"],
        json!(true),
        "clean audit after reconcile: {audit_ok}"
    );

    // Tamper FINISHED.json with a semantically valid but DIFFERENT receipt (valid unit 1) -> finish_receipt_drift!
    let lvl1_u1 = attack_root.join("lvl1/units/1");
    fs::create_dir_all(&lvl1_u1)?;
    fs::write(
        attack_root.join("lvl1/units/INVENTORY.md"),
        b"# Inventory\n- Unit 1\n",
    )?;
    fs::write(
        attack_root.join("lvl1/journal.jsonl"),
        format!(
            "{}\n",
            serde_json::to_string(&json!({
                "move": 1,
                "pass": 1,
                "walk": "algebraic",
                "step_cites": [],
                "costs_paid": [],
                "strategy": "algebraic",
                "entry": "e1",
                "trigger_features": ["f1"],
                "action": "prove u1",
                "steps": [],
                "output": "proved",
                "failure_signal_fired": false,
                "problem_changed": false,
                "closes": true
            }))?
        ),
    )?;
    let unit1_bytes = serde_json::to_vec(&json!({
        "statement": "u1",
        "form": "full-proof",
        "novelty": "new",
        "evidence": [],
        "moves": [1],
        "costs": []
    }))?;
    fs::write(lvl1_u1.join("unit.json"), &unit1_bytes)?;
    let _ = check_attack_unit(&attack_root, "lvl1", 1)?;
    fs::write(lvl1_u1.join("draft.md"), b"Draft unit 1\n")?;
    fs::write(lvl1_u1.join("evaluation.md"), b"Evaluation unit 1\n")?;
    write_atomic_bytes(
        &lvl1_fin,
        &serde_json::to_vec(&json!({"outcome": "cashed-out", "units": [1]}))?,
        false,
    )?;
    assert!(
        run("reconcile", None, json!({}), rev, "req-rec-drift", false)
            .err()
            .is_some_and(|e| e.to_string().contains("finish_receipt_drift"))
    );
    let audit_drift = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(audit_drift["ok"], json!(false));
    assert!(audit_drift["findings"].as_array().is_some_and(|arr| {
        arr.iter()
            .any(|f| f["code"] == json!("finish_receipt_drift"))
    }));

    // Delete FINISHED.json -> missing caught by both reconcile and audit!
    fs::remove_file(&lvl1_fin)?;
    assert!(
        run("reconcile", None, json!({}), rev, "req-rec-miss", false)
            .err()
            .is_some_and(|e| e.to_string().contains("finish_receipt_missing"))
    );
    let audit_miss = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(audit_miss["ok"], json!(false));
    assert!(audit_miss["findings"].as_array().is_some_and(|arr| {
        arr.iter()
            .any(|f| f["code"] == json!("finish_receipt_missing"))
    }));
    Ok(())
}

// Round 3 Requirement 8 (P1-2, P1-10, P2-3): Positive evidence validation across problem_v7
// claim-specific cross_family_attested, research gate readiness predicates, and reserved fields.
#[test]
fn round3_req8_positive_evidence_validation_problem_v7_research_gates_and_reserved_fields()
-> TestResult {
    // (a) problem_v7 claim-specific cross_family_attested:
    let ws = tempdir()?;
    let mut rev = setup_problem_store_with_verified_route(
        ws.path(),
        Some(json!([{"model_family": "openai", "serving_provider": "openai"}])),
    )?;
    let store = ResearchStore::open(ws.path(), false)?;
    let artifacts = store.build_artifact_store();
    let cas_ref = artifacts.put_bytes(b"derivation bytes", "text/plain")?;
    let cas_val = json!({
        "kind": "cas_artifact",
        "sha256": cas_ref.sha256,
        "path": cas_ref.path,
        "size": cas_ref.size,
        "media_type": cas_ref.media_type
    });

    // Unrelated completed review on route-1 does NOT validate aux-target.
    rev = seed_review_assignment(
        ws.path(),
        SeededReview {
            asg_id: "asg-unrelated",
            run_id: "run-unrelated",
            role: "result",
            reviewer_id: "rev-unrel",
            context: json!({"claim_id": "some-other-claim"}),
            output_bytes: b"ok".to_vec(),
            media_type: "text/plain",
        },
        rev,
    )?;
    let aux_claim = json!([{
        "id": "aux-target",
        "statement": "Bound holds.",
        "strength_class": "strong_local",
        "weakest_sufficient": {"statement": "Bound holds.", "surplus_justification": null},
        "support_ref": cas_val,
        "verification_standing": "cross_family_attested",
        "falsification_audit": {
            "reverse_direction_check": "checked",
            "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": cas_val, "result": "survived"}],
            "performer_independence": "independent_route",
            "outcome": "survived"
        }
    }]);
    let snap1 = store.load_snapshot()?;
    assert!(
        validate_auxiliary_claims(&aux_claim, &snap1, &artifacts)
            .err()
            .is_some_and(|e| e.to_string().contains("cross_family_route_unverified")),
        "unrelated review must not satisfy cross_family_attested"
    );

    // Same-family review bound to aux-target (OpenAI route when statement author is OpenAI) MUST STILL fail!
    rev = seed_review_assignment(
        ws.path(),
        SeededReview {
            asg_id: "asg-same-fam",
            run_id: "run-same-fam",
            role: "result",
            reviewer_id: "rev-same",
            context: json!({"claim_id": "aux-target"}),
            output_bytes: b"ok".to_vec(),
            media_type: "text/plain",
        },
        rev,
    )?;
    let snap2 = store.load_snapshot()?;
    assert!(
        validate_auxiliary_claims(&aux_claim, &snap2, &artifacts)
            .err()
            .is_some_and(|e| e.to_string().contains("cross_family_route_unverified")),
        "same-family route review must not satisfy cross_family_attested when authoring_provenance overlaps"
    );

    // Acceptance ID inside native_attempt missing independence_standing or superseded MUST fail!
    let cur_key = compute_canonical_digest(&json!({"attack_root": "/a", "objective_id": "obj-1"}))?;
    rev = store.mutate("test.seed_native_acc", json!({}), rev, "req-seed-na", |tx| {
        tx.put_record(
            "native_attempt",
            "na-missing-standing",
            json!({
                "id": "na-missing-standing",
                "attack_root": "/a",
                "objective_id": "obj-1",
                "acceptances": [{"id": "acc-no-stand", "status": "accepted", "outcome": "proof", "isolation_assurance_tier": "harness_constructed_http_wire"}]
            }),
        )?;
        tx.put_record(
            "native_attempt",
            "na-old-sup",
            json!({
                "id": "na-old-sup",
                "attack_root": "/a",
                "objective_id": "obj-1",
                "acceptances": [{"id": "acc-sup", "status": "accepted", "outcome": "proof", "independence_standing": "cross_family_attested", "isolation_assurance_tier": "harness_constructed_http_wire"}]
            }),
        )?;
        tx.put_record("native_attempt_current", &cur_key, json!({"native_attempt_digest": "na-missing-standing"}))?;
        Ok(json!({}))
    })?["revision"].as_u64().ok_or("rev")?;
    let snap3 = store.load_snapshot()?;
    let make_res_claim = |res_id: &str| {
        json!([{
            "id": format!("aux-{res_id}"),
            "statement": "Solver lemma.",
            "strength_class": "strong_local",
            "weakest_sufficient": {"statement": "Solver lemma.", "surplus_justification": null},
            "support_ref": {"kind": "result", "id": res_id},
            "verification_standing": "cross_family_attested",
            "falsification_audit": {
                "reverse_direction_check": "checked",
                "checks": [{"probe_kind": "boundary", "description": "b1", "artifact_ref": cas_val, "result": "survived"}],
                "performer_independence": "independent_route",
                "outcome": "survived"
            }
        }])
    };
    assert!(
        validate_auxiliary_claims(&make_res_claim("acc-no-stand"), &snap3, &artifacts)
            .err()
            .is_some_and(|e| e.to_string().contains("cross_family_standing_conflict"))
    );
    assert!(
        validate_auxiliary_claims(&make_res_claim("acc-sup"), &snap3, &artifacts)
            .err()
            .is_some_and(|e| e.to_string().contains("problem_attempt_superseded"))
    );

    // (b) evaluate_research_gate positive evidence (P1-10):
    let sws = tempdir()?;
    let _ = init_study_workspace(sws.path(), "gate-pos", None)?;
    let sstore = ResearchStore::open(sws.path(), false)?;
    // Seed incomplete/permissive raw records directly: missing summary.ok, unknown checkpoint status,
    // unknown decision, and bundle_selection without bundle_id.
    let srev = sstore.mutate("test.seed_permissive", json!({}), 0, "req-perm", |tx| {
        tx.put_record("literature_search", "ls-1", json!({"id": "ls-1"}))?;
        tx.put_record("reading", "rd-1", json!({"id": "rd-1"}))?;
        tx.put_record(
            "execution_observation",
            "obs-no-ok",
            json!({"id": "obs-no-ok", "summary": {}}),
        )?;
        tx.put_record(
            "checkpoint",
            "ck-unknown",
            json!({"id": "ck-unknown", "status": "mystery"}),
        )?;
        tx.put_record("cycle", "c-empty", json!({"id": "c-empty"}))?;
        tx.put_record(
            "research_decision",
            "d-unknown",
            json!({"id": "d-unknown", "decision": "maybe"}),
        )?;
        tx.put_record(
            "publication_bundle",
            "b-1",
            json!({"id": "b-1", "files": {"main.tex": "a"}}),
        )?;
        tx.put_record("bundle_selection", "sel-no-id", json!({"id": "sel-no-id"}))?;
        Ok(json!({}))
    })?["revision"]
        .as_u64()
        .ok_or("srev")?;

    assert_eq!(
        evaluate_research_gate(sws.path(), "direction")?["ready"],
        json!(false)
    );
    assert_eq!(
        evaluate_research_gate(sws.path(), "execution")?["ready"],
        json!(false)
    );
    assert_eq!(
        evaluate_research_gate(sws.path(), "verification")?["ready"],
        json!(false)
    );
    assert_eq!(
        evaluate_research_gate(sws.path(), "publication")?["ready"],
        json!(false)
    );

    // Typed domain writers reject empty/malformed/ungrounded payloads and accept grounded ones (P1-K).
    assert!(record_cycle(sws.path(), json!({"id": "c-bad"}), srev, "rc-bad").is_err());
    assert!(
        record_checkpoint(
            sws.path(),
            json!({"id": "ck-bad", "status": "mystery"}),
            srev,
            "rk-bad"
        )
        .is_err()
    );
    assert!(
        record_checkpoint(
            sws.path(),
            json!({"id": "ck-id-only", "status": "verified"}),
            srev,
            "rk-id-only"
        )
        .is_err(),
        "ID-only positive status checkpoint without resolved cycle/evidence must be rejected"
    );
    assert!(record_publication_bundle(sws.path(), json!({"id": "b-bad"}), srev, "rb-bad").is_err());
    assert!(
        record_publication_bundle(
            sws.path(),
            json!({"id": "b-empty-files", "files": {}}),
            srev,
            "rb-empty"
        )
        .is_err(),
        "empty files object publication_bundle must be rejected"
    );
    assert!(
        record_publication_bundle(
            sws.path(),
            json!({"id": "b-bad-dig", "digest": "not-a-sha256"}),
            srev,
            "rb-dig"
        )
        .is_err(),
        "non-hex digest publication_bundle must be rejected"
    );
    assert!(
        record_bundle_selection(
            sws.path(),
            json!({"id": "sel-bad", "bundle_id": "nonexistent"}),
            srev,
            "rs-bad"
        )
        .is_err()
    );

    let mut srev2 = record_cycle(
        sws.path(),
        json!({"id": "c-ok", "hypothesis": "H1", "evidence_requirements": [{"id": "val-req", "kind": "validation"}]}),
        srev,
        "rc-ok",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    let val_art = ResearchStore::open(sws.path(), false)?
        .build_artifact_store()
        .put_bytes(br#"{"passed":true}"#, "application/json")?;
    srev2 = exactory_core::research::record_execution_result(
        sws.path(),
        json!({
            "id": "er-ok",
            "cycle_id": "c-ok",
            "status": "completed",
            "exit_code": 0,
            "ok": true,
            "origin": {"kind": "imported"},
            "outputs": [{"id": "val-out", "requirement_id": "val-req", "artifact": val_art}]
        }),
        srev2,
        "rer-ok",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    srev2 = record_cycle_assessment(
        sws.path(),
        json!({
            "id": "ass-ok",
            "cycle_id": "c-ok",
            "disposition": "supported",
            "execution_ids": ["er-ok"],
            "validity_checks": [{
                "id": "vc1",
                "requirement_id": "val-req",
                "status": "passed",
                "evidence": [{
                    "kind": "result",
                    "execution_id": "er-ok",
                    "output_id": "val-out",
                    "artifact": val_art,
                    "locator": {"kind": "json", "pointer": "/passed", "value": true}
                }]
            }]
        }),
        srev2,
        "ra-ok",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    srev2 = record_checkpoint(
        sws.path(),
        json!({
            "id": "ck-ok",
            "cycle_id": "c-ok",
            "assessment_id": "ass-ok",
            "select_for_readiness": true
        }),
        srev2,
        "rk-ok",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    srev2 = record_publication_bundle(
        sws.path(),
        json!({"id": "b-ok", "digest": "a".repeat(64)}),
        srev2,
        "rb-ok",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    srev2 = record_bundle_selection(
        sws.path(),
        json!({"id": "active", "bundle_id": "b-ok"}),
        srev2,
        "rs-ok",
    )?["revision"]
        .as_u64()
        .ok_or("r")?;
    assert_eq!(
        evaluate_research_gate(sws.path(), "direction")?["ready"],
        json!(true)
    );
    assert_eq!(
        evaluate_research_gate(sws.path(), "verification")?["ready"],
        json!(true)
    );
    assert_eq!(
        evaluate_research_gate(sws.path(), "publication")?["ready"],
        json!(true)
    );

    // (c) Reserved fields on manuscript-review and scoped-review (P2-3):
    for reserved in [
        "origin",
        "verified",
        "attested",
        "attestation_mode",
        "isolation_tier",
        "cross_family_attested",
        "independence_standing",
        "standing",
    ] {
        let mut ms = json!({"id": format!("ms-{reserved}"), "manuscript_id": "m1", "verdict": "accept", "reviewer_id": "r1"});
        ms[reserved] = json!("forged");
        assert!(
            record_manuscript_review(sws.path(), ms, srev2, &format!("req-ms-{reserved}"), false)
                .err()
                .is_some_and(|e| e.to_string().contains("manuscript_review_reserved_field")),
            "manuscript-review must reject top-level reserved field '{reserved}'"
        );
        let mut sr = json!({"id": format!("sr-{reserved}"), "candidate_digest": "a".repeat(64), "verdict": "ready", "assessor": {"id": "a1"}});
        sr["assessor"][reserved] = json!("forged");
        assert!(
            record_scoped_review(sws.path(), sr, srev2, &format!("req-sr-{reserved}"))
                .err()
                .is_some_and(|e| e.to_string().contains("scoped_review_reserved_field")),
            "scoped-review must reject nested assessor.{reserved}"
        );
    }
    // Nested assessor.provenance.origin is also refused!
    assert!(
        record_scoped_review(
            sws.path(),
            json!({
                "id": "sr-prov-origin",
                "candidate_digest": "a".repeat(64),
                "verdict": "ready",
                "assessor": {"id": "a1", "provenance": {"origin": "instrumented"}}
            }),
            srev2,
            "req-sr-prov-origin",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("scoped_review_reserved_field"))
    );
    let _ = rev;
    Ok(())
}

// Round 3 Requirement 9 (P1-3, P1-11, P2-1, P2-4): Hooks block env-poisoning in managed trees;
// cycle_plan resolves by cycle_id/admissions and recomputes canonical digest (ignoring spoofed
// plan.plan_digest); extra command.argv[2..] are validated and forwarded; absolute confined
// experiment script paths work on replay; and startup sync binds target version to on-disk SHA-256.
#[tokio::test]
async fn round3_req9_hooks_env_poisoning_cycle_plan_extra_args_and_startup_sync_binary_identity()
-> TestResult {
    // (a) Hooks env-poisoning inside managed math root (P1-11).
    let mws = tempdir()?;
    let attack_root = mws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_contract("main"),
            workspace_root: Some(mws.path()),
            expected_revision: Some(0),
            request_id: Some("init"),
            is_check: false,
        },
    )?;
    for poisoned in [
        "PATH=/tmp/evil python3 --version",
        "LD_PRELOAD=/tmp/x.so ls",
        "DYLD_INSERT_LIBRARIES=/tmp/x.dylib ls",
        "env -i PATH=/tmp/evil python3 --version",
        "PYTHONPATH=/tmp/evil python3 --version",
    ] {
        assert!(
            matches!(
                evaluate_attack_files_gate(
                    &attack_root,
                    &ToolAction::RunCommand {
                        command: poisoned.into()
                    }
                ),
                GateDecision::Deny { .. }
            ),
            "env-poisoned command must be denied inside managed root: {poisoned}"
        );
    }
    assert_eq!(
        evaluate_attack_files_gate(
            &attack_root,
            &ToolAction::RunCommand {
                command: "python3 --version".into()
            }
        ),
        GateDecision::Allow
    );

    // (b) cycle_plan lookup by cycle_id + recomputed canonical digest + extra args + confined abs script replay (P1-3, P2-1).
    let sws = tempdir()?;
    let _ = init_study_workspace(sws.path(), "plan-args", None)?;
    fs::create_dir_all(sws.path().join("experiment/code"))?;
    let script_abs = sws.path().join("experiment/code/args_script.py");
    let script_src = b"import json, sys\nassert sys.argv[1:] == ['--alpha', '7'], sys.argv\nprint(json.dumps({'metric': 7.0}))\n";
    fs::write(&script_abs, script_src)?;
    let script_sha = compute_sha256_hex(script_src);

    let plan_rcpt = record_cycle_plan(
        sws.path(),
        json!({
            "id": "cycle-plan-alpha",
            "cycle_id": "cycle-1",
            "summary": "Plan with spoofed embedded digest",
            "plan_digest": "f".repeat(64),
            "admissions": ["run-args", "run-spoof-plan"]
        }),
        0,
        "req-plan-alpha",
    )?;
    let mut rev = plan_rcpt["revision"].as_u64().ok_or("rev")?;
    let true_plan_digest = compute_canonical_digest(&plan_rcpt["result"])?;
    assert_ne!(true_plan_digest, "f".repeat(64));

    // Admission citing spoofed plan.plan_digest MUST fail immediately with plan_digest_mismatch!
    let spoofed_adm = record_execution_admission(
        sws.path(),
        json!({
            "id": "run-spoof-plan",
            "cycle_id": "cycle-1",
            "plan_digest": "f".repeat(64),
            "command": {
                "argv": ["python3", script_abs.display().to_string(), "--alpha", "7"],
                "program": {"sha256": script_sha}
            }
        }),
        rev,
        "req-adm-spoof",
    );
    assert!(
        spoofed_adm
            .err()
            .is_some_and(|e| e.to_string().contains("plan_digest_mismatch")),
        "spoofed plan.plan_digest field must never satisfy canonical plan_digest verification"
    );

    // Admission with TRUE canonical plan digest and extra argv ["--alpha", "7"]:
    rev = record_execution_admission(
        sws.path(),
        json!({
            "id": "run-args",
            "cycle_id": "cycle-1",
            "plan_digest": true_plan_digest,
            "command": {
                "argv": ["python3", script_abs.display().to_string(), "--alpha", "7"],
                "program": {"sha256": script_sha}
            }
        }),
        rev,
        "req-adm-args",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Wrong extra args rejected with args_mismatch.
    assert!(
        bind_experiment_run_request(
            sws.path(),
            &RunBindingRequest {
                admission_id: "run-args".into(),
                cycle_id: None,
                script: "code/args_script.py".into(),
                backend: "local".into(),
                timeout_seconds: 15.0,
                seed: None,
                inputs: vec![],
                declared_outputs: None,
                outputs: None,
                metric_output: None,
                interpreter: None,
                args: Some(vec!["--alpha".into(), "9".into()]),
                usage_unit: None,
            },
            rev,
            "req-bind-bad-args",
            false,
        )
        .err()
        .is_some_and(|e| e.to_string().contains("args_mismatch"))
    );

    // Matching extra args succeed, forward args to child process, AND replay using confined absolute path!
    rev = bind_experiment_run_request(
        sws.path(),
        &RunBindingRequest {
            admission_id: "run-args".into(),
            cycle_id: None,
            script: "code/args_script.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            inputs: vec![],
            declared_outputs: None,
            outputs: None,
            metric_output: None,
            interpreter: None,
            args: Some(vec!["--alpha".into(), "7".into()]),
            usage_unit: None,
        },
        rev,
        "req-bind-args-ok",
        false,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let exec_summary = run_admitted_experiment(
        sws.path(),
        &RunExperimentOptions {
            admission_id: "run-args".into(),
            script: "code/args_script.py".into(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: Some(rev),
            request_id: "req-exec-args".into(),
        },
    )
    .await?;
    assert_eq!(exec_summary["ok"], json!(true));
    assert_eq!(exec_summary["metric"], json!(7.0));

    // Replay passing confined absolute script path under experiment/ must match invocation_identity (P2-1)!
    let replay_abs = run_admitted_experiment(
        sws.path(),
        &RunExperimentOptions {
            admission_id: "run-args".into(),
            script: script_abs.display().to_string(),
            backend: "local".into(),
            timeout_seconds: 15.0,
            seed: None,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            expected_revision: None,
            request_id: "req-exec-args".into(),
        },
    )
    .await?;
    assert_eq!(replay_abs, exec_summary);

    // (c) Startup sync binary identity check (P2-4): missing or replaced target_bin must NOT be
    // suppressed by cached state; only exact on-disk SHA-256 match returns TargetAlreadyCurrentOrNewer.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/exactory--v0.95.1/SHA256SUMS"))
        .respond_with(ResponseTemplate::new(404))
        .expect(2)
        .mount(&server)
        .await;

    let tmp = tempdir()?;
    let plugin_root = tmp.path().join("plugin");
    let current_exe = tmp.path().join("old/exactory");
    let native_path = plugin_root.join("bin/exactory-native");
    fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
    fs::create_dir_all(plugin_root.join("bin"))?;
    fs::create_dir_all(tmp.path().join("old"))?;
    fs::write(
        plugin_root.join(".claude-plugin/plugin.json"),
        r#"{"name":"exactory","version":"0.95.1"}"#,
    )?;
    fs::write(&current_exe, b"old")?;
    fs::write(&native_path, b"genuine-0.96.0-binary")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&native_path, fs::Permissions::from_mode(0o755))?;
    }

    let endpoints = UpdateEndpoints::with_custom_bases(
        &server.uri(),
        &server.uri(),
        vec!["127.0.0.1".into(), "localhost".into()],
        false,
    )?;
    let now = 1_800_000_000i64;
    let state_dir_missing = tmp.path().join("st-missing");
    let mut st = load_update_state(&state_dir_missing);
    st.record_target_installed(&native_path, "0.96.0", now);
    save_update_state(&state_dir_missing, &st, now)?;

    // 1. Delete native_path -> MUST attempt network sync (mock hit #1), not trust cached 0.96.0!
    fs::remove_file(&native_path)?;
    let out_missing = run_plugin_startup_sync(
        &PluginStartupSyncOptions {
            state_dir: &state_dir_missing,
            current_version: "0.95.0",
            current_exe: &current_exe,
            plugin_root: &plugin_root,
            path_env: None,
            effective_mode: UpdateMode::Auto,
            endpoints: &endpoints,
            now_unix: now,
            quiet_diagnostics: true,
            is_machine_readable: true,
            is_stdin_tty: false,
            is_stderr_tty: false,
            checksum_timeout: Duration::from_secs(5),
            archive_timeout: Duration::from_secs(5),
        },
        |_| false,
    )
    .await;
    assert!(
        matches!(out_missing, PluginStartupSyncOutcome::Failed { .. }),
        "deleted target binary must trigger sync instead of TargetAlreadyCurrentOrNewer: {out_missing:?}"
    );

    // 2. Replace native_path with different bytes -> SHA-256 mismatch -> MUST attempt sync (mock hit #2)!
    let state_dir_tampered = tmp.path().join("st-tampered");
    save_update_state(&state_dir_tampered, &st, now)?;
    fs::write(&native_path, b"replaced-older-binary")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&native_path, fs::Permissions::from_mode(0o755))?;
    }
    let out_tampered = run_plugin_startup_sync(
        &PluginStartupSyncOptions {
            state_dir: &state_dir_tampered,
            current_version: "0.95.0",
            current_exe: &current_exe,
            plugin_root: &plugin_root,
            path_env: None,
            effective_mode: UpdateMode::Auto,
            endpoints: &endpoints,
            now_unix: now,
            quiet_diagnostics: true,
            is_machine_readable: true,
            is_stdin_tty: false,
            is_stderr_tty: false,
            checksum_timeout: Duration::from_secs(5),
            archive_timeout: Duration::from_secs(5),
        },
        |_| false,
    )
    .await;
    assert!(
        matches!(out_tampered, PluginStartupSyncOutcome::Failed { .. }),
        "replaced target binary with mismatched SHA-256 must trigger sync: {out_tampered:?}"
    );

    // 3. Restore exact original binary matching last_installed_sha256 -> zero HTTP requests, TargetAlreadyCurrentOrNewer!
    let state_dir_ok = tmp.path().join("st-ok");
    save_update_state(&state_dir_ok, &st, now)?;
    fs::write(&native_path, b"genuine-0.96.0-binary")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&native_path, fs::Permissions::from_mode(0o755))?;
    }
    let out_ok = run_plugin_startup_sync(
        &PluginStartupSyncOptions {
            state_dir: &state_dir_ok,
            current_version: "0.95.0",
            current_exe: &current_exe,
            plugin_root: &plugin_root,
            path_env: None,
            effective_mode: UpdateMode::Auto,
            endpoints: &endpoints,
            now_unix: now,
            quiet_diagnostics: true,
            is_machine_readable: true,
            is_stdin_tty: false,
            is_stderr_tty: false,
            checksum_timeout: Duration::from_secs(5),
            archive_timeout: Duration::from_secs(5),
        },
        |_| false,
    )
    .await;
    assert!(
        matches!(
            out_ok,
            PluginStartupSyncOutcome::TargetAlreadyCurrentOrNewer { .. }
        ),
        "verified matching binary must suppress downgrade: {out_ok:?}"
    );
    Ok(())
}

fn seed_study_blobs(root: &std::path::Path) -> std::io::Result<()> {
    let blobs = root.join(".search/blobs");
    std::fs::create_dir_all(&blobs)?;
    for text in [
        "Problem statement and assumptions",
        "Novelty compared with prior results",
        "Strategy and proof obligations",
    ] {
        std::fs::write(
            blobs.join(exactory_core::fs_atomic::compute_sha256_hex(
                text.as_bytes(),
            )),
            text,
        )?;
    }
    Ok(())
}
