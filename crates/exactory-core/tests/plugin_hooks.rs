use std::error::Error;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use exactory_core::CLI_VERSION_STR;
use exactory_core::draft::init_draft_workspace;
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::gates::{
    GateDecision, StopDecision, ToolAction, evaluate_autopilot_stop, evaluate_decision_log_gate,
    evaluate_experiment_exec_gate, evaluate_paper_authorship_hook, evaluate_pre_tool_gate,
    evaluate_references_edit_hook,
};
use exactory_core::lab::{StudyStatePatch, init_study_workspace, update_study_state};
use exactory_core::math_search::{SearchCommandRequest, execute_search_command};
use exactory_core::plugin::{
    HookEvent, HookTarget, PatchOperation, PluginHost, execute_plugin_hook, generate_plugin_files,
    parse_apply_patch_targets,
};
use serde_json::{Value, json};
use tempfile::tempdir;

fn make_study_ready_for_autopilot(dir: &Path) -> Result<(), Box<dyn Error>> {
    init_study_workspace(dir, "demo-study", None)?;
    update_study_state(
        dir,
        &StudyStatePatch {
            waiting: Some(None),
            ..Default::default()
        },
        false,
    )?;
    Ok(())
}

fn make_managed_search_root(ws: &Path) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let attack_root = ws.join("attack");
    fs::create_dir_all(&attack_root)?;
    let init_spec = json!({
        "schema_version": 1,
        "original_claim": {
            "statement": "For all n >= 1, P(n)",
            "quantifiers": ["forall n >= 1"],
            "assumption_ids": ["A1"],
            "proof_policy": "reviewed",
            "scope": {"kind": "named", "name": "demo_lemma"}
        },
        "assumption_ids": ["A1"],
        "root_obligation": "obligation-000001",
        "root_attack_slug": "demo",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 24, "max_total_runs": 10, "max_workers": 1}
    });
    let init_req = SearchCommandRequest {
        command: "init",
        target: None,
        spec: init_spec,
        workspace_root: Some(ws),
        expected_revision: None,
        request_id: Some("req-init-1"),
        is_check: false,
    };
    let _ = execute_search_command(&attack_root, &init_req)?;

    let focus_req = SearchCommandRequest {
        command: "focus",
        target: None,
        spec: json!({
            "session_id": "claude:sess-1",
            "focus_request_id": "focus-1"
        }),
        workspace_root: Some(ws),
        expected_revision: Some(1),
        request_id: Some("req-focus-1"),
        is_check: false,
    };
    let _ = execute_search_command(&attack_root, &focus_req)?;
    Ok(attack_root)
}

#[test]
fn blocks_heredoc_stripping_bypasses_and_quoted_exactory_writes() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    init_study_workspace(ws.path(), "heredoc-study", None)?;

    let bypass_attempts = [
        "echo \"<<EOF\"\nsudo id\nEOF",
        "# <<EOF\nsudo id\nEOF",
        "echo '<<EOF'\nrm -rf ./data\nEOF",
        "echo $'<<EOF'\ncrontab -l\nEOF",
        "b'a'sh <<'EOF'\nsudo id\nEOF",
        "\\bash <<'EOF'\nsudo id\nEOF",
        "/usr/bin/tee .exactory/study.json < /dev/null",
        "bash -c \"echo x > .exactory/study.json\"",
        "echo x >>| .exactory/study.json",
    ];
    for cmd in bypass_attempts {
        let decision = evaluate_experiment_exec_gate(ws.path(), cmd);
        assert!(
            matches!(decision, GateDecision::Deny { .. }),
            "expected deny for bypass attempt: {cmd}"
        );
    }

    // Outside a study workspace, the experiment exec hook stays neutral.
    let outside = tempdir()?;
    assert_eq!(
        evaluate_experiment_exec_gate(outside.path(), "rm -rf ./scratch"),
        GateDecision::Allow
    );

    // Genuine quoted data heredoc with a non-executing command passes.
    assert_eq!(
        evaluate_experiment_exec_gate(
            ws.path(),
            "cat <<'EOF' > notes.txt\nsudo id is only quoted prose\nEOF\n",
        ),
        GateDecision::Allow
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn blocks_symlink_writes_targeting_protected_paths() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    init_study_workspace(ws.path(), "symlink-study", None)?;
    let link_path = ws.path().join("harmless.json");
    symlink(ws.path().join(".exactory/study.json"), &link_path)?;

    let decision = evaluate_pre_tool_gate(ws.path(), &ToolAction::WriteFile { path: link_path });
    assert!(matches!(decision, GateDecision::Deny { .. }));

    let attack_ws = ws.path().join("attack/demo");
    fs::create_dir_all(&attack_ws)?;
    fs::write(attack_ws.join("problem.json"), b"{}")?;
    fs::write(attack_ws.join("journal.jsonl"), b"")?;
    let attack_link = ws.path().join("notes.jsonl");
    symlink(attack_ws.join("journal.jsonl"), &attack_link)?;
    let attack_decision =
        evaluate_pre_tool_gate(ws.path(), &ToolAction::EditFile { path: attack_link });
    assert!(matches!(attack_decision, GateDecision::Deny { .. }));
    Ok(())
}

#[test]
fn enforces_decision_log_with_non_adjacent_flags_and_first_flag_precedence()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    init_study_workspace(ws.path(), "decision-study", None)?;

    let decision = evaluate_decision_log_gate(
        ws.path(),
        "exactory-lab --verbose state --stage initiate set --status done --status running",
    );
    assert!(matches!(decision, GateDecision::Deny { .. }));
    Ok(())
}

#[test]
fn fixes_autopilot_resume_from_pause_off_by_one_and_zero_cap() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    make_study_ready_for_autopilot(ws.path())?;

    // Cap = 2: advance 1, advance 2, pause (-1), allow while stop_hook_active=true.
    let first = evaluate_autopilot_stop(ws.path(), 2, true, false);
    assert!(matches!(first, StopDecision::Block { ref reason } if reason.contains("1/2")));
    assert!(matches!(first, StopDecision::Block { ref reason } if reason.contains("demo-study")));
    let second = evaluate_autopilot_stop(ws.path(), 2, true, false);
    assert!(matches!(second, StopDecision::Block { ref reason } if reason.contains("2/2")));
    let paused = evaluate_autopilot_stop(ws.path(), 2, true, false);
    assert!(matches!(paused, StopDecision::Block { ref reason } if reason.contains("safety cap")));
    assert_eq!(
        evaluate_autopilot_stop(ws.path(), 2, true, false),
        StopDecision::Allow
    );

    // New user turn (stop_hook_active=false) resumes at 1/2 and persists counter "1".
    let resumed_first = evaluate_autopilot_stop(ws.path(), 2, false, false);
    assert!(matches!(resumed_first, StopDecision::Block { ref reason } if reason.contains("1/2")));
    let counter_raw = fs::read_to_string(ws.path().join(".exactory/autopilot_count"))?;
    assert_eq!(counter_raw.trim(), "1");
    let resumed_second = evaluate_autopilot_stop(ws.path(), 2, true, false);
    assert!(matches!(resumed_second, StopDecision::Block { ref reason } if reason.contains("2/2")));

    // Zero cap pauses immediately on resume instead of advancing.
    let zero_ws = tempdir()?;
    make_study_ready_for_autopilot(zero_ws.path())?;
    let zero_pause = evaluate_autopilot_stop(zero_ws.path(), 0, false, false);
    assert!(
        matches!(zero_pause, StopDecision::Block { ref reason } if reason.contains("safety cap"))
    );
    Ok(())
}

