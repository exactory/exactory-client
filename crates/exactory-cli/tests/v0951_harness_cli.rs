#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn math_search_and_check_lookup_resolve_relative_paths_against_workspace() -> TestResult {
    let ws = tempdir()?;
    let other_cwd = tempdir()?;
    let ws_str = ws.path().to_str().ok_or("utf8 ws")?;

    let contract_path = other_cwd.path().join("contract.json");
    fs::write(
        &contract_path,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "original_claim": {
                "statement": "For all n >= 2, Q(n).",
                "quantifiers": ["forall n >= 2"],
                "assumption_ids": ["A1"],
                "proof_policy": "reviewed",
                "scope": {"kind": "named", "name": "ws_resolution"}
            },
            "assumption_ids": ["A1"],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 24, "max_total_runs": 10, "max_workers": 1}
        }))?,
    )?;

    // Init from an unrelated cwd using --workspace-root W and relative --attack-root attack.
    let init_out = cargo_bin_cmd!("exactory")
        .current_dir(other_cwd.path())
        .args([
            "math",
            "search",
            "--workspace-root",
            ws_str,
            "--attack-root",
            "attack",
            "init",
            "--spec",
            contract_path.to_str().ok_or("utf8 spec")?,
            "--request-id",
            "req-init-ws",
            "--json",
        ])
        .output()?;
    assert!(
        init_out.status.success(),
        "math search init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    assert!(
        ws.path().join("attack/.search/tree.json").is_file(),
        "tree.json should be written under W/attack, not cwd/attack"
    );
    assert!(
        !other_cwd.path().join("attack").exists(),
        "cwd must remain untouched"
    );

    // Record 3 #1 exact reproduction: `exactory-math search --workspace-root W --attack-root attack next --json`.
    let next_out = cargo_bin_cmd!("exactory")
        .current_dir(other_cwd.path())
        .env("EXACTORY_INVOKED_AS", "exactory-math")
        .args([
            "search",
            "--workspace-root",
            ws_str,
            "--attack-root",
            "attack",
            "next",
            "--json",
        ])
        .output()?;
    assert!(
        next_out.status.success(),
        "exactory-math search next failed: {}",
        String::from_utf8_lossy(&next_out.stderr)
    );
    let next_json: Value = serde_json::from_slice(&next_out.stdout)?;
    assert_eq!(next_json["objective_id"], json!("objective-000001"));

    // Global --workspace-root also works on sibling `exactory math status`.
    let st_out = cargo_bin_cmd!("exactory")
        .current_dir(other_cwd.path())
        .args(["math", "--workspace-root", ws_str, "status", "main"])
        .output()?;
    assert!(
        st_out.status.success(),
        "exactory math --workspace-root status failed: {}",
        String::from_utf8_lossy(&st_out.stderr)
    );
    let st_json: Value = serde_json::from_slice(&st_out.stdout)?;
    assert_eq!(st_json["slug"], json!("main"));

    // Sibling: check lookup --workspace W resolves default draft/references.bib under W, not cwd.
    fs::create_dir_all(ws.path().join("draft"))?;
    fs::write(ws.path().join("draft/references.bib"), "")?;
    let lookup_out = cargo_bin_cmd!("exactory")
        .current_dir(other_cwd.path())
        .args(["check", "lookup", "--workspace", ws_str])
        .output()?;
    let lookup_stderr = String::from_utf8_lossy(&lookup_out.stderr);
    assert!(
        !lookup_stderr.contains("No such file") && !lookup_stderr.contains("not found"),
        "check lookup --workspace should find W/draft/references.bib, stderr: {lookup_stderr}"
    );
    assert!(
        ws.path().join(".exactory/citation-check.json").is_file(),
        "check lookup should write report under workspace, stdout: {}",
        String::from_utf8_lossy(&lookup_out.stdout)
    );
    let report_json: Value =
        serde_json::from_slice(&fs::read(ws.path().join(".exactory/citation-check.json"))?)?;
    assert!(report_json.is_object());
    assert!(
        !other_cwd.path().join(".exactory").exists(),
        "cwd must remain untouched by check lookup --workspace"
    );

    // Sibling: problem init --check validates without creating store, and review --check --execute is refused.
    let prob_dir = tempdir()?;
    let prob_init_file = other_cwd.path().join("prob-init.json");
    fs::write(
        &prob_init_file,
        serde_json::to_vec(&json!({
            "slug": "dry-run-prob",
            "area": "math.NT",
            "field": "Number theory",
            "authors": ["author-1"]
        }))?,
    )?;
    cargo_bin_cmd!("exactory")
        .args([
            "problem",
            "init",
            "--dir",
            prob_dir.path().to_str().ok_or("utf8")?,
            "--file",
            prob_init_file.to_str().ok_or("utf8")?,
            "--check",
        ])
        .assert()
        .success();
    assert!(
        !prob_dir.path().join(".exactory/store-v2.json").exists(),
        "problem init --check must not create store-v2.json"
    );
    cargo_bin_cmd!("exactory")
        .args([
            "review",
            "--workspace",
            ws_str,
            "probe",
            "--execute",
            "--check",
        ])
        .assert()
        .failure();
    Ok(())
}

