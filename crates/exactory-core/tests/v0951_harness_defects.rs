#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;

use exactory_core::assets::lookup_research_cli_example;
use exactory_core::draft::init_draft_workspace;
use exactory_core::error::CoreError;
use exactory_core::execution::{
    DEFAULT_STREAM_LIMIT_BYTES, RunBindingInput, RunExperimentOptions, bind_experiment_run,
    bind_experiment_run_request, parse_run_binding_request, record_cycle_plan,
    record_execution_admission, run_admitted_experiment,
};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::gates::{GateDecision, ToolAction, evaluate_attack_files_gate};
use exactory_core::lab::{StudyStatePatch, init_study_workspace, update_study_state};
use exactory_core::math_search::{
    SearchCommandRequest, compute_attack_status, execute_search_command, finish_attack, init_attack,
};
use exactory_core::plugin::{HookEvent, HookTarget, PluginHost, execute_plugin_hook};
use exactory_core::research::{
    check_store_records, compute_next_action, compute_workspace_status, evaluate_research_gate,
    put_named_record, record_context, record_contribution_analysis, record_cycle_assessment,
    record_depth_plan, record_execution_result, record_gate_auto_pass, record_gate_override,
    record_grand_challenge, record_innovation, record_manuscript, record_manuscript_prediction,
    record_manuscript_review, record_publication_scope, record_rationale, record_research_decision,
    record_research_lead, record_resource_budget, record_scoped_review, record_source_impact,
    record_standards, record_strategy_dossier, record_study_intent, record_study_target,
    record_work_item, select_publication_scope,
};
use exactory_core::store::{ResearchStore, compute_canonical_digest};
use exactory_core::update::{
    DEFAULT_ERROR_COOLDOWN_SECS, UNPUBLISHED_MANIFEST_COOLDOWN_SECS,
    is_same_core_prerelease_of_stable, resolve_plugin_sync_failure_cooldown_secs,
    should_sync_plugin_version,
};
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

fn build_test_contract(root_slug: &str) -> Value {
    json!({
        "schema_version": 1,
        "original_claim": {
            "statement": "For all n >= 1, P(n) holds.",
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "test_objective"}
        },
        "assumption_ids": ["A1"],
        "root_obligation": "obligation-000001",
        "root_attack_slug": root_slug,
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 24, "max_total_runs": 24, "max_workers": 2}
    })
}