#[test]
fn formats_bibtex_advisories_and_preserves_pretty_authorship() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    init_draft_workspace(ws.path(), "Draft", "cs.AI", "arxiv")?;
    let bib = ws.path().join("draft/custom.bib");

    // 4 missing-ID findings are shown verbatim (no truncation at 4).
    fs::write(
        &bib,
        "@article{a, title={A}}\n@article{b, title={B}}\n@article{c, title={C}}\n@article{d, title={D}}\n",
    )?;
    let four = evaluate_references_edit_hook(ws.path(), &bib);
    assert_eq!(four.len(), 4);
    assert!(four.iter().all(|line| !line.contains("more")));

    // 1 duplicate finding + 5 missing-ID findings = 6 total -> first 3 plus "and 3 more", with invalid UTF-8 tolerated lossily.
    let mut six_bytes = b"@article{dup, title={A \xff}}\n@article{dup, title={B}}\n@article{c, title={C}}\n@article{d, title={D}}\n".to_vec();
    six_bytes.extend_from_slice(b"@article{e, title={E}}\n");
    fs::write(&bib, &six_bytes)?;
    let six = evaluate_references_edit_hook(ws.path(), &bib);
    assert_eq!(six.len(), 4);
    assert!(six[0].contains("duplicate"));
    assert!(six[3].contains("and 3 more"));

    // Pretty authorship JSON preserves existing extra fields and tightens writable mode.
    let tex = ws.path().join("draft/main.tex");
    fs::write(&tex, "\\documentclass{article}\n")?;
    assert!(evaluate_paper_authorship_hook(ws.path(), &tex, true));
    let auth_path = ws.path().join(".exactory/authorship.json");
    let raw = fs::read_to_string(&auth_path)?;
    assert_eq!(raw, "{\n  \"written_by_exactory\": true\n}\n");

    #[cfg(unix)]
    {
        fs::set_permissions(&auth_path, fs::Permissions::from_mode(0o644))?;
        let custom = "{\n  \"written_by_exactory\": true,\n  \"origin\": \"keep\"\n}\n";
        fs::write(&auth_path, custom)?;
        let _ = evaluate_paper_authorship_hook(ws.path(), &tex, true);
        assert_eq!(fs::read_to_string(&auth_path)?, custom);
        let mode = fs::metadata(&auth_path)?.permissions().mode() & 0o777;
        assert_eq!(mode & 0o222, 0);
    }
    Ok(())
}

const HOSTS: [PluginHost; 3] = [
    PluginHost::Codex,
    PluginHost::Claude,
    PluginHost::Antigravity,
];

fn check_diagnostic(
    response: &exactory_core::plugin::HookResponse,
    host: PluginHost,
    event: HookEvent,
    target: HookTarget,
    classification: &str,
) -> Result<Value, Box<dyn Error>> {
    let raw = response.stderr.as_deref().ok_or("missing diagnostic")?;
    assert!(raw.len() < 1024 && raw.lines().count() == 1);
    assert!(!raw.contains("PRIVATE") && !raw.contains('/'));
    let diagnostic: Value = serde_json::from_str(raw)?;
    assert_eq!(diagnostic["component"], "exactory-hook");
    assert_eq!(diagnostic["version"], CLI_VERSION_STR);
    assert_eq!(diagnostic["host"], host.as_str());
    assert_eq!(diagnostic["event"], event.as_wire_name());
    assert_eq!(diagnostic["target"], target.as_cli_str());
    assert_eq!(diagnostic["classification"], classification);
    assert_eq!(diagnostic["exit_code"], response.exit_code);
    assert!(
        diagnostic["code"]
            .as_str()
            .is_some_and(|code| !code.is_empty())
    );
    assert!(diagnostic.get("rule").is_some());
    let cwd_id = diagnostic["cwd_id"].as_str().ok_or("missing cwd id")?;
    assert!(cwd_id.len() >= 16 && cwd_id.bytes().all(|b| b.is_ascii_hexdigit()));
    Ok(diagnostic)
}

fn check_pre_tool_denial(
    host: PluginHost,
    target: HookTarget,
    payload: Value,
    classification: &str,
) -> Result<Value, Box<dyn Error>> {
    let response = execute_plugin_hook(
        host,
        HookEvent::PreToolUse,
        target,
        None,
        &payload.to_string(),
    );
    assert_eq!(response.exit_code, 0);
    let body: Value = serde_json::from_str(response.stdout.as_deref().ok_or("missing denial")?)?;
    if host == PluginHost::Antigravity {
        assert_eq!(body["decision"], "deny");
    } else {
        assert_eq!(body["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(body["hookSpecificOutput"]["permissionDecision"], "deny");
    }
    check_diagnostic(
        &response,
        host,
        HookEvent::PreToolUse,
        target,
        classification,
    )
}

#[test]
fn allows_benign_commands_and_reports_stdin_read_failures_on_all_hosts()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    for host in HOSTS {
        for target in [
            HookTarget::GuardAttackFiles,
            HookTarget::GuardExperimentExec,
            HookTarget::EnforceDecisionLog,
            HookTarget::EnforceUnitFlow,
        ] {
            let payload = json!({
                "cwd": ws.path(),
                "tool_name": "Bash",
                "tool_input": {"command": "pwd"},
                "toolCall": {"name":"run_command","args":{"CommandLine":"pwd"}}
            });
            let response = execute_plugin_hook(
                host,
                HookEvent::PreToolUse,
                target,
                None,
                &payload.to_string(),
            );
            assert_eq!(response.exit_code, 0);
            assert!(response.stderr.is_none());
            if host == PluginHost::Antigravity {
                assert_eq!(
                    serde_json::from_str::<Value>(
                        response.stdout.as_deref().ok_or("missing allow")?
                    )?,
                    json!({"decision":"allow"})
                );
            } else {
                assert!(response.stdout.is_none());
            }
        }
        let failed = exactory_core::plugin::format_stdin_read_error(
            host,
            HookEvent::PreToolUse,
            HookTarget::GuardAttackFiles,
            "failed to read hook stdin: PRIVATE",
        );
        check_diagnostic(
            &failed,
            host,
            HookEvent::PreToolUse,
            HookTarget::GuardAttackFiles,
            "process_error",
        )?;
    }
    Ok(())
}

#[test]
fn rejects_unregistered_hooks_before_special_cases_or_tool_dispatch() -> Result<(), Box<dyn Error>>
{
    for host in HOSTS {
        for target in [
            HookTarget::SessionStart,
            HookTarget::ContinueAttack,
            HookTarget::RecordAttackActivity,
            HookTarget::FlushAdvisories,
        ] {
            check_pre_tool_denial(
                host,
                target,
                json!({"tool_name":"Bash","tool_input":{"command":"pwd"},"toolCall":{"name":"run_command","args":{"CommandLine":"pwd"}}}),
                "invalid_input",
            )?;
        }
        if host != PluginHost::Antigravity {
            let response = execute_plugin_hook(
                host,
                HookEvent::PreInvocation,
                HookTarget::FlushAdvisories,
                None,
                "{}",
            );
            assert_ne!(response.exit_code, 0);
            check_diagnostic(
                &response,
                host,
                HookEvent::PreInvocation,
                HookTarget::FlushAdvisories,
                "invalid_input",
            )?;
        }
    }
    Ok(())
}

#[test]
fn denies_missing_null_empty_and_mistyped_pre_tool_fields() -> Result<(), Box<dyn Error>> {
    for host in HOSTS {
        let fields: &[(&str, &str)] = if host == PluginHost::Antigravity {
            &[
                ("run_command", "CommandLine"),
                ("write_file", "Path"),
                ("edit_file", "Path"),
            ]
        } else {
            &[
                ("Bash", "command"),
                ("run_command", "CommandLine"),
                ("exec_command", "cmd"),
                ("functions.exec_command", "cmd"),
                ("Write", "file_path"),
                ("Edit", "file_path"),
                ("NotebookEdit", "notebook_path"),
                ("NotebookEdit", "file_path"),
            ]
        };
        for value in [
            None,
            Some(Value::Null),
            Some(json!("")),
            Some(json!("  ")),
            Some(json!(123)),
        ] {
            let mut missing_name = json!({"toolCall":{}});
            if let Some(v) = &value {
                missing_name["tool_name"] = v.clone();
                missing_name["toolCall"]["name"] = v.clone();
            }
            check_pre_tool_denial(
                host,
                HookTarget::GuardAttackFiles,
                missing_name,
                "invalid_input",
            )?;
            for &(name, field) in fields {
                let mut args = json!({});
                if let Some(v) = &value {
                    args[field] = v.clone();
                }
                let payload = if host == PluginHost::Antigravity {
                    json!({"toolCall":{"name":name,"args":args}})
                } else {
                    json!({"tool_name":name,"tool_input":args})
                };
                check_pre_tool_denial(
                    host,
                    HookTarget::GuardAttackFiles,
                    payload,
                    "invalid_input",
                )?;
            }
        }
    }
    Ok(())
}

#[test]
fn accepts_consistent_notebook_paths_and_rejects_conflicting_tool_fields()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    for host in [PluginHost::Codex, PluginHost::Claude] {
        for field in ["notebook_path", "file_path"] {
            let response = execute_plugin_hook(
                host,
                HookEvent::PreToolUse,
                HookTarget::GuardAttackFiles,
                None,
                &json!({
                    "cwd": ws.path(),
                    "tool_name":"NotebookEdit",
                    "tool_input": { (field): "work.ipynb" }
                })
                .to_string(),
            );
            assert_eq!(response.exit_code, 0);
            assert!(response.stdout.is_none() && response.stderr.is_none());
        }
        for payload in [
            json!({"tool_name":"NotebookEdit","tool_input":{"file_path":"file","notebook_path":"other"}}),
            json!({"tool_name":"Bash","tool_input":{"cmd":"pwd","command":null}}),
            json!({"tool_name":"exec_command","tool_input":{"cmd":"pwd","command":"other"}}),
        ] {
            check_pre_tool_denial(host, HookTarget::GuardAttackFiles, payload, "invalid_input")?;
        }
    }
    Ok(())
}

