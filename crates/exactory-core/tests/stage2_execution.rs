use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, ProbeOptions, RunBindingInput, RunExperimentOptions,
    bind_experiment_run, run_admitted_experiment, run_exploratory_probe, serve_colab_once,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::store::{
    ArtifactRef, ResearchStore, compute_canonical_digest, encode_canonical_json,
};
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn runs_admitted_experiment_extracts_metric_and_enforces_cap()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let exp_dir = ws.path().join("experiment");
    std::fs::create_dir_all(&exp_dir)?;
    let script = exp_dir.join("train.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nmkdir -p results\necho '{\"metric\": 0.91}'\necho '{\"metric\": 0.50}' > results/train.json\n",
    )?;
    let _store = ResearchStore::open(ws.path(), true)?;

    let bound = bind_experiment_run(
        ws.path(),
        &RunBindingInput {
            admission_id: "adm-1".into(),
            cycle_id: "cyc-1".into(),
            script: "train.sh".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(42),
            inputs: Vec::new(),
            declared_outputs: Vec::new(),
            metric_output: None,
            interpreter: Some("sh".into()),
        },
        0,
        "bind-1",
    )?;
    let rev = bound["revision"].as_u64().ok_or("no rev")?;

    // Mismatched seed must fail closed.
    assert!(
        run_admitted_experiment(
            ws.path(),
            &RunExperimentOptions {
                script: "train.sh".into(),
                backend: "local".into(),
                timeout_seconds: 30.0,
                seed: Some(99),
                admission_id: "adm-1".into(),
                expected_revision: Some(rev),
                request_id: "run-bad".into(),
                stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            },
        )
        .await
        .is_err()
    );

    let res = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            script: "train.sh".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(42),
            admission_id: "adm-1".into(),
            expected_revision: Some(rev),
            request_id: "run-1".into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    assert_eq!(res["ok"], true);
    assert_eq!(res["metric"], 0.91);
    assert_eq!(res["scientific_validation"], false);

    // Stream cap forces status=partial and ok=false.
    let noisy = exp_dir.join("noisy.sh");
    std::fs::write(&noisy, "#!/bin/sh\nhead -c 2048 /dev/zero | tr '\\0' 'A'\n")?;
    let rev2 = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    let b2 = bind_experiment_run(
        ws.path(),
        &RunBindingInput {
            admission_id: "adm-noisy".into(),
            cycle_id: "cyc-1".into(),
            script: "noisy.sh".into(),
            backend: "local".into(),
            timeout_seconds: 10.0,
            seed: None,
            inputs: Vec::new(),
            declared_outputs: Vec::new(),
            metric_output: None,
            interpreter: Some("sh".into()),
        },
        rev2,
        "bind-2",
    )?;
    let rev3 = b2["revision"].as_u64().ok_or("no rev3")?;
    let noisy_res = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            script: "noisy.sh".into(),
            backend: "local".into(),
            timeout_seconds: 10.0,
            seed: None,
            admission_id: "adm-noisy".into(),
            expected_revision: Some(rev3),
            request_id: "run-noisy".into(),
            stream_limit_bytes: 256,
        },
    )
    .await?;
    assert_eq!(noisy_res["ok"], false);
    assert_eq!(noisy_res["status"], "partial");
    Ok(())
}

#[tokio::test]
async fn runs_probe_with_sealed_unread_outputs_and_serves_colab_job()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let probe_script = ws.path().join("probe.sh");
    std::fs::write(
        &probe_script,
        "#!/bin/sh\necho secret_out > out.txt\necho hi\n",
    )?;

    let rcpt = run_exploratory_probe(
        ws.path(),
        &ProbeOptions {
            id: "p-sealed".into(),
            question: "Check toy value".into(),
            script: probe_script,
            inputs: Vec::new(),
            output_dir: ".".into(),
            timeout_seconds: 15.0,
            observation: "initial probe".into(),
            cycle_id: Some("cyc-1".into()),
            program_path: Some("probe.sh".into()),
            read_outputs: Vec::new(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    let stdout_ref: ArtifactRef = serde_json::from_value(rcpt["result"]["stdout"].clone())?;
    assert!(stdout_ref.path.starts_with("research/sources/sealed/"));
    let artifacts = store.build_artifact_store();
    assert!(artifacts.read_verified(&stdout_ref).is_err());
    artifacts.verify_sealed(&stdout_ref)?;

    // Colab serve schema v2 claim + release + execute handshake.
    let sync = tempdir()?;
    let job_id = "job-test-1";
    let job_dir = sync.path().join("jobs").join(job_id);
    std::fs::create_dir_all(&job_dir)?;
    let script_bytes = b"#!/bin/sh\necho '{\"metric\": 1.25}'\n";
    std::fs::write(job_dir.join("run.sh"), script_bytes)?;
    let config = json!({
        "admission_id": "adm-c1",
        "interpreter": "sh",
        "script": "run.sh",
        "timeout_seconds": 15.0,
        "seed": 7,
        "files": [{"path": "run.sh", "sha256": compute_sha256_hex(script_bytes)}],
        "declared_outputs": []
    });
    let config_sha = compute_canonical_digest(&config)?;
    let job_doc = json!({
        "schema_version": 2,
        "job_id": job_id,
        "admission_id": "adm-c1",
        "config": config,
        "config_sha256": config_sha,
        "node": "run",
        "script": "run.sh"
    });
    let job_sha = compute_canonical_digest(&job_doc)?;
    std::fs::write(job_dir.join("job.json"), encode_canonical_json(&job_doc)?)?;
    std::fs::write(job_dir.join("READY"), &job_sha)?;

    let scan1 = serve_colab_once(sync.path(), DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert_eq!(scan1.claimed, vec![job_id.to_string()]);
    assert!(scan1.executed.is_none());
    assert!(sync.path().join("RUNNER_ALIVE").is_file());

    let processed_raw = std::fs::read_to_string(job_dir.join("PROCESSED"))?;
    let worker: serde_json::Value = serde_json::from_str(&processed_raw)?;
    let nonce = worker["worker_nonce"].as_str().ok_or("no nonce")?;
    let go_doc = json!({
        "admission_id": "adm-c1",
        "job_sha256": job_sha,
        "worker": worker,
    });
    std::fs::write(
        job_dir.join(format!("GO-{nonce}")),
        encode_canonical_json(&go_doc)?,
    )?;

    let scan2 = serve_colab_once(sync.path(), DEFAULT_STREAM_LIMIT_BYTES).await?;
    assert_eq!(scan2.executed.as_deref(), Some(job_id));
    let res_dir = sync.path().join("results").join(job_id);
    assert!(res_dir.join("manifest.json").is_file());
    assert!(res_dir.join("DONE").is_file());
    Ok(())
}