#[test]
fn ai_science_lifecycle_subcommands_check_flags_and_multicall_routing_work() -> TestResult {
    let ws = tempdir()?;
    let ws_str = ws.path().to_str().ok_or("utf8 ws")?;

    // 1. lab init must immediately allow research status/next without separate research init.
    cargo_bin_cmd!("exactory")
        .args(["lab", "init", "--dir", ws_str, "--slug", "ai-sci-test"])
        .assert()
        .success();
    let status_out = cargo_bin_cmd!("exactory")
        .args(["research", "--workspace", ws_str, "status"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status_json: Value = serde_json::from_slice(&status_out)?;
    assert_eq!(status_json["revision"], json!(0));

    // 2. Write payload files for ai-science strategic lifecycle subcommands.
    let payloads = [
        (
            "intent",
            json!({
                "id": "intent-1",
                "full_objective": "Establish sharp subsystem purity bounds.",
                "authors": ["Ryosuke Shiroshita"]
            }),
        ),
        (
            "target",
            json!({
                "target": {
                    "kind": "study",
                    "id": "target-1",
                    "statement": "Characterize Haar purity scaling."
                },
                "reason": "Initial study target."
            }),
        ),
        (
            "grand-challenge",
            json!({
                "id": "gc-1",
                "reason": "Connects finite bounds to asymptotic geometry.",
                "challenges": [{"id": "c1", "statement": "Asymptotic purity law."}]
            }),
        ),
        (
            "standards",
            json!({
                "id": "std-1",
                "profile": "research",
                "scope": "Quantum information theory",
                "field": "Quantum Information"
            }),
        ),
        (
            "strategy",
            json!({
                "id": "strat-1",
                "intent_id": "intent-1",
                "phase": "direction",
                "objective": "Compare exact and asymptotic bounds."
            }),
        ),
        (
            "research-decision",
            json!({
                "id": "dec-1",
                "dossier_id": "strat-1",
                "phase": "direction",
                "action": "commit",
                "reason": "Evidence supports proceeding."
            }),
        ),
        (
            "assess",
            json!({
                "id": "assess-1",
                "cycle_id": "cycle-1",
                "disposition": "accept",
                "findings": ["All parity checks passed."]
            }),
        ),
        (
            "manuscript-prediction",
            json!({
                "id": "pred-1",
                "manuscript_id": "ms-1",
                "predictions": ["Expect clarity questions on Lemma 2."]
            }),
        ),
        (
            "budget",
            json!({
                "id": "budget-1",
                "resources": [{"kind": "compute", "limit": 3600, "unit": "seconds"}],
                "reason": "Approved study compute budget."
            }),
        ),
    ];

    for (idx, (subcmd, payload)) in payloads.iter().enumerate() {
        let fpath = ws.path().join(format!("{subcmd}.json"));
        fs::write(&fpath, serde_json::to_vec(payload)?)?;

        // Every lifecycle command supports --check without mutating revision.
        cargo_bin_cmd!("exactory")
            .args([
                "research",
                "--workspace",
                ws_str,
                subcmd,
                "--file",
                fpath.to_str().ok_or("utf8")?,
                "--check",
            ])
            .assert()
            .success();

        cargo_bin_cmd!("exactory")
            .args([
                "research",
                "--workspace",
                ws_str,
                subcmd,
                "--file",
                fpath.to_str().ok_or("utf8")?,
                "--request-id",
                &format!("req-lc-{idx}"),
            ])
            .assert()
            .success();
    }

    // 3. manuscript-review with isolated same-family subagent standing.
    fs::create_dir_all(ws.path().join("work/reviews"))?;
    let ms_rev_art = ws.path().join("work/reviews/ms-review-1.md");
    let ms_rev_bytes = b"Independent same-family blind review: minor notation fixes needed.\n";
    fs::write(&ms_rev_art, ms_rev_bytes)?;
    let ms_rev_sha = exactory_core::fs_atomic::compute_sha256_hex(ms_rev_bytes);
    let ms_rev_file = ws.path().join("ms-review.json");
    fs::write(
        &ms_rev_file,
        serde_json::to_vec(&json!({
            "id": "ms-rev-1",
            "manuscript_id": "ms-1",
            "verdict": "minor_revision",
            "reviewer_id": "subagent-ms-1",
            "performer_independence": "isolated_same_family",
            "artifact_path": "work/reviews/ms-review-1.md",
            "artifact_sha256": ms_rev_sha,
            "summary": "Sound derivations; tighten Section 3 notation."
        }))?,
    )?;
    let ms_rev_out = cargo_bin_cmd!("exactory")
        .args([
            "research",
            "--workspace",
            ws_str,
            "manuscript-review",
            "--file",
            ms_rev_file.to_str().ok_or("utf8")?,
            "--request-id",
            "req-ms-rev-1",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let ms_rev_json: Value = serde_json::from_slice(&ms_rev_out)?;
    assert_eq!(
        ms_rev_json["result"]["independence_standing"],
        json!("single_family_degraded")
    );

    // 4. artifact --check must validate without writing CAS or advancing revision.
    let note_file = ws.path().join("work/note.txt");
    fs::write(&note_file, b"hello artifact\n")?;
    let rev_before = serde_json::from_slice::<Value>(
        &cargo_bin_cmd!("exactory")
            .args(["research", "--workspace", ws_str, "status"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    cargo_bin_cmd!("exactory")
        .args([
            "research",
            "--workspace",
            ws_str,
            "artifact",
            "--id",
            "note-1",
            "--file",
            note_file.to_str().ok_or("utf8")?,
            "--media-type",
            "text/plain",
            "--check",
        ])
        .assert()
        .success();
    let rev_after = serde_json::from_slice::<Value>(
        &cargo_bin_cmd!("exactory")
            .args(["research", "--workspace", ws_str, "status"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    assert_eq!(rev_before, rev_after);

    // 5. bind-run --check must succeed against real script in experiment/!
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::write(
        ws.path().join("experiment/code/run.py"),
        "print('{\"metric\": 1.0}')\n",
    )?;
    let bind_file = ws.path().join("bind.json");
    fs::write(
        &bind_file,
        serde_json::to_vec(&json!({
            "admission_id": "adm-chk-1",
            "cycle_id": "cyc-1",
            "script": "code/run.py",
            "backend": "local",
            "timeout_seconds": 30,
            "outputs": [{"id": "out-1", "path": "results/run.json", "media_type": "application/json"}]
        }))?,
    )?;
    cargo_bin_cmd!("exactory")
        .args([
            "research",
            "--workspace",
            ws_str,
            "bind-run",
            "--file",
            bind_file.to_str().ok_or("utf8")?,
            "--check",
        ])
        .assert()
        .success();

    // 6. gate-override validates context/ instruction file and preserves ready=false.
    fs::create_dir_all(ws.path().join("context"))?;
    fs::write(
        ws.path().join("context/owner.txt"),
        "Continue past direction gate.\n",
    )?;
    let ov_file = ws.path().join("override.json");
    fs::write(
        &ov_file,
        serde_json::to_vec(&json!({
            "id": "ov-1",
            "gate": "direction",
            "instruction": "context/owner.txt",
            "reason": "Owner authorization recorded."
        }))?,
    )?;
    cargo_bin_cmd!("exactory")
        .args([
            "research",
            "--workspace",
            ws_str,
            "gate-override",
            "--file",
            ov_file.to_str().ok_or("utf8")?,
            "--check",
        ])
        .assert()
        .success();

    // 7. gate-auto-pass must explicitly refuse untrusted stop_id.
    let ap_file = ws.path().join("auto-pass.json");
    fs::write(
        &ap_file,
        serde_json::to_vec(&json!({"stop_id": "stop-fake"}))?,
    )?;
    cargo_bin_cmd!("exactory")
        .args([
            "research",
            "--workspace",
            ws_str,
            "gate-auto-pass",
            "--file",
            ap_file.to_str().ok_or("utf8")?,
            "--request-id",
            "req-ap-1",
        ])
        .assert()
        .failure();

    // 8. Multicall routing: exactory-research problem-citation-metadata --help must route to problem citation-metadata.
    cargo_bin_cmd!("exactory")
        .env("EXACTORY_INVOKED_AS", "exactory-research")
        .args(["problem-citation-metadata", "--help"])
        .assert()
        .success();
    Ok(())
}

#[test]
fn auto_sync_keeps_stderr_clean_for_newer_local_binary_and_non_tty_json_commands() -> TestResult {
    let dir = tempdir()?;
    let xdg_cfg = dir.path().join("cfg");
    let xdg_state = dir.path().join("state");
    let ws = dir.path().join("study");
    fs::create_dir_all(&ws)?;

    // Older plugin manifest (local binary is strictly newer) must NOT trigger sync or stderr noise.
    let older_plugin = dir.path().join("plugin-older");
    fs::create_dir_all(older_plugin.join(".claude-plugin"))?;
    fs::write(
        older_plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"exactory","version":"0.0.1"}"#,
    )?;

    let init_out = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("EXACTORY_PLUGIN_ROOT", &older_plugin)
        .env("EXACTORY_UPDATE_MODE", "ask")
        .args(["research", "init", "--dir", ws.to_str().ok_or("utf8")?])
        .output()?;
    assert!(init_out.status.success());
    assert!(
        init_out.stderr.is_empty(),
        "expected empty stderr when local binary is newer than manifest, got: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let _parsed: Value = serde_json::from_slice(&init_out.stdout)?;

    // Non-TTY Ask mode with newer manifest must keep machine-readable JSON command stderr clean.
    let newer_plugin = dir.path().join("plugin-newer");
    fs::create_dir_all(newer_plugin.join(".claude-plugin"))?;
    fs::write(
        newer_plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"exactory","version":"99.0.0"}"#,
    )?;
    let status_out = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("EXACTORY_PLUGIN_ROOT", &newer_plugin)
        .env("EXACTORY_UPDATE_MODE", "ask")
        .args([
            "research",
            "--workspace",
            ws.to_str().ok_or("utf8")?,
            "status",
        ])
        .output()?;
    assert!(status_out.status.success());
    assert!(
        status_out.stderr.is_empty(),
        "expected empty stderr on non-TTY research status in Ask mode, got: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let _parsed_status: Value = serde_json::from_slice(&status_out.stdout)?;
    Ok(())
}

#[test]
fn sealed_relative_paths_from_subdirectory_fail_closed_across_cli_commands() -> TestResult {
    let dir = tempdir()?;
    let ws = dir.path().join("study");
    let _ = exactory_core::lab::init_study_workspace(&ws, "cli-p16", None)?;
    let store = exactory_core::store::ResearchStore::open(&ws, false)?;
    let sealed_ref = store
        .build_artifact_store()
        .put_sealed(b"sealed probe secret\n", "text/plain")?;

    let sub = ws.join("sub");
    fs::create_dir_all(&sub)?;
    let ok_script = sub.join("ok.py");
    fs::write(&ok_script, b"print('ok')\n")?;
    let rel_sealed = format!("../{}", sealed_ref.path);

    let cases: Vec<(&str, Vec<&str>)> = vec![
        (
            "lab probe --script",
            vec![
                "lab",
                "probe",
                "--workspace",
                "..",
                "--id",
                "prb-sealed-script",
                "--question",
                "q",
                "--script",
                &rel_sealed,
            ],
        ),
        (
            "lab probe --input",
            vec![
                "lab",
                "probe",
                "--workspace",
                "..",
                "--id",
                "prb-sealed-input",
                "--question",
                "q",
                "--script",
                "ok.py",
                "--input",
                &rel_sealed,
            ],
        ),
        (
            "research artifact --check",
            vec![
                "research",
                "--workspace",
                "..",
                "artifact",
                "--id",
                "art-sealed-chk",
                "--file",
                &rel_sealed,
                "--media-type",
                "text/plain",
                "--check",
            ],
        ),
        (
            "research artifact",
            vec![
                "research",
                "--workspace",
                "..",
                "artifact",
                "--id",
                "art-sealed",
                "--file",
                &rel_sealed,
                "--media-type",
                "text/plain",
                "--request-id",
                "req-art-sealed",
            ],
        ),
        (
            "research import-fulltext --check",
            vec![
                "research",
                "--workspace",
                "..",
                "import-fulltext",
                "--identifier",
                "arxiv:2401.00001v1",
                "--file",
                &rel_sealed,
                "--saved-by",
                "test",
                "--obtained-from",
                "local",
                "--obtained-at",
                "2026-12-16T00:00:00Z",
                "--statement",
                "test",
                "--check",
            ],
        ),
        (
            "research import-fulltext",
            vec![
                "research",
                "--workspace",
                "..",
                "import-fulltext",
                "--identifier",
                "arxiv:2401.00001v1",
                "--file",
                &rel_sealed,
                "--saved-by",
                "test",
                "--obtained-from",
                "local",
                "--obtained-at",
                "2026-12-16T00:00:00Z",
                "--statement",
                "test",
                "--request-id",
                "req-ft-sealed",
            ],
        ),
        (
            "research intent --check (sealed JSON mutation payload)",
            vec![
                "research",
                "--workspace",
                "..",
                "intent",
                "--file",
                &rel_sealed,
                "--check",
            ],
        ),
        (
            "research cycle (sealed JSON mutation payload)",
            vec![
                "research",
                "--workspace",
                "..",
                "cycle",
                "--file",
                &rel_sealed,
                "--request-id",
                "req-cycle-sealed",
            ],
        ),
    ];

    for (label, args) in cases {
        let out = cargo_bin_cmd!("exactory")
            .current_dir(&sub)
            .args(&args)
            .output()?;
        assert!(
            !out.status.success(),
            "{label}: expected failure on relative sealed path '{rel_sealed}'"
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("artifact_sealed"),
            "{label}: expected artifact_sealed, got: {combined}"
        );
    }

    // Also test a real .sealed completion-only probe run directory (both stdout and work/secret.json)
    // across research artifact, research import-fulltext, research intent --file, and lab probe --script/--input!
    let probe_run_dir = ws.join("research/probes/probe-r12/run-1-1");
    fs::create_dir_all(probe_run_dir.join("work"))?;
    fs::write(
        probe_run_dir.join(".sealed"),
        b"{\"outputs_unread\":true,\"probe_id\":\"probe-r12\"}\n",
    )?;
    fs::write(
        probe_run_dir.join("stdout"),
        b"{\"id\":\"sealed-stdout\",\"goal\":\"secret\"}\n",
    )?;
    fs::write(
        probe_run_dir.join("work/secret.json"),
        b"{\"id\":\"sealed-work\",\"goal\":\"secret\"}\n",
    )?;
    let probe_script = ws.join("experiment/ok_probe.py");
    fs::create_dir_all(ws.join("experiment"))?;
    fs::write(&probe_script, b"print('ok')\n")?;

    let rel_probe_stdout = "../research/probes/probe-r12/run-1-1/stdout";
    let rel_probe_work = "../research/probes/probe-r12/run-1-1/work/secret.json";
    let probe_cases: Vec<(&str, Vec<&str>)> = vec![
        (
            "research artifact on .sealed probe work file",
            vec![
                "research",
                "--workspace",
                "..",
                "artifact",
                "--id",
                "art-probe-sealed",
                "--file",
                rel_probe_work,
                "--media-type",
                "application/json",
                "--request-id",
                "req-art-probe-sealed",
            ],
        ),
        (
            "research import-fulltext on .sealed probe stdout",
            vec![
                "research",
                "--workspace",
                "..",
                "import-fulltext",
                "--identifier",
                "arxiv:2401.00002v1",
                "--file",
                rel_probe_stdout,
                "--saved-by",
                "test",
                "--obtained-from",
                "local",
                "--obtained-at",
                "2026-12-16T00:00:00Z",
                "--statement",
                "test",
                "--request-id",
                "req-ft-probe-sealed",
            ],
        ),
        (
            "research intent --file on .sealed probe work JSON",
            vec![
                "research",
                "--workspace",
                "..",
                "intent",
                "--file",
                rel_probe_work,
                "--check",
            ],
        ),
        (
            "lab probe --input on .sealed probe work file",
            vec![
                "lab",
                "probe",
                "--workspace",
                "..",
                "--id",
                "probe-refuses-sealed-input",
                "--question",
                "Refuse sealed probe run directory input",
                "--script",
                "../experiment/ok_probe.py",
                "--input",
                rel_probe_work,
                "--timeout",
                "10",
            ],
        ),
        (
            "lab probe --script on .sealed probe stdout",
            vec![
                "lab",
                "probe",
                "--workspace",
                "..",
                "--id",
                "probe-refuses-sealed-script",
                "--question",
                "Refuse sealed probe run directory script",
                "--script",
                rel_probe_stdout,
                "--timeout",
                "10",
            ],
        ),
    ];
    for (label, args) in probe_cases {
        let out = cargo_bin_cmd!("exactory")
            .current_dir(&sub)
            .args(&args)
            .output()?;
        assert!(
            !out.status.success(),
            "{label}: expected failure on .sealed probe run directory path"
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("artifact_sealed"),
            "{label}: expected artifact_sealed, got: {combined}"
        );
    }
    Ok(())
}