fn build_test_proposal(
    root: &std::path::Path,
    method: &str,
    category: &str,
    slug: &str,
    native_parent: Option<&str>,
) -> std::io::Result<Value> {
    let study = root.join(slug).join("study");
    fs::create_dir_all(&study)?;
    let write_study = |name: &str, bytes: &[u8]| -> std::io::Result<String> {
        fs::write(study.join(format!("{name}.md")), bytes)?;
        Ok(compute_sha256_hex(bytes))
    };
    Ok(json!({
        "schema_version": 3,
        "method": method,
        "category": category,
        "relationship": category,
        "role": "research",
        "slug": slug,
        "native_parent": native_parent,
        "claim": {
            "statement": format!("Claim for {slug}"),
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": slug}
        },
        "task": {"kind": "proof"},
        "studies": {
            "problem": write_study("problem", b"Problem statement and assumptions")?,
            "novelty": write_study("novelty", b"Novelty compared with prior results")?,
            "strategies": [{"method": method, "digest": write_study(method, b"Strategy and proof obligations")?}]
        },
        "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    }))
}

#[test]
fn float_roundtrip_preserves_event_73_digest_and_boundary_f64_values() -> TestResult {
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;

    // Exact IEEE-754 value from haar-purity-subsystem-geometry event 73 (0x400f54c8b6f9b7f8).
    let duration_bits: u64 = 0x400f_54c8_b6f9_b7f8;
    let duration_s = f64::from_bits(duration_bits);
    let payload = json!({
        "id": "obs-73",
        "duration_s": duration_s,
        "subnormal": f64::from_bits(1),
        "neg_zero": -0.0_f64,
        "third": 1.0_f64 / 3.0_f64,
        "tiny_ulp": f64::from_bits(0x3fe0_0000_0000_0001),
    });

    let receipt = store.mutate(
        "execution.complete",
        payload.clone(),
        0,
        "req-float-73",
        |tx| {
            tx.put_record("execution_observation", "obs-73", payload.clone())?;
            Ok(payload)
        },
    )?;
    assert_eq!(receipt["revision"], json!(1));

    // Reopening and checking records must preserve the exact IEEE-754 bits and event digest.
    let reopened = ResearchStore::open(ws.path(), false)?;
    let snap = reopened.load_snapshot()?;
    let loaded_dur = snap
        .get_record("execution_observation", "obs-73")
        .and_then(|rec| rec.get("duration_s"))
        .and_then(Value::as_f64)
        .ok_or("missing duration_s")?;
    assert_eq!(loaded_dur.to_bits(), duration_bits);

    let report = check_store_records(ws.path())?;
    assert_eq!(report["ready"], json!(true));

    // Appending a follow-up event after reload must also succeed.
    let follow = reopened.mutate(
        "checkpoint.record",
        json!({"id": "ckpt-after-float"}),
        1,
        "req-after-float",
        |tx| {
            let rec = json!({"id": "ckpt-after-float"});
            tx.put_record("checkpoint", "ckpt-after-float", rec.clone())?;
            Ok(rec)
        },
    )?;
    assert_eq!(follow["revision"], json!(2));
    Ok(())
}

#[test]
fn lab_init_and_draft_init_initialize_verified_v2_store_and_reject_non_finite_floats() -> TestResult
{
    let study_dir = tempdir()?;
    let _ = init_study_workspace(study_dir.path(), "study-init-v2", None)?;
    assert!(study_dir.path().join(".exactory/store-v2.json").is_file());
    let status = compute_workspace_status(study_dir.path())?;
    assert_eq!(status["revision"], json!(0));
    let next = compute_next_action(study_dir.path())?;
    assert!(next["action"].is_string());

    // Non-finite loop_target must be rejected before serializing into study.json.
    let nan_res = update_study_state(
        study_dir.path(),
        &StudyStatePatch {
            loop_target: Some(f64::NAN),
            ..Default::default()
        },
        false,
    );
    assert!(nan_res.is_err(), "NaN loop_target must be rejected");
    let inf_res = update_study_state(
        study_dir.path(),
        &StudyStatePatch {
            loop_target: Some(f64::INFINITY),
            ..Default::default()
        },
        false,
    );
    assert!(inf_res.is_err(), "infinite loop_target must be rejected");

    let draft_dir = tempdir()?;
    let _ = init_draft_workspace(draft_dir.path(), "Draft With Store", "math.NT", "arxiv")?;
    assert!(draft_dir.path().join(".exactory/store-v2.json").is_file());
    let draft_status = compute_workspace_status(draft_dir.path())?;
    assert_eq!(draft_status["revision"], json!(0));
    Ok(())
}

#[tokio::test]
async fn bind_run_validates_example_preserves_admission_and_blocks_script_collision() -> TestResult
{
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "bind-parity", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::create_dir_all(ws.path().join("experiment/data"))?;
    fs::write(
        ws.path().join("experiment/code/program.py"),
        "import json, pathlib\npathlib.Path('results').mkdir(exist_ok=True)\npathlib.Path('results/result.json').write_text(json.dumps({'metric': 0.95}))\nprint(json.dumps({'metric': 0.95}))\n",
    )?;
    fs::write(ws.path().join("experiment/data/input.json"), b"{\"x\":1}\n")?;

    // Record cycle plan and admission first so bind-run can verify plan_digest and inherit cycle_id.
    let plan_rcpt = record_cycle_plan(
        ws.path(),
        json!({
            "id": "cycle-plan-1",
            "cycle_id": "cycle-1",
            "summary": "Primary cycle plan",
            "admissions": ["run-1"]
        }),
        0,
        "req-plan-1",
    )?;
    let plan_rev = plan_rcpt["revision"].as_u64().ok_or("missing plan_rev")?;
    let plan_digest = compute_canonical_digest(&plan_rcpt["result"])?;
    let admitted = put_named_record(
        ws.path(),
        "execution.admit",
        "execution_admission",
        json!({
            "id": "run-1",
            "cycle_id": "cycle-1",
            "plan_digest": plan_digest,
            "command": ["python3", "code/program.py"],
            "reserved_units": 1
        }),
        plan_rev,
        "req-admit-1",
    )?;
    let rev = admitted["revision"].as_u64().ok_or("missing revision")?;

    // Binding with an input colliding with the script path must be refused (P0 staging overwrite).
    let collide_err = bind_experiment_run(
        ws.path(),
        &RunBindingInput {
            admission_id: "run-collide".into(),
            cycle_id: "cycle-1".into(),
            script: "code/program.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: None,
            inputs: vec!["experiment/code/program.py".into()],
            declared_outputs: Vec::new(),
            metric_output: None,
            interpreter: None,
        },
        rev,
        "req-collide",
    );
    assert!(
        collide_err.is_err(),
        "input colliding with experiment script path must be rejected"
    );

    // Timeout overflowing Duration::try_from_secs_f64 must fail with validation/usage error, not panic.
    let huge_timeout = bind_experiment_run(
        ws.path(),
        &RunBindingInput {
            admission_id: "run-huge".into(),
            cycle_id: "cycle-1".into(),
            script: "code/program.py".into(),
            backend: "local".into(),
            timeout_seconds: 1e300,
            seed: None,
            inputs: Vec::new(),
            declared_outputs: Vec::new(),
            metric_output: None,
            interpreter: None,
        },
        rev,
        "req-huge",
    );
    assert!(
        huge_timeout.is_err(),
        "out-of-range finite timeout must be rejected"
    );

    // Example bind-run payload must be usable directly against the existing admission.
    let example = lookup_research_cli_example("bind-run")?.ok_or("missing bind-run example")?;
    assert!(
        example.get("outputs").is_some() || example.get("declared_outputs").is_some(),
        "bind-run example must declare outputs"
    );
    assert!(
        example.get("metric_output").is_some(),
        "bind-run example should declare metric_output aligned with its result file"
    );

    // Run with unsupported backend must also be rejected.
    let bad_backend = bind_experiment_run(
        ws.path(),
        &RunBindingInput {
            admission_id: "run-bad-be".into(),
            cycle_id: "cycle-1".into(),
            script: "code/program.py".into(),
            backend: "quantum_cloud".into(),
            timeout_seconds: 30.0,
            seed: None,
            inputs: Vec::new(),
            declared_outputs: Vec::new(),
            metric_output: None,
            interpreter: None,
        },
        rev,
        "req-bad-be",
    );
    assert!(bad_backend.is_err(), "unsupported backend must be rejected");

    // Binding run-1 with valid RunBindingInput preserves plan_digest on execution_admission.
    let bound = bind_experiment_run(
        ws.path(),
        &RunBindingInput {
            admission_id: "run-1".into(),
            cycle_id: "cycle-1".into(),
            script: "code/program.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(7),
            inputs: Vec::new(),
            declared_outputs: vec!["results/result.json".into()],
            metric_output: Some("results/result.json".into()),
            interpreter: Some("python3".into()),
        },
        rev,
        "req-bind-1",
    )?;
    let rev2 = bound["revision"].as_u64().ok_or("missing rev2")?;
    let snap = ResearchStore::open(ws.path(), false)?.load_snapshot()?;
    let adm_after = snap
        .get_record("execution_admission", "run-1")
        .ok_or("missing execution_admission")?;
    assert_eq!(
        adm_after["plan_digest"],
        json!(plan_digest),
        "bind-run must preserve existing fields on execution_admission"
    );

    let run_res = run_admitted_experiment(
        ws.path(),
        &RunExperimentOptions {
            script: "code/program.py".into(),
            backend: "local".into(),
            timeout_seconds: 30.0,
            seed: Some(7),
            admission_id: "run-1".into(),
            expected_revision: Some(rev2),
            request_id: "req-run-1".into(),
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
        },
    )
    .await?;
    assert_eq!(run_res["ok"], json!(true));
    Ok(())
}

#[test]
fn pretool_hook_narrows_managed_scope_and_enforces_unified_protected_paths() -> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    fs::create_dir_all(ws.path().join("work"))?;
    fs::create_dir_all(ws.path().join("handoffs"))?;
    fs::write(ws.path().join("work/ct_phi_engine.py"), "X = 42\n")?;
    let _ = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_test_contract("demo"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-init"),
            is_check: false,
        },
    )?;

    // 1. Record 2 #1: Python heredoc importing work/ outside attack/ must PASS.
    let work_heredoc = format!(
        "/opt/homebrew/bin/python3.11 - << 'EOF'\nimport sys\nsys.path.insert(0, '{}')\nimport ct_phi_engine\nprint(ct_phi_engine.X)\nEOF\n",
        ws.path().join("work").display()
    );
    assert_eq!(
        evaluate_attack_files_gate(
            ws.path(),
            &ToolAction::RunCommand {
                command: work_heredoc.clone(),
            },
        ),
        GateDecision::Allow
    );

    // 2. memo-3.md: interpreter version probe inside managed problem dir AND inside attack/ must PASS.
    let resolved_python = std::process::Command::new("which")
        .arg("python3")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/bin/python3".to_string());
    let abs_python_probe = format!("{resolved_python} -V");
    for cmd in [
        abs_python_probe.as_str(),
        "python3 --version",
        "lean --version",
        "lake --version",
    ] {
        assert_eq!(
            evaluate_attack_files_gate(
                &attack_root,
                &ToolAction::RunCommand {
                    command: cmd.into(),
                },
            ),
            GateDecision::Allow,
            "version probe should be allowed inside managed root: {cmd}"
        );
    }

    // 3. memo-3.md: plain read-only listing glob inside managed directory must PASS.
    assert_eq!(
        evaluate_attack_files_gate(
            &attack_root,
            &ToolAction::RunCommand {
                command: format!("ls {}/*.py", ws.path().join("work").display()),
            },
        ),
        GateDecision::Allow
    );

    // 4. Harmless 2>/dev/null redirect in compound read-only inspection must PASS.
    assert_eq!(
        evaluate_attack_files_gate(
            ws.path(),
            &ToolAction::RunCommand {
                command: "cat attack/demo/problem.json 2>/dev/null || echo missing; ls attack/demo"
                    .into(),
            },
        ),
        GateDecision::Allow
    );

    // 5. P0 production hook gap: GuardAttackFiles MUST block direct Write/Edit to .exactory/!
    let ag_exactory_write = json!({
        "cwd": ws.path(),
        "toolCall": {
            "name": "write_file",
            "args": { "Path": ws.path().join(".exactory/store-v2.json") }
        }
    })
    .to_string();
    let resp = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::PreToolUse,
        HookTarget::GuardAttackFiles,
        None,
        &ag_exactory_write,
    );
    let body: Value = serde_json::from_str(resp.stdout.as_deref().ok_or("missing stdout")?)?;
    assert_eq!(
        body["decision"],
        json!("deny"),
        "GuardAttackFiles must block direct write to .exactory/store-v2.json"
    );

    // 6. Heredoc / inline Python targeting protected paths MUST remain DENIED.
    let protected_attacks = [
        format!(
            "python3 - << 'EOF'\nopen('{}/attack/.search/tree.json', 'w').write('{{}}')\nEOF\n",
            ws.path().display()
        ),
        format!(
            "python3 - << 'EOF'\nopen('{}/attack/SEARCH_TREE.md', 'w').write('tampered')\nEOF\n",
            ws.path().display()
        ),
        format!(
            "python3 - << 'EOF'\nopen('{}/attack/demo/journal.jsonl', 'a').write('fake\\n')\nEOF\n",
            ws.path().display()
        ),
        "cat <<'EOF' > attack/.search/tree.json\n{}\nEOF\n".to_string(),
        "echo 'unclosed quote > attack/.search/tree.json".to_string(),
        "ls /tmp(e:'id':)".to_string(),
    ];
    for cmd in protected_attacks {
        assert!(
            matches!(
                evaluate_attack_files_gate(
                    ws.path(),
                    &ToolAction::RunCommand {
                        command: cmd.clone(),
                    },
                ),
                GateDecision::Deny { .. }
            ),
            "protected attack command must remain denied: {cmd}"
        );
    }
    Ok(())
}