#[test]
fn preserves_gate_rules_and_redacts_cwd_session_paths_and_patch_text() -> Result<(), Box<dyn Error>>
{
    let dir = tempdir()?;
    let cwd = dir.path().join("PRIVATE");
    fs::create_dir(&cwd)?;
    for host in HOSTS {
        let diagnostic = check_pre_tool_denial(
            host,
            HookTarget::GuardAttackFiles,
            json!({"cwd":cwd, "session_id":"PRIVATE", "conversationId":"PRIVATE",
                "tool_name":"Write","tool_input":{"file_path":".exactory/PRIVATE"},
                "toolCall":{"name":"write_file","args":{"Path":".exactory/PRIVATE"}}}),
            "policy_denial",
        )?;
        assert_eq!(diagnostic["rule"], "guard-workspace-state");
    }
    let diagnostic = check_pre_tool_denial(
        PluginHost::Codex,
        HookTarget::GuardAttackFiles,
        json!({"cwd":cwd, "tool_name":"apply_patch","tool_input":{"command":"*** Begin Patch\n*** Add File: .exactory/PRIVATE\n+PRIVATE\n*** End Patch"}}),
        "policy_denial",
    )?;
    assert_eq!(diagnostic["rule"], "guard-workspace-state");
    check_pre_tool_denial(
        PluginHost::Codex,
        HookTarget::GuardAttackFiles,
        json!({"tool_name":"apply_patch","tool_input":{"command":"PRIVATE"}}),
        "invalid_input",
    )?;
    init_study_workspace(&cwd, "test-study", None)?;
    let diagnostic = check_pre_tool_denial(
        PluginHost::Claude,
        HookTarget::GuardExperimentExec,
        json!({"cwd":cwd,"tool_name":"Bash","tool_input":{"command":"echo 'PRIVATE"}}),
        "invalid_input",
    )?;
    assert_eq!(diagnostic["rule"], "guard-shell-parse");
    Ok(())
}

#[test]
fn reports_structured_gate_errors_and_denials() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let check = |command: &str, classification: &str, code: &str| -> Result<(), Box<dyn Error>> {
        let diagnostic = check_pre_tool_denial(
            PluginHost::Claude,
            HookTarget::GuardAttackFiles,
            json!({"cwd":ws.path(),"tool_name":"Bash","tool_input":{"command":command}}),
            classification,
        )?;
        assert_eq!(diagnostic["rule"], "guard-attack-files");
        assert_eq!(diagnostic["code"], code);
        Ok(())
    };
    check("tar -tf 'bad", "invalid_input", "shell_parse_failed")?;
    check(
        "bsdtar -xf data",
        "policy_denial",
        "archive_inspection_not_allowed",
    )?;
    fs::create_dir(ws.path().join(".exactory"))?;
    fs::write(ws.path().join(".exactory/math-search.json"), "{")?;
    check(
        "touch file",
        "controller_error",
        "registry_verification_failed",
    )?;

    let unit = ws.path().join("attack/demo/units/1");
    fs::create_dir_all(&unit)?;
    fs::write(ws.path().join("attack/demo/problem.json"), "{}")?;
    fs::write(ws.path().join("attack/demo/units/INVENTORY.md"), "unit 1")?;
    let metadata = br#"{"evidence":["missing.md"]}"#;
    fs::write(unit.join("unit.json"), metadata)?;
    let check_unit = |code: &str| -> Result<(), Box<dyn Error>> {
        let diagnostic = check_pre_tool_denial(
            PluginHost::Claude,
            HookTarget::EnforceUnitFlow,
            json!({"cwd":ws.path(),"tool_name":"Write","tool_input":{"file_path":unit.join("draft.md")}}),
            "policy_denial",
        )?;
        assert_eq!(diagnostic["code"], code);
        Ok(())
    };
    let stamp = unit.join("check-unit.json");
    check_unit("invalid_unit_stamp")?;
    fs::write(
        &stamp,
        json!({"unit_sha256":compute_sha256_hex(b"{}")}).to_string(),
    )?;
    check_unit("stale_unit_metadata")?;
    fs::write(
        &stamp,
        json!({
            "unit_sha256":compute_sha256_hex(metadata),
            "evidence_sha256":compute_sha256_hex(b"[]"),
            "evidence_manifest":[],
        })
        .to_string(),
    )?;
    check_unit("stale_unit_evidence")?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn guard_attack_files_uses_the_explicit_plugin_root() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let managed = make_managed_search_root(ws.path())?;
    let plugin = tempdir()?;
    let root = plugin.path().canonicalize()?;
    fs::create_dir(root.join(".claude-plugin"))?;
    fs::write(
        root.join(".claude-plugin/plugin.json"),
        r#"{"name":"exactory"}"#,
    )?;
    fs::create_dir(root.join("bin"))?;
    let launcher = root.join("bin/exactory");
    fs::write(&launcher, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755))?;
    let payload = json!({"cwd":managed, "tool_name":"Bash",
        "tool_input":{"command":format!("{} math status demo", launcher.display())}})
    .to_string();
    let run = |plugin_root| {
        execute_plugin_hook(
            PluginHost::Claude,
            HookEvent::PreToolUse,
            HookTarget::GuardAttackFiles,
            plugin_root,
            &payload,
        )
    };
    let denied = run(None);
    let diagnostic = check_diagnostic(
        &denied,
        PluginHost::Claude,
        HookEvent::PreToolUse,
        HookTarget::GuardAttackFiles,
        "policy_denial",
    )?;
    assert_eq!(diagnostic["code"], "managed_command_not_allowed");
    let allowed = run(Some(&root));
    assert_eq!(allowed.exit_code, 0);
    assert!(
        allowed.stdout.is_none() && allowed.stderr.is_none(),
        "{allowed:?}"
    );
    Ok(())
}

