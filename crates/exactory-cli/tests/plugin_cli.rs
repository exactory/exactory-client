use std::error::Error;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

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

const HOSTS: [&str; 3] = ["codex", "claude", "antigravity"];

fn build_hook_args<'a>(host: &'a str, event: &'a str, target: &'a str) -> [&'a str; 7] {
    ["plugin", "hook", "--host", host, "--event", event, target]
}

fn check_hook_diagnostic(
    out: &std::process::Output,
    host: &str,
    class: &str,
) -> Result<Value, Box<dyn Error>> {
    let raw = std::str::from_utf8(&out.stderr)?;
    assert!(raw.len() < 1024);
    assert_eq!(raw.lines().count(), 1);
    assert!(!raw.contains("PRIVATE") && !raw.contains('/'));
    let diagnostic: Value = serde_json::from_str(raw)?;
    assert_eq!(diagnostic["component"], "exactory-hook");
    assert_eq!(diagnostic["classification"], class);
    assert_eq!(diagnostic["host"], host);
    assert_eq!(diagnostic["exit_code"], json!(out.status.code()));
    Ok(diagnostic)
}

fn check_host_denial(out: &std::process::Output, host: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(out.status.code(), Some(0));
    let body: Value = serde_json::from_slice(&out.stdout)?;
    if host == "antigravity" {
        assert_eq!(body["decision"], "deny");
    } else {
        assert_eq!(body["hookSpecificOutput"]["permissionDecision"], "deny");
    }
    assert!(body.get("component").is_none());
    Ok(())
}

fn build_write_input() -> String {
    json!({
        "tool_name":"Write", "tool_input":{"file_path":".exactory/PRIVATE"},
        "toolCall":{"name":"write_file","args":{"Path":".exactory/PRIVATE"}},
        "session_id":"PRIVATE", "conversationId":"PRIVATE"
    })
    .to_string()
}

#[test]
fn emits_only_protocol_json_and_a_single_redacted_diagnostic() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let hook = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin/exactory-hook");
    #[cfg(unix)]
    let failed_native = {
        let path = ws.path().join("failed-native");
        fs::write(
            &path,
            r#"#!/bin/sh
echo '{"component":"exactory-hook","classification":"process_error","exit_code":1}' >&2
exit 1
"#,
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        path
    };
    for host in HOSTS {
        #[cfg(unix)]
        {
            let output = Command::new(&hook)
                .env("EXACTORY_BIN", &failed_native)
                .args([host, "pre-tool-use", "guard-attack-files"])
                .write_stdin(build_write_input())
                .output()?;
            if host == "antigravity" {
                check_host_denial(&output, host)?;
            } else {
                assert_eq!(output.status.code(), Some(2));
                assert!(output.stdout.is_empty());
            }
            let diagnostic = check_hook_diagnostic(&output, host, "process_error")?;
            assert_eq!(diagnostic["process_exit_code"], 1);
        }
        for wrapper in [false, true] {
            let mut cmd = if wrapper {
                let mut cmd = Command::new(&hook);
                cmd.env("EXACTORY_BIN", assert_cmd::cargo::cargo_bin!("exactory"))
                    .args([host, "pre-tool-use", "guard-attack-files"]);
                cmd
            } else {
                let mut cmd = make_exactory_cmd()?;
                cmd.args(build_hook_args(host, "pre-tool-use", "guard-attack-files"));
                cmd
            };
            let output = cmd
                .current_dir(ws.path())
                .env("EXACTORY_API_URL", "PRIVATE")
                .write_stdin(build_write_input())
                .output()?;
            check_host_denial(&output, host)?;
            let diagnostic = check_hook_diagnostic(&output, host, "policy_denial")?;
            assert_eq!(diagnostic["rule"], "guard-workspace-state");
            assert_eq!(diagnostic["event"], "PreToolUse");
            assert_eq!(diagnostic["target"], "guard-attack-files");
        }
    }
    Ok(())
}