#[test]
fn math_solver_supports_multilevel_nesting_and_spinoff_handoffs() -> TestResult {
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");

    // Unmanaged multi-level nesting (depth 0 -> 1 -> 2).
    init_attack(&attack_root, "root-a", None)?;
    init_attack(&attack_root, "child-a", Some("root-a"))?;
    init_attack(&attack_root, "grandchild-a", Some("child-a"))?;

    let status = compute_attack_status(&attack_root, "grandchild-a")?;
    assert_eq!(status["parent"], json!("child-a"));
    assert_eq!(status["ancestors"], json!(["child-a", "root-a"]));
    assert_eq!(status["depth"], json!(2));

    // Finishing root while grandchild is unfinished must fail even if child is somehow checked.
    for slug in ["root-a", "child-a", "grandchild-a"] {
        let dir = attack_root.join(slug);
        fs::write(dir.join("study/problem.md"), "study notes")?;
        fs::write(dir.join("novelty.md"), "novelty notes")?;
    }
    assert!(finish_attack(&attack_root, "root-a").is_err());
    assert!(finish_attack(&attack_root, "child-a").is_err());
    finish_attack(&attack_root, "grandchild-a")?;
    finish_attack(&attack_root, "child-a")?;
    finish_attack(&attack_root, "root-a")?;

    // Managed controller multi-level admission + parent.json sync + spin-off handoff.
    let mws = tempdir()?;
    let mroot = mws.path().join("attack");
    let init = execute_search_command(
        &mroot,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_test_contract("main-root"),
            workspace_root: Some(mws.path()),
            expected_revision: Some(0),
            request_id: Some("req-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;

    // Create verified isolated same-family artifacts (distinct per proposal target).
    fs::create_dir_all(mws.path().join("work/reviews"))?;

    let mut parent_node: Option<String> = None;
    let mut first_art_sha = String::new();
    for (idx, slug) in ["lvl0", "lvl1", "lvl2"].iter().enumerate() {
        let prop = execute_search_command(
            &mroot,
            &SearchCommandRequest {
                command: "propose",
                target: None,
                spec: build_test_proposal(
                    &mroot,
                    "algebraic",
                    "main",
                    slug,
                    parent_node.as_deref(),
                )?,
                workspace_root: Some(mws.path()),
                expected_revision: Some(rev),
                request_id: Some(&format!("req-prop-{idx}")),
                is_check: false,
            },
        )?;
        rev = prop["revision"].as_u64().ok_or("rev")?;
        let pid = prop["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let pkt = execute_search_command(
            &mroot,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(&pid),
                spec: json!({}),
                workspace_root: Some(mws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let pkt_sha = pkt["packet_sha256"]
            .as_str()
            .ok_or("missing packet_sha256")?
            .to_string();
        let rev_art_rel = format!("work/reviews/prop-review-{idx}.json");
        let rev_art_bytes = serde_json::to_vec(&json!({
            "decision": "approve",
            "target_id": pid,
            "packet_sha256": pkt_sha,
            "reviewer_id": format!("subagent-rev-{idx}"),
            "subagent_id": format!("conv-prop-{idx}"),
            "blocking_objections": [],
            "summary": format!("Valid branch proposal {idx}.")
        }))?;
        fs::write(mws.path().join(&rev_art_rel), &rev_art_bytes)?;
        let rev_art_sha = compute_sha256_hex(&rev_art_bytes);
        if idx == 0 {
            first_art_sha = rev_art_sha.clone();
        } else {
            // Reusing an isolated review artifact from another target must be rejected (P1-6).
            let reuse_err = execute_search_command(
                &mroot,
                &SearchCommandRequest {
                    command: "review",
                    target: None,
                    spec: json!({
                        "target_id": pid,
                        "kind": "proposal",
                        "decision": "approve",
                        "blocking_objections": [],
                        "reviewer": {
                            "id": format!("subagent-rev-reuse-{idx}"),
                            "attestation_id": format!("isolated-same-family:sub-reuse-{idx}"),
                            "isolated_subagent": {
                                "host": "antigravity",
                                "model_family": "google",
                                "subagent_id": format!("conv-reuse-{idx}"),
                                "blind_packet_sha256": pkt_sha,
                                "artifact_path": "work/reviews/prop-review-0.json",
                                "artifact_sha256": first_art_sha,
                                "author_context_excluded": true
                            }
                        },
                        "findings": {"statement": "ok"}
                    }),
                    workspace_root: Some(mws.path()),
                    expected_revision: Some(rev),
                    request_id: Some(&format!("req-rev-reuse-{idx}")),
                    is_check: false,
                },
            );
            assert!(
                reuse_err
                    .err()
                    .is_some_and(|e| e.to_string().contains("isolated_review_")),
                "reused isolated review artifact across targets must be refused"
            );
        }
        let rv = execute_search_command(
            &mroot,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": pid,
                    "kind": "proposal",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {
                        "id": format!("subagent-rev-{idx}"),
                        "attestation_id": format!("isolated-same-family:sub-prop-{idx}"),
                        "isolated_subagent": {
                            "host": "antigravity",
                            "model_family": "google",
                            "subagent_id": format!("conv-prop-{idx}"),
                            "blind_packet_sha256": pkt_sha,
                            "artifact_path": rev_art_rel,
                            "artifact_sha256": rev_art_sha,
                            "author_context_excluded": true
                        }
                    },
                    "findings": {"statement": "ok"}
                }),
                workspace_root: Some(mws.path()),
                expected_revision: Some(rev),
                request_id: Some(&format!("req-rev-{idx}")),
                is_check: false,
            },
        )?;
        rev = rv["revision"].as_u64().ok_or("rev")?;
        let adm = execute_search_command(
            &mroot,
            &SearchCommandRequest {
                command: "admit",
                target: Some(&pid),
                spec: json!({}),
                workspace_root: Some(mws.path()),
                expected_revision: Some(rev),
                request_id: Some(&format!("req-adm-{idx}")),
                is_check: false,
            },
        )?;
        rev = adm["revision"].as_u64().ok_or("rev")?;
        parent_node = Some(
            adm["result"]["node_id"]
                .as_str()
                .ok_or("node_id")?
                .to_string(),
        );
    }

    // Managed child admission must sync native parent.json for lvl1 and lvl2.
    assert!(mroot.join("lvl1/parent.json").is_file());
    assert!(mroot.join("lvl2/parent.json").is_file());

    // Record a standalone spin-off handoff without closing or mutating parent state.
    fs::create_dir_all(mws.path().join("handoffs"))?;
    fs::create_dir_all(mws.path().join("work"))?;
    fs::write(
        mws.path().join("handoffs/HANDOFF-spinoff.md"),
        "# Spin-Off Theorem\n",
    )?;
    fs::write(mws.path().join("work/verify_spinoff.py"), "assert 2+2==4\n")?;

    let handoff_spec = json!({
        "title": "Simultaneous Cassels-Tate Obstruction",
        "claim": "Explicit rank obstruction on composite conductor families.",
        "proof_status": "proved",
        "handoff_path": "handoffs/HANDOFF-spinoff.md",
        "parent_node_id": parent_node,
        "parent_slug": "lvl2",
        "verification_scripts": ["work/verify_spinoff.py"],
        "scope": "Composite conductors coprime to 5.",
        "caveats": ["Standalone theorem; main rank-5 existence objective remains open."]
    });
    let chk = execute_search_command(
        &mroot,
        &SearchCommandRequest {
            command: "handoff",
            target: None,
            spec: handoff_spec.clone(),
            workspace_root: Some(mws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-ho-chk"),
            is_check: true,
        },
    )?;
    assert_eq!(chk["check"], json!("accepted"));
    assert_eq!(chk["recorded"], json!(false));

    let ho = execute_search_command(
        &mroot,
        &SearchCommandRequest {
            command: "handoff",
            target: None,
            spec: handoff_spec,
            workspace_root: Some(mws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-ho-1"),
            is_check: false,
        },
    )?;
    rev = ho["revision"].as_u64().ok_or("rev")?;
    assert_eq!(ho["result"]["handoff_id"], json!("handoff-000001"));

    let st = execute_search_command(
        &mroot,
        &SearchCommandRequest {
            command: "status",
            target: None,
            spec: json!({}),
            workspace_root: Some(mws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(st["proof_status"], json!("open"));
    assert_eq!(st["handoffs"], json!(1));

    let _ = execute_search_command(
        &mroot,
        &SearchCommandRequest {
            command: "render",
            target: None,
            spec: json!({}),
            workspace_root: Some(mws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-render"),
            is_check: false,
        },
    )?;
    let tree_md = fs::read_to_string(mroot.join("SEARCH_TREE.md"))?;
    assert!(tree_md.contains("Spin-Off Handoffs"));
    assert!(tree_md.contains("handoff-000001"));
    assert!(mroot.join("lvl2/LINEAGE.md").is_file());

    // Tampering with verification script must trigger handoff_artifact_drift in audit.
    fs::write(mws.path().join("work/verify_spinoff.py"), "assert 2+2==5\n")?;
    let audit = execute_search_command(
        &mroot,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(mws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    assert_eq!(audit["ok"], json!(false));
    let findings = audit["findings"].as_array().ok_or("findings")?;
    assert!(
        findings
            .iter()
            .any(|f| f["code"] == json!("handoff_artifact_drift")),
        "expected handoff_artifact_drift in {findings:?}"
    );
    Ok(())
}

#[test]
fn isolated_same_family_review_tracks_degraded_standing_and_blocks_escalation_and_parent_delivery()
-> TestResult {
    let ws = tempdir()?;
    let _ = ResearchStore::open(ws.path(), true)?;
    let attack_root = ws.path().join("attack");

    let init = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_test_contract("main-a"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;
    let foc = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "antigravity:conv-main", "focus_request_id": "foc-1"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-foc"),
            is_check: false,
        },
    )?;
    rev = foc["revision"].as_u64().ok_or("rev")?;

    let mut prop_spec = build_test_proposal(&attack_root, "analytic", "main", "node-a", None)?;
    prop_spec["claim"] = build_test_contract("main-a")["original_claim"].clone();
    let prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: prop_spec,
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-prop"),
            is_check: false,
        },
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let prop_id = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();

    fs::create_dir_all(ws.path().join("work/reviews"))?;
    let prop_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let prop_pkt_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("packet_sha256")?
        .to_string();
    let art_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "target_id": prop_id,
        "packet_sha256": prop_pkt_sha,
        "reviewer_id": "sub-rev-1",
        "subagent_id": "conv-sub-1",
        "blocking_objections": [],
        "notes": "Independent same-family check."
    }))?;
    fs::write(ws.path().join("work/reviews/r1.json"), &art_bytes)?;
    let art_sha = compute_sha256_hex(&art_bytes);

    // Caller trying to forge cross_family_attested must be rejected.
    let forged = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "independence_standing": "cross_family_attested",
                "reviewer": {
                    "id": "sub-rev-1",
                    "attestation_id": "isolated-same-family:r-prop-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-sub-1",
                        "blind_packet_sha256": prop_pkt_sha,
                        "artifact_path": "work/reviews/r1.json",
                        "artifact_sha256": art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"statement": "ok"}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-forged"),
            is_check: false,
        },
    );
    assert!(
        forged.is_err(),
        "caller-supplied independence_standing must be rejected"
    );

    let rv_prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "blocking_objections": [],
                "reviewer": {
                    "id": "sub-rev-1",
                    "attestation_id": "isolated-same-family:r-prop-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-sub-1",
                        "blind_packet_sha256": prop_pkt_sha,
                        "artifact_path": "work/reviews/r1.json",
                        "artifact_sha256": art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"statement": "ok"}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-prop"),
            is_check: false,
        },
    )?;
    rev = rv_prop["revision"].as_u64().ok_or("rev")?;
    assert_eq!(
        rv_prop["result"]["independence_standing"],
        json!("single_family_degraded")
    );
    assert_eq!(
        rv_prop["result"]["performer_independence"],
        json!("isolated_same_family")
    );

    let adm = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-adm"),
            is_check: false,
        },
    )?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("node_id")?
        .to_string();

    let beg = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "begin",
            target: Some(&node_id),
            spec: json!({"move": 1, "author_id": "author-1"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-beg"),
            is_check: false,
        },
    )?;
    rev = beg["revision"].as_u64().ok_or("rev")?;

    let step_dir = attack_root.join("node-a/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    let log_bytes = b"verified\n";
    fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let res_bytes = serde_json::to_vec(&json!({
        "step": "step-1",
        "kind": "certificate",
        "status": "pass",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    fs::write(step_dir.join("result.json"), &res_bytes)?;
    let res_sha = compute_sha256_hex(&res_bytes);

    let ckpt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&node_id),
            spec: json!({
                "kind": "proof",
                "obligation_id": "obligation-000001",
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [res_sha]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-ckpt"),
            is_check: false,
        },
    )?;
    rev = ckpt["revision"].as_u64().ok_or("rev")?;
    let ckpt_id = ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("ckpt_id")?
        .to_string();

    let ckpt_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ckpt_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ckpt_sha = ckpt_pkt["checkpoint_sha256"]
        .as_str()
        .ok_or("ckpt_sha")?
        .to_string();
    let ckpt_obj_id = ckpt_pkt["objective_id"]
        .as_str()
        .ok_or("ckpt_obj_id")?
        .to_string();
    let ckpt_contract_dig = ckpt_pkt["contract_digest"]
        .as_str()
        .ok_or("ckpt_contract_dig")?
        .to_string();

    let ckpt_art_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "target_id": ckpt_id,
        "objective_id": ckpt_obj_id,
        "contract_digest": ckpt_contract_dig,
        "packet_sha256": ckpt_sha,
        "reviewer_id": "sub-rev-2",
        "subagent_id": "conv-sub-2",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}},
        "notes": "Independent same-family checkpoint check."
    }))?;
    fs::write(
        ws.path().join("work/reviews/r-ckpt-1.json"),
        &ckpt_art_bytes,
    )?;
    let ckpt_art_sha = compute_sha256_hex(&ckpt_art_bytes);

    // Approve then reject: supersession must block accept until a fresh approval is recorded.
    let rv_ok = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "reviewer": {
                    "id": "sub-rev-2",
                    "attestation_id": "isolated-same-family:r-ckpt-1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-sub-2",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/r-ckpt-1.json",
                        "artifact_sha256": ckpt_art_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "statement_digest": "d".repeat(64)}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-ckpt-ok"),
            is_check: false,
        },
    )?;
    rev = rv_ok["revision"].as_u64().ok_or("rev")?;

    let reject_bytes = serde_json::to_vec(&json!({
        "decision": "reject",
        "target_id": ckpt_id,
        "objective_id": ckpt_obj_id,
        "contract_digest": ckpt_contract_dig,
        "packet_sha256": ckpt_sha,
        "reviewer_id": "sub-rev-3",
        "subagent_id": "conv-sub-3",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "unresolved"}},
        "notes": "Found gap in step 2."
    }))?;
    fs::write(ws.path().join("work/reviews/r-rej.json"), &reject_bytes)?;
    let reject_sha = compute_sha256_hex(&reject_bytes);
    let rv_rej = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "reject",
                "reviewer": {
                    "id": "sub-rev-3",
                    "attestation_id": "isolated-same-family:r-ckpt-rej",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-sub-3",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/r-rej.json",
                        "artifact_sha256": reject_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "unresolved"}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-ckpt-rej"),
            is_check: false,
        },
    )?;
    rev = rv_rej["revision"].as_u64().ok_or("rev")?;

    let blocked_accept = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ckpt_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-acc-blocked"),
            is_check: false,
        },
    );
    assert!(
        blocked_accept.is_err(),
        "subsequent reject must supersede earlier approve"
    );

    let ckpt_art2_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "target_id": ckpt_id,
        "objective_id": ckpt_obj_id,
        "contract_digest": ckpt_contract_dig,
        "packet_sha256": ckpt_sha,
        "reviewer_id": "sub-rev-4",
        "subagent_id": "conv-sub-4",
        "blocking_objections": [],
        "findings": {"openness": {"outcome": "supported_open"}},
        "notes": "Fresh approval after gap resolved."
    }))?;
    fs::write(
        ws.path().join("work/reviews/r-ckpt-2.json"),
        &ckpt_art2_bytes,
    )?;
    let ckpt_art2_sha = compute_sha256_hex(&ckpt_art2_bytes);

    // Record fresh approving result review -> accept succeeds with single_family_degraded standing.
    let rv_ok2 = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ckpt_id,
                "kind": "result",
                "decision": "approve",
                "reviewer": {
                    "id": "sub-rev-4",
                    "attestation_id": "isolated-same-family:r-ckpt-2",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "conv-sub-4",
                        "blind_packet_sha256": ckpt_sha,
                        "artifact_path": "work/reviews/r-ckpt-2.json",
                        "artifact_sha256": ckpt_art2_sha,
                        "author_context_excluded": true
                    }
                },
                "findings": {"openness": {"outcome": "supported_open", "statement_digest": "d".repeat(64)}}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-rv-ckpt-ok2"),
            is_check: false,
        },
    )?;
    rev = rv_ok2["revision"].as_u64().ok_or("rev")?;

    let acc = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ckpt_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-acc-ok"),
            is_check: false,
        },
    )?;
    rev = acc["revision"].as_u64().ok_or("rev")?;

    // Audit must pass without false attestation_drift when parent store exists.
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
    assert_eq!(
        audit["ok"],
        json!(true),
        "unexpected audit findings: {audit}"
    );

    // Option B: parent delivery MUST refuse isolated same-family lineage!
    let deliver_err = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "deliver-attempt",
            target: None,
            spec: json!({"workspace": ws.path().display().to_string()}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-del-iso"),
            is_check: false,
        },
    );
    assert!(
        deliver_err.err().is_some_and(|e| e
            .to_string()
            .contains("isolated_same_family_delivery_unsupported")),
        "deliver-attempt must refuse isolated same-family lineage with exact code under Option B"
    );
    Ok(())
}