#[test]
fn distinguishes_controller_discovery_and_accounting_errors() -> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    fs::create_dir_all(dir.path().join(".search"))?;
    fs::write(dir.path().join(".search/tree.json"), b"PRIVATE")?;
    for host in HOSTS {
        let mut codes = Vec::new();
        for payload in [
            json!({"cwd":dir.path()}),
            json!({"cwd":dir.path(),"session_id":"PRIVATE","conversationId":"PRIVATE", "delivery_id":"PRIVATE"}),
        ] {
            let response = execute_plugin_hook(
                host,
                HookEvent::Stop,
                HookTarget::ContinueAttack,
                None,
                &payload.to_string(),
            );
            let diag = check_diagnostic(
                &response,
                host,
                HookEvent::Stop,
                HookTarget::ContinueAttack,
                "controller_error",
            )?;
            codes.push(diag["code"].clone());
            let _: Value = serde_json::from_str(
                response
                    .stdout
                    .as_deref()
                    .ok_or("missing controller response")?,
            )?;
        }
        assert_ne!(codes[0], codes[1]);
    }
    Ok(())
}

#[test]
fn parses_codex_apply_patch_and_blocks_combined_unit_and_draft_edit() -> Result<(), Box<dyn Error>>
{
    let patch = "\
*** Begin Patch
*** Add File: src/new.rs
+fn main() {}
*** Update File: src/lib.rs
 @@
 *** Delete File: should_be_ignored_as_content
-old
+new
*** Move to: src/renamed.rs
*** Delete File: src/old.rs
*** End Patch";
    let targets = parse_apply_patch_targets(patch)?;
    assert_eq!(
        targets,
        vec![
            ("src/new.rs".to_string(), PatchOperation::Write),
            ("src/lib.rs".to_string(), PatchOperation::Edit),
            ("src/renamed.rs".to_string(), PatchOperation::Edit),
            ("src/old.rs".to_string(), PatchOperation::Delete),
        ]
    );

    let ws = tempdir()?;
    let unit_dir = ws.path().join("attack/demo/units/1");
    fs::create_dir_all(&unit_dir)?;
    fs::write(ws.path().join("attack/demo/problem.json"), b"{}")?;
    fs::write(ws.path().join("attack/demo/units/INVENTORY.md"), b"# inv")?;
    let unit_bytes = br#"{"id":1}"#;
    fs::write(unit_dir.join("unit.json"), unit_bytes)?;
    fs::write(
        unit_dir.join("check-unit.json"),
        format!(r#"{{"unit_sha256":"{}"}}"#, compute_sha256_hex(unit_bytes)),
    )?;

    let combined_patch = "\
*** Begin Patch
*** Update File: attack/demo/units/1/unit.json
+{}
*** Update File: attack/demo/units/1/draft.md
+proof
*** End Patch";
    let stdin = json!({
        "hook_event_name": "PreToolUse",
        "cwd": ws.path(),
        "tool_name": "apply_patch",
        "tool_input": { "command": combined_patch }
    })
    .to_string();
    let resp = execute_plugin_hook(
        PluginHost::Codex,
        HookEvent::PreToolUse,
        HookTarget::EnforceUnitFlow,
        None,
        &stdin,
    );
    assert_eq!(resp.exit_code, 0);
    let body: Value = serde_json::from_str(resp.stdout.as_deref().ok_or("missing stdout")?)?;
    assert_eq!(body["hookSpecificOutput"]["permissionDecision"], "deny");
    Ok(())
}

#[test]
fn blocks_combined_evidence_edits_moves_and_deletes_for_the_referencing_unit()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let attack = ws.path().join("attack/demo");
    let unit = attack.join("units/1");
    fs::create_dir_all(&unit)?;
    fs::create_dir_all(attack.join("deterministic/step-1"))?;
    fs::write(
        attack.join("deterministic/step-1/result.json"),
        br#"{"status":"pass"}"#,
    )?;
    fs::write(attack.join("problem.json"), b"{}")?;
    fs::write(attack.join("units/INVENTORY.md"), b"# inv")?;
    fs::write(unit.join("proof.md"), b"proof")?;
    fs::write(attack.join("lemma.md"), b"lemma")?;
    let raw = br#"{"evidence":[" units/1/proof.md ","lemma.md","step-1"]}"#;
    fs::write(unit.join("unit.json"), raw)?;
    fs::write(
        unit.join("check-unit.json"),
        json!({"unit_sha256":compute_sha256_hex(raw)}).to_string(),
    )?;
    let run = |doc: &str, change: &str| {
        let patch = format!(
            "*** Begin Patch\n*** Update File: attack/demo/units/1/{doc}\n+text\n{change}\n*** End Patch"
        );
        execute_plugin_hook(
            PluginHost::Codex,
            HookEvent::PreToolUse,
            HookTarget::EnforceUnitFlow,
            None,
            &json!({"cwd":ws.path(), "tool_name":"apply_patch","tool_input":{"command":patch}})
                .to_string(),
        )
    };
    for doc in ["draft.md", "evaluation.md", "Draft.md", "Evaluation.MD"] {
        let unrelated = run(doc, "*** Update File: attack/demo/notes.md\n+other");
        assert_eq!(unrelated.exit_code, 0);
        assert!(unrelated.stdout.is_none());
        for change in [
            "*** Update File: attack/demo/Units/1/Unit.json\n+{}",
            "*** Update File: attack/demo/Units/1/PROOF.md\n+proof",
            "*** Delete File: attack/demo/units/Inventory.md",
            "*** Update File: attack/demo/units/1/proof.md\n+proof",
            "*** Delete File: attack/demo/lemma.md",
            "*** Update File: attack/demo/notes.md\n*** Move to: attack/demo/units/1/proof.md",
            "*** Update File: attack/demo/units/1/proof.md\n*** Move to: other.md",
            "*** Update File: attack/demo/deterministic/step-1/result.json\n+{}",
        ] {
            let response = run(doc, change);
            let body: Value =
                serde_json::from_str(response.stdout.as_deref().ok_or("missing denial")?)?;
            assert_eq!(body["hookSpecificOutput"]["permissionDecision"], "deny");
            assert!(
                body["hookSpecificOutput"]["permissionDecisionReason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("check-unit"))
            );
            let diagnostic: Value =
                serde_json::from_str(response.stderr.as_deref().ok_or("missing diagnostic")?)?;
            assert_eq!(diagnostic["classification"], "policy_denial");
            assert_eq!(diagnostic["rule"], "enforce-unit-flow");
            assert_eq!(diagnostic["code"], "combined_unit_changes");
        }
    }
    for change in [
        "*** Delete File: attack/demo/units/INVENTORY.md",
        "*** Update File: attack/demo/UNITS/inventory.MD\n-# inv",
    ] {
        let response = run("Unit.json", change);
        let diagnostic = check_diagnostic(
            &response,
            PluginHost::Codex,
            HookEvent::PreToolUse,
            HookTarget::EnforceUnitFlow,
            "policy_denial",
        )?;
        assert_eq!(diagnostic["code"], "combined_unit_changes");
    }
    Ok(())
}

#[test]
fn translates_antigravity_pre_post_preinvocation_and_stop_contracts() -> Result<(), Box<dyn Error>>
{
    let ws = tempdir()?;
    init_study_workspace(ws.path(), "ag-study", None)?;
    init_draft_workspace(ws.path(), "Draft", "cs.AI", "arxiv")?;
    let artifact_dir = tempdir()?;

    // PreToolUse allow -> exit 0 + {"decision":"allow"}
    let allow_in = json!({
        "cwd": ws.path(),
        "conversationId": "conv-abc",
        "toolCall": { "name": "run_command", "args": { "CommandLine": "echo ok" } }
    })
    .to_string();
    let allow_resp = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::PreToolUse,
        HookTarget::GuardExperimentExec,
        None,
        &allow_in,
    );
    assert_eq!(allow_resp.exit_code, 0);
    let allow_json: Value =
        serde_json::from_str(allow_resp.stdout.as_deref().ok_or("missing allow stdout")?)?;
    assert_eq!(allow_json, json!({"decision": "allow"}));

    // PreToolUse malformed stdin -> fail-closed exit 0 + {"decision":"deny", ...}
    let bad_resp = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::PreToolUse,
        HookTarget::GuardAttackFiles,
        None,
        "{not-json",
    );
    assert_eq!(bad_resp.exit_code, 0);
    let bad_json: Value =
        serde_json::from_str(bad_resp.stdout.as_deref().ok_or("missing deny stdout")?)?;
    assert_eq!(bad_json["decision"], "deny");
    let reason = bad_json["reason"].as_str().ok_or("missing reason")?;
    assert!(reason.contains("agy plugin disable exactory"));

    // PostToolUse queues BibTeX advisory; PreInvocation flushes via injectSteps once.
    let bib = ws.path().join("draft/references.bib");
    fs::write(&bib, "@article{missing_id, title={No ID}}\n")?;
    let post_in = json!({
        "cwd": ws.path(),
        "conversationId": "conv-abc",
        "artifactDirectoryPath": artifact_dir.path(),
        "toolCall": { "name": "write_file", "args": { "Path": bib } }
    })
    .to_string();
    let post_resp = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::PostToolUse,
        HookTarget::CheckReferencesEdit,
        None,
        &post_in,
    );
    assert_eq!(post_resp.exit_code, 0);
    assert_eq!(post_resp.stdout.as_deref(), Some("{}"));

    let flush_in = json!({
        "conversationId": "conv-abc",
        "artifactDirectoryPath": artifact_dir.path()
    })
    .to_string();
    let flush_resp = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::PreInvocation,
        HookTarget::FlushAdvisories,
        None,
        &flush_in,
    );
    let flush_json: Value =
        serde_json::from_str(flush_resp.stdout.as_deref().ok_or("missing flush stdout")?)?;
    let injected = flush_json["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .ok_or("missing injected systemMessage")?;
    assert!(injected.contains("missing_id"));

    let second_flush = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::PreInvocation,
        HookTarget::FlushAdvisories,
        None,
        &flush_in,
    );
    assert_eq!(second_flush.stdout.as_deref(), Some("{}"));

    // Stop bypasses when fullyIdle=false or terminationReason=USER_CANCELED, else emits continue.
    update_study_state(
        ws.path(),
        &StudyStatePatch {
            waiting: Some(None),
            ..Default::default()
        },
        false,
    )?;
    let busy_stop = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::Stop,
        HookTarget::ContinueAutopilot,
        None,
        &json!({"cwd": ws.path(), "fullyIdle": false}).to_string(),
    );
    assert_eq!(busy_stop.stdout.as_deref(), Some("{}"));

    let canceled_stop = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::Stop,
        HookTarget::ContinueAutopilot,
        None,
        &json!({"cwd": ws.path(), "terminationReason": "USER_CANCELED"}).to_string(),
    );
    assert_eq!(canceled_stop.stdout.as_deref(), Some("{}"));

    let active_stop = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::Stop,
        HookTarget::ContinueAutopilot,
        None,
        &json!({"cwd": ws.path(), "fullyIdle": true, "continuationActive": true}).to_string(),
    );
    let stop_json: Value =
        serde_json::from_str(active_stop.stdout.as_deref().ok_or("missing stop stdout")?)?;
    assert_eq!(stop_json["decision"], "continue");
    check_diagnostic(
        &active_stop,
        PluginHost::Antigravity,
        HookEvent::Stop,
        HookTarget::ContinueAutopilot,
        "controller_decision",
    )?;

    // SessionStart emits injectSteps referencing Rust plugin bin path without Python requirement.
    let plugin_root = tempdir()?;
    let start_resp = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::SessionStart,
        HookTarget::SessionStart,
        Some(plugin_root.path()),
        "{}",
    );
    let start_json: Value =
        serde_json::from_str(start_resp.stdout.as_deref().ok_or("missing start stdout")?)?;
    let start_msg = start_json["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .ok_or("missing SessionStart message")?;
    assert!(start_msg.contains("export PATH="));
    assert!(start_msg.contains("antigravity/README.md"));
    Ok(())
}