#[test]
fn rejects_invalid_hook_inputs_on_all_hosts() -> Result<(), Box<dyn Error>> {
    for host in HOSTS {
        for input in [
            vec![],
            b"{PRIVATE".to_vec(),
            b"[]".to_vec(),
            vec![0xff],
            vec![b' '; 16 * 1024 * 1024 + 1],
        ] {
            let out = make_exactory_cmd()?
                .args(build_hook_args(host, "pre-tool-use", "guard-attack-files"))
                .write_stdin(input)
                .output()?;
            if host == "codex" {
                assert_eq!(out.status.code(), Some(2));
                assert!(out.stdout.is_empty());
            } else {
                check_host_denial(&out, host)?;
            }
            check_hook_diagnostic(&out, host, "invalid_input")?;
        }
        for (target, input) in [
            ("session-start", build_write_input()),
            (
                "guard-attack-files",
                json!({"tool_name":"Bash","toolCall":{"name":"run_command"}}).to_string(),
            ),
            (
                "enforce-unit-flow",
                json!({"tool_name":"Edit","toolCall":{"name":"edit_file"}}).to_string(),
            ),
        ] {
            let out = make_exactory_cmd()?
                .args(build_hook_args(host, "pre-tool-use", target))
                .write_stdin(input)
                .output()?;
            check_host_denial(&out, host)?;
            check_hook_diagnostic(&out, host, "invalid_input")?;
        }
    }
    Ok(())
}

