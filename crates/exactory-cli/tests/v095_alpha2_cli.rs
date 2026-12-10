use std::error::Error;
use std::fs;
use std::path::Path;

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::{Value, json};
use tempfile::tempdir;

fn make_cli() -> Result<Command, Box<dyn Error>> {
    Ok(Command::cargo_bin("exactory")?)
}

fn write_json(path: &Path, val: &Value) -> Result<(), Box<dyn Error>> {
    fs::write(path, serde_json::to_vec_pretty(val)?)?;
    Ok(())
}

#[test]
fn review_probe_execute_uses_registered_route_and_rejects_provider_mismatch()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let route_file = ws.path().join("route-claude.json");
    write_json(
        &route_file,
        &json!({
            "id": "r-claude",
            "adapter": "claude_cli_v1",
            "model": "opus",
            "endpoint": "claude://local",
            "configuration": {}
        }),
    )?;
    make_cli()?
        .args([
            "research",
            "--workspace",
            ws.path().to_str().ok_or("utf8")?,
            "init",
        ])
        .assert()
        .success();
    make_cli()?
        .args([
            "review",
            "--workspace",
            ws.path().to_str().ok_or("utf8")?,
            "route",
            "--file",
            route_file.to_str().ok_or("utf8")?,
            "--request-id",
            "req-route",
        ])
        .assert()
        .success();

    // Even with OPENAI_API_KEY set, explicit conflicting --provider must fail without writing a probe.
    make_cli()?
        .env("OPENAI_API_KEY", "sk-proj-dummy-never-used")
        .args([
            "review",
            "--workspace",
            ws.path().to_str().ok_or("utf8")?,
            "probe",
            "--execute",
            "--route-id",
            "r-claude",
            "--id",
            "probe-mismatch",
            "--provider",
            "openai",
            "--request-id",
            "req-probe-mismatch",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("route_provider_mismatch"));

    let store_after: Value = serde_json::from_str(&fs::read_to_string(
        ws.path().join(".exactory/store-v2.json"),
    )?)?;
    assert!(
        store_after["records"]
            .get("review_route_probe")
            .and_then(Value::as_object)
            .is_none_or(|m| m.is_empty()),
        "mismatched probe must not mutate store: {store_after}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin_dir = tempdir()?;
        let claude_stub = bin_dir.path().join("claude");
        let args_log = bin_dir.path().join("claude-args.txt");
        fs::write(
            &claude_stub,
            format!(
                "#!/bin/sh\necho \"$@\" > \"{}\"\necho \"stub claude billing error\" >&2\nexit 1\n",
                args_log.display()
            ),
        )?;
        let mut perms = fs::metadata(&claude_stub)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&claude_stub, perms)?;

        let path_env = format!(
            "{}:{}",
            bin_dir.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        make_cli()?
            .env("PATH", path_env)
            .env("OPENAI_API_KEY", "sk-proj-dummy-never-used")
            .args([
                "review",
                "--workspace",
                ws.path().to_str().ok_or("utf8")?,
                "probe",
                "--execute",
                "--route-id",
                "r-claude",
                "--id",
                "probe-claude-routed",
                "--request-id",
                "req-probe-claude-routed",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("stub claude billing error"));
        let logged = fs::read_to_string(&args_log)?;
        assert!(
            logged.contains("opus"),
            "expected route model opus: {logged}"
        );
    }
    Ok(())
}

#[test]
fn post_external_check_validates_without_incrementing_revision() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let ws_str = ws.path().to_str().ok_or("utf8")?;
    let init_file = ws.path().join("init.json");
    write_json(
        &init_file,
        &json!({
            "slug": "check-dry-run",
            "area": "math.FA",
            "field": "functional analysis",
            "authors": ["author-1"]
        }),
    )?;
    make_cli()?
        .args([
            "problem",
            "--workspace",
            ws_str,
            "init",
            "--file",
            init_file.to_str().ok_or("utf8")?,
            "--expected-revision",
            "0",
            "--request-id",
            "req-init",
        ])
        .assert()
        .success();

    let stmt_file = ws.path().join("stmt.json");
    write_json(
        &stmt_file,
        &json!({
            "id": "stmt-1",
            "candidate_id": "cand-1",
            "title": "Circular numerical range supremum for finite partial isometries",
            "statement": "Is the supremum of center moduli of positive-radius circular numerical ranges of finite-dimensional partial isometries equal to 1/3?",
            "area": "math.FA",
            "neighbours": ["Neighbour A"],
            "resolution_criteria": "Provide a complete proof or an explicit finite-dimensional counterexample."
        }),
    )?;
    let stmt_out = make_cli()?
        .args([
            "problem",
            "--workspace",
            ws_str,
            "statement",
            "--file",
            stmt_file.to_str().ok_or("utf8")?,
            "--expected-revision",
            "1",
            "--request-id",
            "req-stmt",
        ])
        .output()?;
    assert!(
        stmt_out.status.success(),
        "statement stderr: {}",
        String::from_utf8_lossy(&stmt_out.stderr)
    );
    let stmt_rcpt: Value = serde_json::from_slice(&stmt_out.stdout)?;
    let rev_before = stmt_rcpt["revision"].as_u64().ok_or("missing revision")?;
    let canonical_digest = stmt_rcpt["result"]["statement_digest"]
        .as_str()
        .ok_or("missing statement_digest")?;

    let post_file = ws.path().join("post-ext.json");
    write_json(
        &post_file,
        &json!({
            "id": "post-1",
            "problem_id": "00000000-0000-0000-0000-000000000002",
            "statement_id": "stmt-1",
            "statement_digest": canonical_digest,
            "reason": "Dry-run check.",
            "evidence": "receipt"
        }),
    )?;
    let check_out = make_cli()?
        .args([
            "problem",
            "--workspace",
            ws_str,
            "post-external",
            "--check",
            "--file",
            post_file.to_str().ok_or("utf8")?,
            "--request-id",
            "req-post-check",
        ])
        .output()?;
    assert!(
        check_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let check_json: Value = serde_json::from_slice(&check_out.stdout)?;
    assert_eq!(check_json["valid"], true);
    assert_eq!(check_json["check_only"], true);

    let store_after: Value = serde_json::from_str(&fs::read_to_string(
        ws.path().join(".exactory/store-v2.json"),
    )?)?;
    assert_eq!(store_after["revision"].as_u64(), Some(rev_before));
    Ok(())
}

#[test]
fn example_exposes_literature_problem_attempt_and_skill_has_no_stale_commands()
-> Result<(), Box<dyn Error>> {
    let out = make_cli()?
        .args(["research", "example", "problem_attempt_literature"])
        .output()?;
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ex: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(ex["kind"], "literature");
    assert!(ex["solver"].is_null());
    assert!(ex["literature"]["readings"][0]["reading_id"].is_string());
    assert!(ex["literature"]["readings"][0]["version_id"].is_string());

    let skill_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/math-conjecturer/SKILL.md");
    let skill_text = fs::read_to_string(skill_path)?;
    for forbidden in [
        "exactory-research problem-",
        "exactory-research review-",
        "exactory-research budget",
        "exactory-research artifact",
    ] {
        assert!(
            !skill_text.contains(forbidden),
            "skills/math-conjecturer/SKILL.md still contains stale invocation '{forbidden}'"
        );
    }
    Ok(())
}