#[test]
fn excludes_only_inspection_segments_with_custom_roots_and_reports_failed_log_writes()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let root = ws.path().join("custom dir/attacks");
    let demo = root.join("demo");
    fs::create_dir_all(root.join(".search"))?;
    fs::write(root.join(".search/tree.json"), b"{}")?;
    fs::create_dir(&demo)?;
    fs::write(demo.join("problem.json"), b"{}")?;
    let log = demo.join("activity.jsonl");
    let record = |cmd: &str| {
        let payload = json!({
            "cwd": ws.path(),
            "session_id": "PRIVATE",
            "tool_name": "exec_command",
            "tool_input": {"cmd": cmd}
        });
        execute_plugin_hook(
            PluginHost::Codex,
            HookEvent::PostToolUse,
            HookTarget::RecordAttackActivity,
            None,
            &payload.to_string(),
        )
    };
    let mutation = "exactory --verbose math --workspace-root 'custom dir' --attack-root attacks task add demo 'test'";
    assert!(record(mutation).stderr.is_none());
    let first = fs::read_to_string(&log)?;
    assert!(record("exactory math --workspace='custom dir' --attack-root=attacks status demo; exactory-math audit --markdown 'custom dir/attacks/demo/file.md'").stderr.is_none());
    assert_eq!(fs::read_to_string(&log)?, first);
    // A command mentioning the CLI as ordinary data still counts as shell activity.
    let response = record("echo exactory math audit 'custom dir/attacks/demo/notes.md'");
    assert!(response.stderr.is_none());
    let contents = fs::read_to_string(&log)?;
    assert_eq!(contents.lines().count(), 2);
    let last: Value = serde_json::from_str(contents.lines().last().ok_or("missing activity")?)?;
    assert_eq!(last["harness_command"], false);
    fs::remove_file(&log)?;
    fs::create_dir(&log)?;
    let response = record(mutation);
    check_diagnostic(
        &response,
        PluginHost::Codex,
        HookEvent::PostToolUse,
        HookTarget::RecordAttackActivity,
        "process_error",
    )?;
    Ok(())
}

#[test]
fn logs_math_mutations_with_option_values_and_output_redirection() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let demo = ws.path().join("attack/demo");
    fs::create_dir_all(&demo)?;
    fs::write(demo.join("problem.json"), "{}")?;
    let log = demo.join("activity.jsonl");
    let record = |cwd: &Path, command: &str| {
        let payload = json!({"cwd":cwd, "session_id":"s", "tool_name":"Bash",
            "tool_input":{"command":command}});
        let response = execute_plugin_hook(
            PluginHost::Claude,
            HookEvent::PostToolUse,
            HookTarget::RecordAttackActivity,
            None,
            &payload.to_string(),
        );
        assert!(response.stderr.is_none(), "{response:?}");
    };
    for cmd in [
        "exactory math search --spec propose status",
        "exactory math search reconcile --check",
    ] {
        record(&demo, cmd);
        assert!(!log.exists(), "{cmd}");
    }
    for cmd in [
        "exactory math search --spec status propose",
        "exactory math search --file audit propose",
        "exactory math search --request-id next propose",
        "exactory math search --expected-revision status propose",
        "exactory math search propose -- --check",
        "exactory math search --spec --check propose",
        "exactory math search -- --spec status",
    ] {
        record(&demo, cmd);
        assert!(log.exists(), "{cmd}");
        fs::remove_file(&log)?;
    }
    for cmd in [
        "exactory math audit > attack/demo/notes.md",
        "exactory math audit 2>>attack/demo/notes.md",
        "exactory math search reconcile --check &> attack/demo/notes.md",
        "exactory math audit --check >|attack/demo/notes.md",
    ] {
        record(ws.path(), cmd);
        assert!(log.exists(), "{cmd}");
        fs::remove_file(&log)?;
    }
    Ok(())
}

