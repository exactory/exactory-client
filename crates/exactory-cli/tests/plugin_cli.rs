use std::error::Error;
use std::fs;

use assert_cmd::Command;
use serde_json::{Value, json};
use tempfile::tempdir;

fn make_exactory_cmd() -> Result<Command, Box<dyn Error>> {
    Ok(Command::new(assert_cmd::cargo::cargo_bin!("exactory")))
}

#[test]
fn dispatches_plugin_hook_for_claude_codex_and_antigravity() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;

    let ag_out = make_exactory_cmd()?
        .args([
            "plugin",
            "hook",
            "--host",
            "antigravity",
            "--event",
            "pre-tool-use",
            "guard-experiment-exec",
        ])
        .write_stdin(
            json!({
                "cwd": ws.path(),
                "toolCall": { "name": "run_command", "args": { "CommandLine": "echo hi" } }
            })
            .to_string(),
        )
        .output()?;
    assert!(ag_out.status.success());
    let parsed: Value = serde_json::from_slice(&ag_out.stdout)?;
    assert_eq!(parsed, json!({"decision": "allow"}));

    let codex_start = make_exactory_cmd()?
        .args([
            "plugin",
            "hook",
            "--host",
            "codex",
            "--event",
            "session-start",
            "--plugin-root",
            ws.path().to_str().ok_or("non-utf8 tempdir")?,
            "session-start",
        ])
        .write_stdin("{}")
        .output()?;
    assert!(codex_start.status.success());
    let codex_json: Value = serde_json::from_slice(&codex_start.stdout)?;
    let ctx = codex_json["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .ok_or("missing codex context")?;
    assert!(ctx.contains("codex/README.md"));
    Ok(())
}

#[test]
fn supports_multicall_env_alias_and_relocated_research_commands() -> Result<(), Box<dyn Error>> {
    let check_out = make_exactory_cmd()?
        .env("EXACTORY_INVOKED_AS", "exactory-check")
        .arg("--help")
        .output()?;
    assert!(check_out.status.success());
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(check_stdout.contains("lookup"));

    let review_out = make_exactory_cmd()?
        .env("EXACTORY_INVOKED_AS", "exactory-research")
        .args(["review-series", "--help"])
        .output()?;
    assert!(review_out.status.success());
    let review_stdout = String::from_utf8_lossy(&review_out.stdout);
    assert!(review_stdout.contains("assignment"));

    let problem_out = make_exactory_cmd()?
        .env("EXACTORY_INVOKED_AS", "exactory-research")
        .args(["problem-init", "--help"])
        .output()?;
    assert!(problem_out.status.success());

    let cohort_out = make_exactory_cmd()?
        .env("EXACTORY_INVOKED_AS", "exactory-research")
        .args(["collect", "--help"])
        .output()?;
    assert!(cohort_out.status.success());

    let plugin_root = tempdir()?;
    let skill_dir = plugin_root.path().join("skills/math-solver");
    fs::create_dir_all(&skill_dir)?;
    let math_dir_out = make_exactory_cmd()?
        .env("EXACTORY_PLUGIN_ROOT", plugin_root.path())
        .env("EXACTORY_INVOKED_AS", "exactory-math")
        .arg("skill-dir")
        .output()?;
    assert!(math_dir_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&math_dir_out.stdout).trim(),
        skill_dir.display().to_string()
    );
    Ok(())
}

#[test]
fn accepts_trailing_workspace_and_legacy_flag_aliases() -> Result<(), Box<dyn Error>> {
    let status_out = make_exactory_cmd()?
        .args(["research", "status", "--summary", "--help"])
        .output()?;
    assert!(status_out.status.success());

    let next_out = make_exactory_cmd()?
        .args(["research", "next", "--summary", "--help"])
        .output()?;
    assert!(next_out.status.success());

    let record_out = make_exactory_cmd()?
        .args(["research", "record-check", "--workspace", "/tmp", "--help"])
        .output()?;
    assert!(record_out.status.success());

    let series_out = make_exactory_cmd()?
        .args([
            "review",
            "series",
            "--assignment",
            "asgn-1",
            "--workspace",
            "/tmp",
            "--help",
        ])
        .output()?;
    assert!(series_out.status.success());

    let pop_out = make_exactory_cmd()?
        .args([
            "research",
            "population-query",
            "--terms",
            "a",
            "b",
            "--help",
        ])
        .output()?;
    assert!(pop_out.status.success());
    Ok(())
}