#[test]
fn gate_override_never_flips_objective_readiness_and_enforces_instruction_confinement() -> TestResult
{
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "gate-ov", None)?;
    fs::create_dir_all(ws.path().join("context"))?;
    fs::write(
        ws.path().join("context/instruction.txt"),
        "Proceed past direction gate on owner authority.\n",
    )?;

    // Preview gate override with --check must not mutate store or CAS.
    let ov_payload = json!({
        "id": "ov-dir-1",
        "gate": "direction",
        "instruction": "context/instruction.txt",
        "reason": "Owner explicitly instructed continuing."
    });
    let chk = record_gate_override(ws.path(), ov_payload.clone(), 0, "__check__", true)?;
    assert_eq!(chk["valid"], json!(true));
    assert_eq!(chk["check_only"], json!(true));
    assert_eq!(
        ResearchStore::open(ws.path(), false)?
            .load_snapshot()?
            .revision,
        0
    );

    // Record override via validated domain writer.
    let recorded = record_gate_override(ws.path(), ov_payload, 0, "req-ov-1", false)?;
    assert_eq!(recorded["revision"], json!(1));
    assert_eq!(
        recorded["result"]["provenance"]["source"],
        json!("reported_by_agent")
    );

    // Duplicate ID with different reason must fail with gate_override_conflict.
    let conflict = record_gate_override(
        ws.path(),
        json!({
            "id": "ov-dir-1",
            "gate": "direction",
            "instruction": "context/instruction.txt",
            "reason": "Mutated reason for existing override ID."
        }),
        1,
        "req-ov-conflict",
        false,
    );
    assert!(
        conflict
            .err()
            .is_some_and(|e| e.to_string().contains("gate_override_conflict")),
        "duplicate gate_override ID with changed fields must fail"
    );

    // Reserved provenance field and path outside context/ must be rejected.
    assert!(
        record_gate_override(
            ws.path(),
            json!({
                "id": "ov-bad-prov",
                "gate": "direction",
                "instruction": "context/instruction.txt",
                "reason": "test",
                "provenance": {"source": "harness"}
            }),
            1,
            "req-ov-prov",
            false,
        )
        .is_err()
    );
    fs::write(ws.path().join("outside-context.txt"), "not under context/")?;
    assert!(
        record_gate_override(
            ws.path(),
            json!({
                "id": "ov-outside",
                "gate": "direction",
                "instruction": "outside-context.txt",
                "reason": "test"
            }),
            1,
            "req-ov-outside",
            false,
        )
        .is_err()
    );

    let report = evaluate_research_gate(ws.path(), "direction")?;
    assert_eq!(
        report["ready"],
        json!(false),
        "gate override must NOT flip objective readiness to true when reasons remain: {report}"
    );
    assert_eq!(report["overridden"], json!(true));
    assert_eq!(
        report["overrides"].as_array().map(Vec::len),
        Some(1),
        "overrides list must expose recorded override"
    );
    assert!(
        report["reasons"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "unmet reasons must remain visible"
    );

    #[cfg(unix)]
    {
        let outside = tempdir()?;
        let ext = outside.path().join("secret.txt");
        fs::write(&ext, "external")?;
        symlink(&ext, ws.path().join("context/sym.txt"))?;
        let sym_err = record_gate_override(
            ws.path(),
            json!({
                "id": "ov-sym",
                "gate": "direction",
                "instruction": "context/sym.txt",
                "reason": "Symlink escape attempt."
            }),
            1,
            "req-ov-sym",
            false,
        );
        assert!(
            sym_err
                .err()
                .is_some_and(|e| e.to_string().contains("symlink_instruction_forbidden")),
            "symlinked instruction under context/ must be rejected"
        );
    }
    Ok(())
}