#[test]
fn records_attack_activity_and_runs_in_process_math_resume_and_stop() -> Result<(), Box<dyn Error>>
{
    let ws = tempdir()?;
    let _attack_root = make_managed_search_root(ws.path())?;
    let attack_ws = ws.path().join("attack/demo");
    fs::create_dir_all(&attack_ws)?;
    fs::write(attack_ws.join("problem.json"), b"{}")?;

    let log = attack_ws.join("activity.jsonl");
    let record = |command: &str| {
        let response = execute_plugin_hook(
            PluginHost::Claude,
            HookEvent::PostToolUse,
            HookTarget::RecordAttackActivity,
            None,
            &json!({
                "cwd": ws.path(), "session_id": "sess-1",
                "tool_name": "Bash", "tool_input": { "command": command }
            })
            .to_string(),
        );
        assert_eq!(response.exit_code, 0);
        assert!(response.stderr.is_none());
    };
    for cmd in [
        "ls attack/demo",
        "exactory-math status demo",
        "exactory math status demo",
        "exactory math audit",
        "exactory math audit --markdown attack/demo/proof.md",
        "exactory math search reconcile --check",
    ] {
        record(cmd);
        assert!(!log.exists(), "{cmd}");
    }
    record(r#"exactory math task add demo "x""#);
    let failed_write = json!({
        "cwd": ws.path(),
        "session_id": "sess-1",
        "tool_name": "Write",
        "tool_input": { "file_path": attack_ws.join("notes.md") },
        "tool_response": { "isError": true }
    })
    .to_string();
    let _ = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::PostToolUse,
        HookTarget::RecordAttackActivity,
        None,
        &failed_write,
    );
    let log_raw = fs::read_to_string(attack_ws.join("activity.jsonl"))?;
    let lines: Vec<&str> = log_raw.lines().collect();
    assert_eq!(lines.len(), 1);
    let entry: Value = serde_json::from_str(lines[0])?;
    assert_eq!(entry["harness_command"], true);
    assert_eq!(entry["session_id"], "claude:sess-1");

    // A prior marker enables ordinary shell activity, even for path arguments.
    for prefix in ["exactory math", "exactory-math"] {
        for operation in [
            "skill-dir",
            "check-problem demo",
            "status demo",
            "budget demo",
            "audit",
            "task list demo",
            "search status",
            "search guard-status",
            "search next",
            "search strategy-context",
            "search review-packet",
            "search audit",
        ] {
            let cmd = format!("{prefix} --verbose --workspace . --attack-root=attack {operation}");
            record(&cmd);
            assert_eq!(fs::read_to_string(&log)?, log_raw, "{cmd}");
        }
        record(&format!("{prefix} audit --markdown attack/demo/notes.md"));
        record(&format!("{prefix} --workspace-root=attack/demo skill-dir"));
        record(&format!(
            "{prefix} search review-packet --spec attack/demo/spec.json"
        ));
        assert_eq!(fs::read_to_string(&log)?, log_raw);
    }
    record("exactory math audit --markdown attack/demo/a.md && ls attack/demo/b.md");
    record("exactory-math status demo; exactory math journal add demo --file moves.json");
    record("exactory math search begin demo && exactory-math audit");
    let entries = fs::read_to_string(&log)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()?;
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[1]["target"], "b.md");
    assert_eq!(entries[1]["harness_command"], false);
    assert_eq!(entries[2]["harness_command"], true);
    assert_eq!(entries[3]["harness_command"], true);

    // In-process SessionStart resume-attack returns [math-solver] context.
    let resume_in = json!({ "cwd": ws.path(), "session_id": "sess-1" }).to_string();
    let resume_resp = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::SessionStart,
        HookTarget::ResumeAttack,
        None,
        &resume_in,
    );
    let resume_json: Value = serde_json::from_str(
        resume_resp
            .stdout
            .as_deref()
            .ok_or("missing resume stdout")?,
    )?;
    let ctx = resume_json["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .ok_or("missing additionalContext")?;
    assert!(ctx.contains("[math-solver]"));

    // In-process Stop continue-attack blocks with [math-solver] and records stop event.
    let stop_in = json!({
        "cwd": ws.path(),
        "session_id": "sess-1",
        "stop_hook_active": false
    })
    .to_string();
    let stop_resp = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::Stop,
        HookTarget::ContinueAttack,
        None,
        &stop_in,
    );
    let stop_json: Value =
        serde_json::from_str(stop_resp.stdout.as_deref().ok_or("missing stop stdout")?)?;
    assert_eq!(stop_json["decision"], "block");
    check_diagnostic(
        &stop_resp,
        PluginHost::Claude,
        HookEvent::Stop,
        HookTarget::ContinueAttack,
        "controller_decision",
    )?;
    Ok(())
}