#[test]
fn handles_invalid_utf8_stdin_fail_closed_and_ignores_inherited_alias_on_plugin()
-> Result<(), Box<dyn Error>> {
    // Finding #13: invalid UTF-8 stdin returns Antigravity exit-0 deny JSON.
    let bad_utf8 = make_exactory_cmd()?
        .args([
            "plugin",
            "hook",
            "--host",
            "antigravity",
            "--event",
            "pre-tool-use",
            "guard-attack-files",
        ])
        .write_stdin(vec![0xff_u8, 0xfe_u8])
        .output()?;
    assert!(bad_utf8.status.success());
    let parsed: Value = serde_json::from_slice(&bad_utf8.stdout)?;
    assert_eq!(parsed["decision"], "deny");

    // Finding #13: invalid UTF-8 on Claude PreToolUse denies cleanly with JSON.
    let claude_bad_utf8 = make_exactory_cmd()?
        .args([
            "plugin",
            "hook",
            "--host",
            "claude",
            "--event",
            "pre-tool-use",
            "guard-attack-files",
        ])
        .write_stdin(vec![0xff_u8, 0xfe_u8])
        .output()?;
    assert!(claude_bad_utf8.status.success());
    let claude_parsed: Value = serde_json::from_slice(&claude_bad_utf8.stdout)?;
    assert_eq!(
        claude_parsed["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );

    // Finding #5: explicit `plugin` command is not hijacked by inherited EXACTORY_INVOKED_AS.
    let ws = tempdir()?;
    let hook_with_alias = make_exactory_cmd()?
        .env("EXACTORY_INVOKED_AS", "exactory-lab")
        .args([
            "plugin",
            "hook",
            "--host",
            "antigravity",
            "--event",
            "pre-tool-use",
            "guard-experiment-exec",
        ])
        .write_stdin(
            json!({
                "cwd": ws.path(),
                "toolCall": { "name": "run_command", "args": { "CommandLine": "echo ok" } }
            })
            .to_string(),
        )
        .output()?;
    assert!(hook_with_alias.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&hook_with_alias.stdout)?,
        json!({"decision": "allow"})
    );

    // Finding #13: invalid UTF-8 on Claude PreToolUse denies cleanly with JSON.
    let claude_bad_utf8 = make_exactory_cmd()?
        .args([
            "plugin",
            "hook",
            "--host",
            "claude",
            "--event",
            "pre-tool-use",
            "guard-attack-files",
        ])
        .write_stdin(vec![0xff_u8, 0xfe_u8])
        .output()?;
    assert!(claude_bad_utf8.status.success());
    let claude_parsed: Value = serde_json::from_slice(&claude_bad_utf8.stdout)?;
    assert_eq!(
        claude_parsed["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );

    // Finding #23: leading --verbose and --workspace preserve relocation for exactory-research.
    let relocated = make_exactory_cmd()?
        .env("EXACTORY_INVOKED_AS", "exactory-research")
        .args([
            "--verbose",
            "--workspace",
            "/tmp",
            "review-series",
            "--help",
        ])
        .output()?;
    assert!(relocated.status.success());

    // Finding #30: `math skill-dir` succeeds synchronously without a valid EXACTORY_API_URL.
    let plugin_root = tempdir()?;
    let skill_dir = plugin_root.path().join("skills/math-solver");
    fs::create_dir_all(&skill_dir)?;
    let offline_dir = make_exactory_cmd()?
        .env("EXACTORY_API_URL", "not-a-valid-url")
        .env("EXACTORY_PLUGIN_ROOT", plugin_root.path())
        .args(["math", "skill-dir"])
        .output()?;
    assert!(offline_dir.status.success());
    assert_eq!(
        String::from_utf8_lossy(&offline_dir.stdout).trim(),
        skill_dir.display().to_string()
    );
    Ok(())
}