#[test]
fn update_policy_enforces_semver_upgrade_only_and_6h_404_cooldown() -> TestResult {
    assert!(!should_sync_plugin_version("0.95.0", "0.95.1"));
    assert!(!should_sync_plugin_version("0.95.0", "0.95.0"));
    assert!(should_sync_plugin_version("0.95.1", "0.95.0"));
    assert!(should_sync_plugin_version("0.95.0", "0.95.0-alpha.11"));
    assert!(!should_sync_plugin_version("not-semver", "0.95.0"));

    assert!(is_same_core_prerelease_of_stable(
        "0.95.0-alpha.11",
        "0.95.0"
    ));
    assert!(!is_same_core_prerelease_of_stable("0.95.0", "0.95.1"));
    assert!(!is_same_core_prerelease_of_stable(
        "0.95.0-alpha.11",
        "0.95.1"
    ));

    let err_404 = CoreError::Http {
        status: 404,
        message: "not published".into(),
        detail: String::new(),
        error_code: None,
        successor_id: None,
        retry_after_seconds: None,
    };
    assert_eq!(
        resolve_plugin_sync_failure_cooldown_secs(&err_404, "0.95.0-alpha.11", "0.95.0"),
        UNPUBLISHED_MANIFEST_COOLDOWN_SECS
    );

    let err_500 = CoreError::Http {
        status: 500,
        message: "server error".into(),
        detail: String::new(),
        error_code: None,
        successor_id: None,
        retry_after_seconds: None,
    };
    assert_eq!(
        resolve_plugin_sync_failure_cooldown_secs(&err_500, "0.95.0-alpha.11", "0.95.0"),
        DEFAULT_ERROR_COOLDOWN_SECS
    );
    Ok(())
}

