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
fn records_attack_activity_and_runs_in_process_math_resume_and_stop() -> Result<(), Box<dyn Error>>
{
    let ws = tempdir()?;
    let _attack_root = make_managed_search_root(ws.path())?;
    let attack_ws = ws.path().join("attack/demo");
    fs::create_dir_all(&attack_ws)?;
    fs::write(attack_ws.join("problem.json"), b"{}")?;

    // Non-harness Bash command before any harness command is ignored.
    let pre_bash = json!({
        "cwd": ws.path(),
        "session_id": "sess-1",
        "tool_name": "Bash",
        "tool_input": { "command": "ls attack/demo" }
    })
    .to_string();
    let _ = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::PostToolUse,
        HookTarget::RecordAttackActivity,
        None,
        &pre_bash,
    );
    assert!(!attack_ws.join("activity.jsonl").exists());

    // Harness command with --check leaves no entry.
    let check_bash = json!({
        "cwd": ws.path(),
        "session_id": "sess-1",
        "tool_name": "Bash",
        "tool_input": { "command": "exactory-math status demo --check" }
    })
    .to_string();
    let _ = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::PostToolUse,
        HookTarget::RecordAttackActivity,
        None,
        &check_bash,
    );
    assert!(!attack_ws.join("activity.jsonl").exists());

    // Real harness command records entry; failed response is skipped.
    let harness_bash = json!({
        "cwd": ws.path(),
        "session_id": "sess-1",
        "tool_name": "Bash",
        "tool_input": { "command": "exactory-math status demo" }
    })
    .to_string();
    let _ = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::PostToolUse,
        HookTarget::RecordAttackActivity,
        None,
        &harness_bash,
    );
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
    Ok(())
}

#[test]
fn generates_and_checks_all_host_manifests_and_codex_skills() -> Result<(), Box<dyn Error>> {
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

    let generated = generate_plugin_files(repo.path(), false)?;
    assert_eq!(generated.len(), 4);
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

    // Fresh tree passes --check.
    let _ = generate_plugin_files(repo.path(), true)?;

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