#[test]
fn redacts_invalid_autopilot_configuration() -> Result<(), Box<dyn Error>> {
    for host in HOSTS {
        let output = make_exactory_cmd()?
            .args(build_hook_args(host, "stop", "continue-autopilot"))
            .env("EXACTORY_AUTOPILOT_MAX", "PRIVATE/path\nPRIVATE")
            .write_stdin("{}")
            .output()?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        check_hook_diagnostic(&output, host, "invalid_input")?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejects_non_unicode_hook_arguments_without_panicking() -> Result<(), Box<dyn Error>> {
    use std::os::unix::ffi::OsStringExt;
    for host in HOSTS {
        let out = make_exactory_cmd()?
            .args(build_hook_args(host, "pre-tool-use", "guard-attack-files"))
            .arg("--plugin-root")
            .arg(std::ffi::OsString::from_vec(b"PRIVATE\xff".to_vec()))
            .write_stdin(build_write_input())
            .output()?;
        assert_ne!(out.status.code(), Some(101));
        if out.status.success() {
            check_host_denial(&out, host)?;
        } else {
            assert!(out.stdout.is_empty());
        }
        check_hook_diagnostic(&out, host, "invalid_input")?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn fails_on_undelivered_denials_and_still_denies_when_stderr_is_closed()
-> Result<(), Box<dyn Error>> {
    use std::io::Write;
    use std::process::Stdio;
    let ws = tempdir()?;
    for host in HOSTS {
        for close_stdout in [true, false] {
            let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin!("exactory"))
                .current_dir(ws.path())
                .args(build_hook_args(host, "pre-tool-use", "guard-attack-files"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            // Close the reader before sending stdin so the child cannot win the race.
            if close_stdout {
                drop(child.stdout.take());
            } else {
                drop(child.stderr.take());
            }
            child
                .stdin
                .take()
                .ok_or("missing stdin")?
                .write_all(build_write_input().as_bytes())?;
            let output = child.wait_with_output()?;
            if close_stdout {
                assert_eq!(output.status.code(), Some(2));
                check_hook_diagnostic(&output, host, "output_error")?;
            } else {
                check_host_denial(&output, host)?;
            }
        }
    }
    Ok(())
}

#[test]
fn generates_and_checks_twenty_nine_files_without_touching_checkout() -> Result<(), Box<dyn Error>>
{
    let repo = tempdir()?;
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for path in [
        ".claude-plugin/plugin.json",
        ".codex-plugin/plugin.json",
        ".antigravity-plugin/plugin.json",
        "Cargo.toml",
        "bin/exactory",
        "bin/exactory-hook",
        "bin/_resolve_exactory.sh",
    ] {
        let dst = repo.path().join(path);
        fs::create_dir_all(dst.parent().ok_or("missing parent")?)?;
        fs::copy(source.join(path), dst)?;
    }
    #[cfg(unix)]
    let hook = repo.path().join("bin/exactory-hook");
    #[cfg(unix)]
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    for entry in fs::read_dir(source.join("skills"))? {
        let skill = entry?.path().join("SKILL.md");
        if skill.is_file() {
            let dst = repo.path().join(skill.strip_prefix(&source)?);
            fs::create_dir_all(dst.parent().ok_or("missing skill parent")?)?;
            fs::copy(skill, dst)?;
        }
    }
    for check in [false, true] {
        let mut cmd = make_exactory_cmd()?;
        cmd.args(["plugin", "generate", "--root"]).arg(repo.path());
        if check {
            cmd.arg("--check");
        }
        let output = cmd.output()?;
        assert!(output.status.success(), "{output:?}");
        let message = if check {
            "29 generated plugin files"
        } else {
            "generated 29 plugin files"
        };
        assert!(String::from_utf8(output.stdout)?.contains(message));
    }
    // Execute generated fallbacks with the hook launcher absent.
    #[cfg(unix)]
    fs::rename(&hook, repo.path().join("saved-hook"))?;
    #[cfg(unix)]
    for (host, path, key) in [
        ("antigravity", "hooks.json", "exactory"),
        ("codex", "codex/hooks.json", "hooks"),
        ("claude", "hooks/hooks.json", "hooks"),
    ] {
        let doc: Value = serde_json::from_slice(&fs::read(repo.path().join(path))?)?;
        let cmd = doc[key]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .ok_or("missing hook command")?;
        let output = std::process::Command::new("sh")
            .args(["-c", cmd])
            .current_dir(repo.path())
            .env("PLUGIN_ROOT", repo.path())
            .env("CLAUDE_PLUGIN_ROOT", repo.path())
            .output()?;
        if host == "antigravity" {
            check_host_denial(&output, host)?;
        } else {
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty());
        }
        check_hook_diagnostic(&output, host, "resolution_error")?;
    }
    #[cfg(unix)]
    fs::rename(repo.path().join("saved-hook"), hook)?;
    let wrapper = repo.path().join("bin/exactory-math");
    fs::remove_file(&wrapper)?;
    let failed = make_exactory_cmd()?
        .args(["plugin", "generate", "--check", "--root"])
        .arg(repo.path())
        .output()?;
    assert!(!failed.status.success());
    assert!(!wrapper.exists());
    Ok(())
}

#[test]
fn allows_antigravity_exit_plan_mode_via_hook_cli_and_denies_unsupported_tool()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let hook = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin/exactory-hook");
    let allow_payload = json!({
        "cwd": ws.path(),
        "conversationId": "conv-plan",
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "exit_plan_mode",
            "args": { "plan": "Review .exactory/study.json and final/report.md" }
        }
    })
    .to_string();

    for wrapper in [false, true] {
        let mut cmd = if wrapper {
            let mut cmd = Command::new(&hook);
            cmd.env("EXACTORY_BIN", assert_cmd::cargo::cargo_bin!("exactory"))
                .args(["antigravity", "pre-tool-use", "guard-attack-files"]);
            cmd
        } else {
            let mut cmd = make_exactory_cmd()?;
            cmd.args(build_hook_args(
                "antigravity",
                "pre-tool-use",
                "guard-attack-files",
            ));
            cmd
        };
        let out = cmd
            .current_dir(ws.path())
            .write_stdin(allow_payload.clone())
            .output()?;
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stderr.is_empty(), "unexpected stderr: {:?}", out.stderr);
        let parsed: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(parsed, json!({"decision": "allow"}));
    }

    let deny_payload = json!({
        "cwd": ws.path(),
        "conversationId": "conv-plan",
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "CustomPatchTool",
            "args": { "target": ".exactory/study.json" }
        }
    })
    .to_string();
    let denied = make_exactory_cmd()?
        .current_dir(ws.path())
        .args(build_hook_args(
            "antigravity",
            "pre-tool-use",
            "guard-attack-files",
        ))
        .write_stdin(deny_payload)
        .output()?;
    check_host_denial(&denied, "antigravity")?;
    let diagnostic = check_hook_diagnostic(&denied, "antigravity", "policy_denial")?;
    assert_eq!(diagnostic["rule"], "guard-attack-files");
    Ok(())
}