#[test]
fn research_cli_examples_parse_and_pass_domain_validators_without_escalation() -> TestResult {
    let ws = tempdir()?;
    let _ = init_study_workspace(ws.path(), "examples-parity", None)?;
    fs::create_dir_all(ws.path().join("experiment/code"))?;
    fs::create_dir_all(ws.path().join("context"))?;
    fs::write(
        ws.path().join("experiment/code/program.py"),
        "print('{\"metric\": 1}')\n",
    )?;
    fs::write(
        ws.path().join("context/owner-instruction.txt"),
        "Authorized override for example contract test.\n",
    )?;

    let mut rev = 0u64;
    let ex =
        |name: &str| -> Result<Value, Box<dyn Error>> {
            Ok(lookup_research_cli_example(name)?
                .ok_or_else(|| format!("missing example '{name}'"))?)
        };

    // Commit cycle + cycle-plan examples and admit run-1 with actual canonical plan_digest, workspace script path, and script SHA-256.
    let cyc_rcpt =
        exactory_core::research::record_cycle(ws.path(), ex("cycle")?, rev, "req-ex-cycle")?;
    rev = cyc_rcpt["revision"].as_u64().ok_or("rev")?;
    let plan_rcpt = record_cycle_plan(ws.path(), ex("cycle-plan")?, rev, "req-ex-plan")?;
    rev = plan_rcpt["revision"].as_u64().ok_or("rev")?;
    let plan_digest = compute_canonical_digest(&plan_rcpt["result"])?;
    let prog_bytes = fs::read(ws.path().join("experiment/code/program.py"))?;
    let prog_sha = compute_sha256_hex(&prog_bytes);
    let mut admit_payload = ex("admit")?;
    admit_payload["plan_digest"] = json!(plan_digest);
    admit_payload["command"]["argv"][0] = json!("python3");
    admit_payload["command"]["argv"][1] = json!(
        ws.path()
            .join("experiment/code/program.py")
            .display()
            .to_string()
    );
    admit_payload["command"]["program"]["sha256"] = json!(prog_sha);
    let adm = record_execution_admission(ws.path(), admit_payload, rev, "req-ex-admit")?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let bind_req = parse_run_binding_request(ex("bind-run")?)?;
    let bind_chk = bind_experiment_run_request(ws.path(), &bind_req, rev, "__check__", true)?;
    assert_eq!(bind_chk["valid"], json!(true));
    let bound = bind_experiment_run_request(ws.path(), &bind_req, rev, "req-ex-bind", false)?;
    rev = bound["revision"].as_u64().ok_or("rev")?;

    // Pin a verified JSON CAS artifact matching the canonical `result` and `assess` example locators.
    let example_art = exactory_core::store::ResearchStore::open(ws.path(), false)?
        .build_artifact_store()
        .put_bytes(
            br#"{"result":{"bound":9},"validation":{"passed":true}}"#,
            "application/json",
        )?;
    let example_art_val = serde_json::to_value(&example_art)?;

    type WriterFn =
        fn(&std::path::Path, Value, u64, &str) -> exactory_core::error::CoreResult<Value>;
    let writers: [(&str, WriterFn); 20] = [
        ("intent", record_study_intent),
        ("target", record_study_target),
        ("grand-challenge", record_grand_challenge),
        ("standards", record_standards),
        ("rationale", record_rationale),
        ("innovation", record_innovation),
        ("context", record_context),
        ("depth", record_depth_plan),
        ("strategy", record_strategy_dossier),
        ("work-item", record_work_item),
        ("research-lead", record_research_lead),
        ("research-decision", record_research_decision),
        ("source-impact", record_source_impact),
        ("result", record_execution_result),
        ("assess", record_cycle_assessment),
        ("manuscript", record_manuscript),
        ("manuscript-prediction", record_manuscript_prediction),
        ("contribution-analysis", record_contribution_analysis),
        ("publication-scope", record_publication_scope),
        ("select-publication-scope", select_publication_scope),
    ];
    for (idx, (name, writer)) in writers.iter().enumerate() {
        let mut payload = ex(name)?;
        if *name == "result" {
            payload["outputs"][0]["artifact"] = example_art_val.clone();
            payload["outputs"][1]["artifact"] = example_art_val.clone();
        } else if *name == "assess" {
            payload["result"]["evidence"][0]["artifact"] = example_art_val.clone();
            payload["validity_checks"][0]["evidence"][0]["artifact"] = example_art_val.clone();
        }
        let out = writer(ws.path(), payload, rev, &format!("req-ex-{idx}"))?;
        rev = out["revision"].as_u64().ok_or("rev")?;
    }
    let scoped = record_scoped_review(ws.path(), ex("scoped-review")?, rev, "req-ex-scoped")?;
    rev = scoped["revision"].as_u64().ok_or("rev")?;
    let budget = record_resource_budget(ws.path(), ex("budget")?, rev, "req-ex-budget")?;
    rev = budget["revision"].as_u64().ok_or("rev")?;
    let ms_rev = record_manuscript_review(
        ws.path(),
        ex("manuscript-review")?,
        rev,
        "req-ex-ms-rev",
        false,
    )?;
    rev = ms_rev["revision"].as_u64().ok_or("rev")?;
    let gov = record_gate_override(ws.path(), ex("gate-override")?, rev, "req-ex-gov", false)?;
    rev = gov["revision"].as_u64().ok_or("rev")?;

    // gate-auto-pass example must fail closed with gate_auto_pass_untrusted.
    let gap_err = record_gate_auto_pass(ws.path(), ex("gate-auto-pass")?, rev, "req-ex-gap");
    assert!(
        gap_err
            .err()
            .is_some_and(|e| e.to_string().contains("gate_auto_pass_untrusted")),
        "gate-auto-pass must refuse untrusted stop_id"
    );

    // Anti-escalation on manuscript-review and execution result.
    assert!(
        record_manuscript_review(
            ws.path(),
            json!({
                "id": "ms-rev-forged",
                "manuscript_id": "ms-1",
                "verdict": "accept",
                "reviewer_id": "rev-1",
                "performer_independence": "independent_route"
            }),
            rev,
            "req-forged-indep",
            false,
        )
        .is_err()
    );
    assert!(
        record_execution_result(
            ws.path(),
            json!({
                "id": "res-prospective",
                "cycle_id": "cycle-1",
                "origin": {"kind": "prospective"}
            }),
            rev,
            "req-forged-res",
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn math_search_check_is_side_effect_free_and_standalone_blocks_duplicate_subagent_id() -> TestResult
{
    // Uninitialized directory: --check must fail without creating .search/ or tree.lock.
    let empty_ws = tempdir()?;
    let empty_attack = empty_ws.path().join("attack");
    let chk_err = execute_search_command(
        &empty_attack,
        &SearchCommandRequest {
            command: "render",
            target: None,
            spec: json!({}),
            workspace_root: Some(empty_ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-chk-empty"),
            is_check: true,
        },
    );
    assert!(chk_err.is_err());
    assert!(
        !empty_attack.join(".search").exists(),
        "--check must not create .search/ or tree.lock on uninitialized attack root"
    );

    // Standalone proposal with 2 isolated approvals reusing the same subagent_id must be rejected.
    let ws = tempdir()?;
    let attack_root = ws.path().join("attack");
    let init = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: build_test_contract("main"),
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("req-init"),
            is_check: false,
        },
    )?;
    let mut rev = init["revision"].as_u64().ok_or("rev")?;
    let prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: build_test_proposal(&attack_root, "spectral", "standalone", "spinoff-1", None)?,
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-prop"),
            is_check: false,
        },
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let pid = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&pid),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let pkt_sha = pkt["packet_sha256"].as_str().ok_or("pkt_sha")?.to_string();
    fs::create_dir_all(ws.path().join("work/reviews"))?;

    for (idx, rev_id) in ["rev-a", "rev-b"].iter().enumerate() {
        let art_rel = format!("work/reviews/s-{idx}.json");
        let art_bytes = serde_json::to_vec(&json!({
            "decision": "approve",
            "target_id": pid,
            "packet_sha256": pkt_sha,
            "reviewer_id": rev_id,
            "subagent_id": "shared-subagent-conv",
            "blocking_objections": []
        }))?;
        fs::write(ws.path().join(&art_rel), &art_bytes)?;
        let sha = compute_sha256_hex(&art_bytes);
        let rv = execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": pid,
                    "kind": "proposal",
                    "decision": "approve",
                    "reviewer": {
                        "id": rev_id,
                        "attestation_id": format!("isolated-same-family:dup-{idx}"),
                        "isolated_subagent": {
                            "host": "antigravity",
                            "model_family": "google",
                            "subagent_id": "shared-subagent-conv",
                            "blind_packet_sha256": pkt_sha,
                            "artifact_path": art_rel,
                            "artifact_sha256": sha,
                            "author_context_excluded": true
                        }
                    },
                    "findings": {"statement": "ok"}
                }),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some(&format!("req-rv-{idx}")),
                is_check: false,
            },
        )?;
        rev = rv["revision"].as_u64().ok_or("rev")?;
    }
    let dup_adm = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&pid),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("req-adm-dup"),
            is_check: false,
        },
    );
    assert!(
        dup_adm
            .err()
            .is_some_and(|e| e.to_string().contains("duplicate_subagent_id")),
        "standalone proposal must reject duplicate subagent_id across the two reviewers"
    );
    Ok(())
}