fn plugin_fixture() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let repo = tempdir()?;
    for dir in [".claude-plugin", ".codex-plugin", ".antigravity-plugin"] {
        fs::create_dir_all(repo.path().join(dir))?;
        fs::write(
            repo.path().join(dir).join("plugin.json"),
            format!(r#"{{"name":"exactory","version":"{CLI_VERSION_STR}"}}"#),
        )?;
    }
    let skill_dir = repo.path().join("skills/demo-skill");
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-skill\ndescription: Run the demo workflow.\n---\n\nBody.\n",
    )?;

    let bin = repo.path().join("bin");
    fs::create_dir(&bin)?;
    for name in ["exactory", "exactory-hook"] {
        fs::write(bin.join(name), b"#!/bin/sh\nexit 0\n")?;
        #[cfg(unix)]
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755))?;
    }
    fs::write(bin.join("_resolve_exactory.sh"), b"# helper\n")?;
    Ok(repo)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn installer_handles_a_leading_dash_and_colon_in_the_temp_path() -> Result<(), Box<dyn Error>> {
    use std::process::Command;

    let ws = tempdir()?;
    let root = ws.path();
    fs::write(root.join("exactory"), "local release")?;
    let archive = root.join("release.tar.gz");
    let status = Command::new("tar")
        .current_dir(root)
        .args(["-czf", "release.tar.gz", "exactory"])
        .status()?;
    assert!(status.success());
    // Serve a local release and force the same relative temp path on both platforms.
    for (name, script) in [
        (
            "mktemp",
            r#"if [ "$1" != -d ]; then exec /usr/bin/mktemp "$@"; fi
mkdir -p -- "$TMPDIR/download"
echo "$TMPDIR/download""#,
        ),
        (
            "curl",
            r#"while [ "$1" != -o ]; do shift; done
case "$2" in
    *.tar.gz)
        cp release.tar.gz "./$2"
        printf '%s  %s\n' "$DIGEST" "${2##*/}" > "$TMPDIR/download/SHA256SUMS"
        ;;
esac"#,
        ),
    ] {
        let path = root.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n"))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    let output = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install.sh"))
        .args(["--dest", "installed"])
        .current_dir(root)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .env("TMPDIR", "-cache:local")
        .env("DIGEST", compute_sha256_hex(&fs::read(archive)?))
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(root.join("installed/exactory"))?,
        "local release"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejects_launcher_mode_drift_without_changing_files() -> Result<(), Box<dyn Error>> {
    let repo = plugin_fixture()?;
    generate_plugin_files(repo.path(), false)?;
    let bin = repo.path().join("bin");
    for name in ["exactory", "exactory-hook", "exactory-review"] {
        let path = bin.join(name);
        for mode in [0o644, 0o700, 0o754, 0o777] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
            assert!(
                generate_plugin_files(repo.path(), true).is_err(),
                "check accepted {name} with mode {mode:o}"
            );
            if name != "exactory-review" {
                assert!(generate_plugin_files(repo.path(), false).is_err());
            }
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, mode);
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        generate_plugin_files(repo.path(), true)?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn preflights_both_launchers_before_writing_wrappers() -> Result<(), Box<dyn Error>> {
    for name in ["exactory", "exactory-hook"] {
        let repo = plugin_fixture()?;
        let bin = repo.path().join("bin");
        let path = bin.join(name);
        fs::rename(&path, bin.join("original"))?;
        assert!(generate_plugin_files(repo.path(), false).is_err());
        symlink("original", &path)?;
        assert!(generate_plugin_files(repo.path(), false).is_err());
        assert!(fs::symlink_metadata(&path)?.is_symlink());
        assert!(!bin.join("exactory-check").try_exists()?);
    }
    Ok(())
}

#[test]
fn generates_and_checks_all_host_manifests_and_codex_skills() -> Result<(), Box<dyn Error>> {
    let repo = plugin_fixture()?;
    let bin = repo.path().join("bin");
    let launcher = fs::read(bin.join("exactory"))?;
    #[cfg(unix)]
    symlink("exactory", bin.join("exactory-math"))?;
    let generated = generate_plugin_files(repo.path(), false)?;
    assert_eq!(generated.len(), 13);
    for suffix in [
        "check", "cohort", "derive", "draft", "lab", "math", "problem", "research", "review",
    ] {
        let path = bin.join(format!("exactory-{suffix}"));
        assert!(generated.contains(&path));
        let metadata = fs::symlink_metadata(&path)?;
        assert!(metadata.is_file());
        assert_eq!(fs::read(&path)?, launcher);
        #[cfg(unix)]
        assert_eq!(metadata.permissions().mode() & 0o777, 0o755);
    }
    assert!(repo.path().join("hooks/hooks.json").is_file());
    assert!(repo.path().join("codex/hooks.json").is_file());
    assert!(repo.path().join("hooks.json").is_file());
    assert!(
        repo.path()
            .join("codex/skills/demo-skill/SKILL.md")
            .is_file()
    );

    // Zero python3 references in any generated hook manifest.
    for rel in ["hooks/hooks.json", "codex/hooks.json", "hooks.json"] {
        let content = fs::read_to_string(repo.path().join(rel))?;
        assert!(!content.contains("python3"), "{rel} must not call python3");
        assert!(content.contains("exactory-hook"));
    }

    // Checking even a fresh tree must not replace any of its files.
    #[cfg(unix)]
    let inodes = || {
        generated
            .iter()
            .map(|path| {
                use std::os::unix::fs::MetadataExt;
                fs::symlink_metadata(path).map(|meta| meta.ino())
            })
            .collect::<Result<Vec<_>, _>>()
    };
    #[cfg(unix)]
    let before_check = inodes()?;
    assert_eq!(generate_plugin_files(repo.path(), true)?, generated);
    #[cfg(unix)]
    assert_eq!(before_check, inodes()?);

    let snapshot = || {
        generated
            .iter()
            .map(fs::read)
            .collect::<Result<Vec<_>, _>>()
    };
    let before = snapshot()?;
    assert_eq!(generate_plugin_files(repo.path(), false)?, generated);
    assert_eq!(before, snapshot()?);
    let wrapper = bin.join("exactory-review");
    for name in [
        "exactory",
        "exactory-hook",
        "_resolve_exactory.sh",
        "exactory-review",
    ] {
        let source = bin.join(name);
        let backup = bin.join("backup");
        fs::rename(&source, &backup)?;
        assert!(generate_plugin_files(repo.path(), true).is_err());
        assert!(!source.exists());
        fs::rename(&backup, source)?;
    }
    fs::write(&wrapper, b"drift")?;
    assert!(generate_plugin_files(repo.path(), true).is_err());
    assert_eq!(fs::read(&wrapper)?, b"drift");
    generate_plugin_files(repo.path(), false)?;
    #[cfg(unix)]
    {
        fs::remove_file(&wrapper)?;
        symlink("exactory", &wrapper)?;
        assert!(generate_plugin_files(repo.path(), true).is_err());
        assert!(fs::symlink_metadata(&wrapper)?.is_symlink());
        generate_plugin_files(repo.path(), false)?;
        assert!(fs::symlink_metadata(&wrapper)?.is_file());
        fs::remove_file(&wrapper)?;
        symlink("_resolve_exactory.sh", &wrapper)?;
        assert!(generate_plugin_files(repo.path(), false).is_err());
        assert_eq!(fs::read_link(&wrapper)?, Path::new("_resolve_exactory.sh"));
        fs::remove_file(&wrapper)?;
        generate_plugin_files(repo.path(), false)?;
    }
    assert_eq!(before, snapshot()?);

    // Drift fails --check.
    fs::write(repo.path().join("hooks.json"), "{}\n")?;
    assert!(generate_plugin_files(repo.path(), true).is_err());
    let _ = generate_plugin_files(repo.path(), false)?;

    // Extra stale Codex wrapper fails --check.
    let stale_dir = repo.path().join("codex/skills/obsolete");
    fs::create_dir_all(&stale_dir)?;
    fs::write(stale_dir.join("SKILL.md"), "stale\n")?;
    assert!(generate_plugin_files(repo.path(), true).is_err());
    fs::remove_dir_all(&stale_dir)?;

    // Manifest version mismatch fails --check.
    fs::write(
        repo.path().join(".claude-plugin/plugin.json"),
        r#"{"name":"exactory","version":"0.0.0"}"#,
    )?;
    assert!(generate_plugin_files(repo.path(), true).is_err());
    Ok(())
}

#[test]
fn blocks_security_review_shell_path_symlink_and_comment_bypasses() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let attack_root = make_managed_search_root(ws.path())?;
    let attack_ws = attack_root.join("demo");
    fs::create_dir_all(attack_ws.join("units/1"))?;
    fs::write(attack_ws.join("problem.json"), b"{}")?;
    fs::write(attack_ws.join("journal.jsonl"), b"")?;

    // Finding #1: malicious export PATH prefix must not be stripped.
    let path_bypass = evaluate_pre_tool_gate(
        ws.path(),
        &ToolAction::RunCommand {
            command: "export PATH=x && rm -rf attack/.search && y=:\"$PATH\"; ls".into(),
        },
    );
    assert!(matches!(path_bypass, GateDecision::Deny { .. }));

    // Finding #7: globs, braces, sed w-command, directory targets, and local ./exactory.
    let managed_bypasses = [
        "rm attack/.searc?/tree.json",
        "rm attack/demo/journal.json?",
        "rm attack/demo/journal.{jsonl,bak}",
        "sed -n 'w attack/.search/tree.json' attack/demo/problem.json",
        "cp /tmp/check-unit.json attack/demo/units/1",
        "rm -r attack/demo/units",
        "mv -tattack/demo/units /tmp/FINISHED.json",
        "./exactory math status demo",
    ];
    for cmd in managed_bypasses {
        let decision = evaluate_pre_tool_gate(
            ws.path(),
            &ToolAction::RunCommand {
                command: cmd.into(),
            },
        );
        assert!(
            matches!(decision, GateDecision::Deny { .. }),
            "expected managed deny for: {cmd}"
        );
    }

    // Finding #8 & #9: wrapper option args with heredoc, subshell tee, sh -ce, rm .exactory.
    init_study_workspace(ws.path(), "sec-study", None)?;
    let exp_bypasses = [
        "timeout 10s ./run.sh <<'EOF'\nsudo id\nEOF",
        "env -u FOO $'\\x62\\x61\\x73\\x68' <<'EOF'\nsudo id\nEOF",
        "(tee .exactory/study.json)",
        "env -i tee .exactory/study.json",
        "sh -ce 'echo x > .exactory/study.json'",
        "rm .exactory/study.json",
    ];
    for cmd in exp_bypasses {
        let decision = evaluate_experiment_exec_gate(ws.path(), cmd);
        assert!(
            matches!(decision, GateDecision::Deny { .. }),
            "expected experiment deny for: {cmd}"
        );
    }

    // Finding #10: apostrophe inside shell comment must not disable guards or block echo ok.
    assert_eq!(
        evaluate_experiment_exec_gate(ws.path(), "echo ok # don't fail"),
        GateDecision::Allow
    );
    assert!(matches!(
        evaluate_decision_log_gate(ws.path(), "exactory-lab state set --status done # don't"),
        GateDecision::Deny { .. }
    ));

    // Finding #17: second segment of compound command is still checked.
    exactory_core::lab::append_decision(
        ws.path(),
        "proceed",
        "initiate ok",
        Some("initiate"),
        "",
        false,
    )?;
    assert!(matches!(
        evaluate_decision_log_gate(
            ws.path(),
            "exactory-lab state set --stage initiate --status done && exactory-lab state set --stage experiment --status done",
        ),
        GateDecision::Deny { .. }
    ));

    // Finding #20: zsh glob qualifier parentheses rejected in read-only fallback.
    assert!(!exactory_core::gates::is_read_only_fallback_action(
        &ToolAction::RunCommand {
            command: "ls /tmp(e:'id':)".into(),
        }
    ));

    // Finding #6: symlink parent followed by `..` resolves to actual kernel destination.
    #[cfg(unix)]
    {
        fs::create_dir_all(ws.path().join(".exactory/sub"))?;
        fs::create_dir_all(ws.path().join("safe"))?;
        symlink(ws.path().join(".exactory/sub"), ws.path().join("safe/link"))?;
        let traversal = ws.path().join("safe/link/../study.json");
        assert!(matches!(
            evaluate_pre_tool_gate(ws.path(), &ToolAction::WriteFile { path: traversal }),
            GateDecision::Deny { .. }
        ));
    }

    // Finding #12: duplicate Stop delivery_id is idempotent and does not double-increment.
    let stop_payload = json!({
        "cwd": ws.path(),
        "session_id": "sess-1",
        "delivery_id": "deliv-123",
        "stop_hook_active": true
    })
    .to_string();
    let r1 = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::Stop,
        HookTarget::ContinueAttack,
        None,
        &stop_payload,
    );
    let r2 = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::Stop,
        HookTarget::ContinueAttack,
        None,
        &stop_payload,
    );
    assert_eq!(r1.stdout, r2.stdout);

    // Finding #21: non-string CommandLine fails closed on Antigravity PreToolUse.
    let non_str = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::PreToolUse,
        HookTarget::GuardAttackFiles,
        None,
        &json!({
            "cwd": ws.path(),
            "toolCall": { "name": "run_command", "args": { "CommandLine": 42 } }
        })
        .to_string(),
    );
    assert_eq!(non_str.exit_code, 0);
    let non_str_json: Value =
        serde_json::from_str(non_str.stdout.as_deref().ok_or("missing stdout")?)?;
    assert_eq!(non_str_json["decision"], "deny");

    // Finding #29: Claude SessionStart message points to README.md, not codex/README.md.
    let claude_start = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::SessionStart,
        HookTarget::SessionStart,
        Some(ws.path()),
        "{}",
    );
    let claude_text = claude_start.stdout.ok_or("missing claude start")?;
    assert!(!claude_text.contains("codex/README.md"));
    Ok(())
}

#[test]
fn allows_host_plan_transition_and_ui_control_tools_through_guard_attack_files()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let managed = make_managed_search_root(ws.path())?;
    let protected_args = json!({
        "plan": "Inspect .exactory/study.json, attack/.search/tree.json, and final/report.md"
    });

    // Antigravity: allow plan-mode and UI control tools with protected-path args, null/omitted args, and inside managed root.
    for name in [
        "enter_plan_mode",
        "exit_plan_mode",
        "ask_question",
        "update_steps",
    ] {
        for payload in [
            json!({
                "cwd": ws.path(),
                "conversationId": "conv-plan",
                "hookEventName": "PreToolUse",
                "toolCall": { "name": name, "args": protected_args }
            }),
            json!({
                "cwd": managed,
                "conversationId": "conv-plan",
                "hookEventName": "PreToolUse",
                "toolCall": { "name": name, "args": Value::Null }
            }),
            json!({
                "cwd": managed,
                "conversationId": "conv-plan",
                "hookEventName": "PreToolUse",
                "toolCall": { "name": name }
            }),
        ] {
            let response = execute_plugin_hook(
                PluginHost::Antigravity,
                HookEvent::PreToolUse,
                HookTarget::GuardAttackFiles,
                None,
                &payload.to_string(),
            );
            assert_eq!(response.exit_code, 0, "antigravity {name} {payload}");
            assert!(
                response.stderr.is_none(),
                "unexpected stderr for {name}: {:?}",
                response.stderr
            );
            assert_eq!(
                serde_json::from_str::<Value>(
                    response.stdout.as_deref().ok_or("missing allow stdout")?
                )?,
                json!({"decision": "allow"}),
                "expected allow for antigravity {name}"
            );
        }
    }

    // Claude Code: allow plan-mode, question, and session task/todo tools.
    for name in [
        "EnterPlanMode",
        "ExitPlanMode",
        "AskUserQuestion",
        "TodoRead",
        "TodoWrite",
        "TaskCreate",
        "TaskUpdate",
        "TaskList",
        "TaskGet",
    ] {
        for cwd in [ws.path(), managed.as_path()] {
            let payload = json!({
                "cwd": cwd,
                "hook_event_name": "PreToolUse",
                "tool_name": name,
                "tool_input": protected_args
            });
            let response = execute_plugin_hook(
                PluginHost::Claude,
                HookEvent::PreToolUse,
                HookTarget::GuardAttackFiles,
                None,
                &payload.to_string(),
            );
            assert_eq!(response.exit_code, 0, "claude {name}");
            assert!(
                response.stdout.is_none() && response.stderr.is_none(),
                "expected allow for claude {name}: {response:?}"
            );
        }
    }

    // Codex: allow update_plan and request_user_input (both bare and functions.* forms).
    for name in [
        "update_plan",
        "functions.update_plan",
        "request_user_input",
        "functions.request_user_input",
    ] {
        for cwd in [ws.path(), managed.as_path()] {
            let payload = json!({
                "cwd": cwd,
                "hook_event_name": "PreToolUse",
                "tool_name": name,
                "tool_input": protected_args
            });
            let response = execute_plugin_hook(
                PluginHost::Codex,
                HookEvent::PreToolUse,
                HookTarget::GuardAttackFiles,
                None,
                &payload.to_string(),
            );
            assert_eq!(response.exit_code, 0, "codex {name}");
            assert!(
                response.stdout.is_none() && response.stderr.is_none(),
                "expected allow for codex {name}: {response:?}"
            );
        }
    }

    // Negative fail-closed cases stay denied on all three hosts.
    for name in [
        "manage_task",
        "call_mcp_tool",
        "invoke_subagent",
        "run_workflow",
        "CustomPatchTool",
    ] {
        let diag = check_pre_tool_denial(
            PluginHost::Antigravity,
            HookTarget::GuardAttackFiles,
            json!({
                "cwd": ws.path(),
                "toolCall": { "name": name, "args": protected_args }
            }),
            "policy_denial",
        )?;
        assert_eq!(diag["rule"], "guard-attack-files");
    }
    for (host, name) in [
        (PluginHost::Claude, "Skill"),
        (PluginHost::Claude, "Agent"),
        (PluginHost::Claude, "CustomPatchTool"),
        (PluginHost::Codex, "CustomPatchTool"),
    ] {
        let diag = check_pre_tool_denial(
            host,
            HookTarget::GuardAttackFiles,
            json!({
                "cwd": ws.path(),
                "tool_name": name,
                "tool_input": protected_args
            }),
            "policy_denial",
        )?;
        assert_eq!(diag["rule"], "guard-attack-files");
    }
    Ok(())
}
