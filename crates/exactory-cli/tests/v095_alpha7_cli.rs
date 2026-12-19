use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::tempdir;

fn build_cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_exactory"))
}

fn format_path(path: &Path) -> Result<&str, Box<dyn Error>> {
    path.to_str()
        .ok_or_else(|| format!("non-UTF-8 path: {}", path.display()).into())
}

fn write_json(path: &Path, value: &Value) -> Result<(), Box<dyn Error>> {
    fs::write(path, serde_json::to_vec_pretty(value)?)?;
    Ok(())
}

fn run_cli_json(args: &[&str]) -> Result<Value, Box<dyn Error>> {
    let output = build_cli().args(args).output()?;
    if !output.status.success() {
        return Err(format!(
            "command `exactory {}` failed (status {:?}): {}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn read_store_revision(workspace: &Path) -> Result<u64, Box<dyn Error>> {
    let raw = fs::read_to_string(workspace.join(".exactory/store-v2.json"))?;
    let store: Value = serde_json::from_str(&raw)?;
    store["revision"]
        .as_u64()
        .ok_or_else(|| format!("missing revision in store: {store}").into())
}

fn register_route(workspace: &Path, route: &Value, request_id: &str) -> Result<(), Box<dyn Error>> {
    let ws_str = format_path(workspace)?;
    let _ = run_cli_json(&["research", "init", "--workspace", ws_str])?;
    let route_file = workspace.join(format!("{request_id}.json"));
    write_json(&route_file, route)?;
    let _ = run_cli_json(&[
        "review",
        "route",
        "--workspace",
        ws_str,
        "--file",
        format_path(&route_file)?,
        "--request-id",
        request_id,
    ])?;
    Ok(())
}

fn require_non_empty_str<'a>(value: &'a Value, field: &str) -> Result<&'a str, Box<dyn Error>> {
    value[field]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| format!("missing non-empty string field '{field}' in {value}").into())
}

fn is_populated_field(value: Option<&Value>) -> bool {
    value.is_some_and(|entry| {
        !entry.is_null() && entry.as_str().is_none_or(|text| !text.trim().is_empty())
    })
}

fn assert_check_flag_accepted_without_request_id(
    workspace: &Path,
    subcommand: &str,
    payload_file: &Path,
    rev_before: u64,
) -> Result<String, Box<dyn Error>> {
    let output = build_cli()
        .args([
            "problem",
            subcommand,
            "--workspace",
            format_path(workspace)?,
            "--file",
            format_path(payload_file)?,
            "--check",
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_ne!(
        output.status.code(),
        Some(2),
        "problem {subcommand} --check exited with usage status 2: {stderr}"
    );
    assert!(
        !stderr.contains("unexpected argument '--check'"),
        "problem {subcommand} rejected --check: {stderr}"
    );
    assert!(
        !stderr.contains("--request-id"),
        "problem {subcommand} --check required --request-id: {stderr}"
    );
    assert_eq!(read_store_revision(workspace)?, rev_before);
    Ok(stderr)
}

fn assert_lookup_writes_to_workspace(
    args: &[&str],
    cwd: &Path,
    workspace: &Path,
    check_sentinel: &[u8],
    cache_sentinel: &[u8],
) -> Result<(), Box<dyn Error>> {
    let output = build_cli().current_dir(cwd).args(args).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(
        output.status.code(),
        Some(2),
        "check lookup failed argument parsing (args: {}): {stderr}",
        args.join(" ")
    );
    let report_path = workspace.join(".exactory/citation-check.json");
    assert!(
        report_path.is_file(),
        "expected report at {}: stderr={stderr}",
        report_path.display()
    );
    let report: Value = serde_json::from_str(&fs::read_to_string(&report_path)?)?;
    assert!(
        report["entries"].as_array().is_some_and(Vec::is_empty),
        "expected empty entries report: {report}"
    );
    assert_eq!(
        fs::read(cwd.join(".exactory/citation-check.json"))?,
        check_sentinel
    );
    assert_eq!(
        fs::read(cwd.join(".exactory/citation-cache.json"))?,
        cache_sentinel
    );
    Ok(())
}

#[test]
fn accepts_review_budget_file_and_cli_max_calls_override() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let ws_str = format_path(ws.path())?;
    let _ = run_cli_json(&["research", "init", "--workspace", ws_str])?;

    let example_output = build_cli()
        .args(["research", "example", "review-budget"])
        .output()?;
    assert!(
        example_output.status.success(),
        "review-budget example stderr: {}",
        String::from_utf8_lossy(&example_output.stderr)
    );
    let template: Value = serde_json::from_slice(&example_output.stdout)?;
    let template_max_calls = template["max_calls"]
        .as_u64()
        .ok_or("review-budget example missing numeric max_calls")?;
    assert_ne!(
        template_max_calls, 30,
        "override test expects template max_calls to differ from 30"
    );

    let budget_file = ws.path().join("budget.json");
    fs::write(&budget_file, &example_output.stdout)?;
    let budget_str = format_path(&budget_file)?;

    let receipt = run_cli_json(&[
        "review",
        "budget",
        "--workspace",
        ws_str,
        "--file",
        budget_str,
        "--request-id",
        "req-budget",
    ])?;
    assert_eq!(
        receipt["result"]["max_calls"].as_u64(),
        Some(template_max_calls)
    );
    let usage = run_cli_json(&["review", "budget", "--workspace", ws_str])?;
    assert_eq!(usage["max_calls"].as_u64(), Some(template_max_calls));

    let override_receipt = run_cli_json(&[
        "review",
        "budget",
        "--workspace",
        ws_str,
        "--file",
        budget_str,
        "--max-calls",
        "30",
        "--request-id",
        "req-budget-override",
    ])?;
    assert_eq!(override_receipt["result"]["max_calls"].as_u64(), Some(30));
    let override_usage = run_cli_json(&["review", "budget", "--workspace", ws_str])?;
    assert_eq!(override_usage["max_calls"].as_u64(), Some(30));
    Ok(())
}

#[test]
fn reads_review_probe_execute_ids_from_file_and_preserves_openai_provider()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    register_route(
        ws.path(),
        &json!({
            "id": "r-claude",
            "adapter": "claude_cli_v1",
            "model": "opus",
            "endpoint": "claude://local",
            "configuration": {}
        }),
        "req-route-claude",
    )?;
    let probe_file = ws.path().join("probe.json");
    write_json(
        &probe_file,
        &json!({
            "id": "p-file-1",
            "route_id": "r-claude"
        }),
    )?;

    let output = build_cli()
        .env("OPENAI_API_KEY", "sk-proj-dummy-never-used")
        .args([
            "review",
            "probe",
            "--workspace",
            format_path(ws.path())?,
            "--execute",
            "--file",
            format_path(&probe_file)?,
            "--provider",
            "openai",
            "--request-id",
            "req-probe",
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "expected provider mismatch failure"
    );
    assert_ne!(
        output.status.code(),
        Some(2),
        "unexpected usage error: {stderr}"
    );
    assert!(
        !stderr.contains("--route-id is required"),
        "review probe --execute ignored route_id in --file: {stderr}"
    );
    assert!(
        stderr.contains("route_provider_mismatch"),
        "expected route_provider_mismatch: {stderr}"
    );
    assert!(
        stderr.contains("--provider 'openai'"),
        "expected raw --provider 'openai' in error: {stderr}"
    );
    Ok(())
}

#[test]
fn preserves_raw_claude_provider_on_openai_route_probe_mismatch() -> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    register_route(
        ws.path(),
        &json!({
            "id": "r-openai",
            "adapter": "openai_responses",
            "model": "gpt-5",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        "req-route-openai",
    )?;

    let output = build_cli()
        .env("OPENAI_API_KEY", "sk-proj-dummy-never-used")
        .args([
            "review",
            "probe",
            "--workspace",
            format_path(ws.path())?,
            "--execute",
            "--route-id",
            "r-openai",
            "--id",
            "p-1",
            "--provider",
            "claude",
            "--request-id",
            "req-probe-claude",
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "expected provider mismatch failure"
    );
    assert_ne!(
        output.status.code(),
        Some(2),
        "unexpected usage error: {stderr}"
    );
    assert!(
        stderr.contains("route_provider_mismatch"),
        "expected route_provider_mismatch: {stderr}"
    );
    assert!(
        stderr.contains("--provider 'claude'"),
        "expected raw --provider 'claude' in error: {stderr}"
    );
    assert!(
        !stderr.contains("--provider 'anthropic'"),
        "error normalized --provider 'claude' to 'anthropic': {stderr}"
    );
    Ok(())
}

#[test]
fn supports_check_without_request_id_for_problem_and_review_stop_commands()
-> Result<(), Box<dyn Error>> {
    let ws = tempdir()?;
    let ws_str = format_path(ws.path())?;
    let init_file = ws.path().join("init.json");
    write_json(
        &init_file,
        &json!({
            "slug": "alpha7-check-dry-run",
            "area": "math.CO",
            "field": "Combinatorial bounds for uniform check coverage.",
            "authors": ["tester"]
        }),
    )?;
    let _ = run_cli_json(&[
        "problem",
        "init",
        "--workspace",
        ws_str,
        "--file",
        format_path(&init_file)?,
        "--expected-revision",
        "0",
        "--request-id",
        "req-init",
    ])?;
    let rev_before = read_store_revision(ws.path())?;

    let forming_file = ws.path().join("forming.json");
    write_json(
        &forming_file,
        &json!({
            "id": "forming-check-1",
            "question": {
                "kind": "field_question",
                "description": "What bound applies to admissible finite sequences?",
                "places": ["math.CO"]
            },
            "move": {
                "kind": "expectation",
                "description": "Record a baseline expectation for dry-run validation."
            },
            "inputs": [],
            "amounts": {
                "forms": 1,
                "nearest_alternatives": { "form-1": 0 },
                "expected_relations": { "form-1": 0 },
                "pairs": null
            },
            "dictionary": null,
            "comparison_count": null,
            "forms": [
                {
                    "id": "form-1",
                    "text": "Every admissible sequence of length n satisfies B(n) <= n^2.",
                    "exact": true,
                    "purpose": { "kind": "expected_statement", "form_id": null },
                    "previous": null,
                    "grounds": [],
                    "nearest_alternatives": [],
                    "expected_relations": [],
                    "planned_checks": [],
                    "correction_checks": []
                }
            ],
            "probes": [],
            "stopping_reason": "Dry-run check fixture.",
            "performer": { "kind": "session", "session_id": "session-1" },
            "usage": null
        }),
    )?;
    let forming_output = build_cli()
        .args([
            "problem",
            "forming",
            "--workspace",
            ws_str,
            "--file",
            format_path(&forming_file)?,
            "--check",
        ])
        .output()?;
    assert!(
        forming_output.status.success(),
        "problem forming --check stderr: {}",
        String::from_utf8_lossy(&forming_output.stderr)
    );
    assert_eq!(read_store_revision(ws.path())?, rev_before);

    let slate_file = ws.path().join("slate.json");
    write_json(
        &slate_file,
        &json!({
            "id": "slate-check-1",
            "selected": [],
            "deferred": [],
            "rejected": [],
            "bar_review_ids": [],
            "review_ids": [],
            "comparison": "No candidates recorded yet.",
            "reason": "Dry-run slate check."
        }),
    )?;
    let slate_stderr =
        assert_check_flag_accepted_without_request_id(ws.path(), "slate", &slate_file, rev_before)?;
    assert!(
        slate_stderr.contains("problem_bar_pending"),
        "expected problem_bar_pending from problem slate --check: {slate_stderr}"
    );

    let assess_file = ws.path().join("assess.json");
    write_json(
        &assess_file,
        &run_cli_json(&["research", "example", "problem-assessment"])?,
    )?;
    let _ = assert_check_flag_accepted_without_request_id(
        ws.path(),
        "assessment",
        &assess_file,
        rev_before,
    )?;

    let value_file = ws.path().join("value.json");
    write_json(
        &value_file,
        &run_cli_json(&["research", "example", "problem-value"])?,
    )?;
    let _ =
        assert_check_flag_accepted_without_request_id(ws.path(), "value", &value_file, rev_before)?;

    let stop_file = ws.path().join("stop.json");
    write_json(
        &stop_file,
        &run_cli_json(&["research", "example", "review-stop"])?,
    )?;
    let stop_output = build_cli()
        .args([
            "review",
            "stop",
            "--workspace",
            ws_str,
            "--file",
            format_path(&stop_file)?,
            "--check",
        ])
        .output()?;
    let stop_stderr = String::from_utf8_lossy(&stop_output.stderr);
    assert!(
        stop_output.status.success(),
        "review stop --check failed: {stop_stderr}"
    );
    assert!(
        !stop_stderr.contains("check_unsupported"),
        "review stop --check reported check_unsupported: {stop_stderr}"
    );
    assert_eq!(read_store_revision(ws.path())?, rev_before);
    Ok(())
}

#[test]
fn writes_check_lookup_outputs_into_workspace_without_touching_cwd() -> Result<(), Box<dyn Error>> {
    let cwd_dir = tempdir()?;
    let cwd_meta = cwd_dir.path().join(".exactory");
    fs::create_dir_all(&cwd_meta)?;
    let check_sentinel = b"{\"sentinel\":\"citation-check\"}\n";
    let cache_sentinel = b"{\"sentinel\":\"citation-cache\"}\n";
    fs::write(cwd_meta.join("citation-check.json"), check_sentinel)?;
    fs::write(cwd_meta.join("citation-cache.json"), cache_sentinel)?;

    let export_dir = tempdir()?;
    let refs_file = export_dir.path().join("citation-refs.json");
    fs::write(&refs_file, b"[]\n")?;

    let ws_refs = tempdir()?;
    assert_lookup_writes_to_workspace(
        &[
            "check",
            "lookup",
            "--refs-json",
            format_path(&refs_file)?,
            "--workspace",
            format_path(ws_refs.path())?,
        ],
        cwd_dir.path(),
        ws_refs.path(),
        check_sentinel,
        cache_sentinel,
    )?;

    let ws_export = tempdir()?;
    assert_lookup_writes_to_workspace(
        &[
            "check",
            "lookup",
            "--problem-export",
            format_path(export_dir.path())?,
            "--workspace",
            format_path(ws_export.path())?,
        ],
        cwd_dir.path(),
        ws_export.path(),
        check_sentinel,
        cache_sentinel,
    )?;
    Ok(())
}

#[test]
fn documents_bibliography_and_arxiv_id_in_check_lookup_help() -> Result<(), Box<dyn Error>> {
    let output = build_cli().args(["check", "lookup", "--help"]).output()?;
    assert!(
        output.status.success(),
        "check lookup --help stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout)?;
    assert!(
        help.contains("bibliography"),
        "check lookup --help missing 'bibliography': {help}"
    );
    assert!(
        help.contains("arxivId"),
        "check lookup --help missing 'arxivId': {help}"
    );
    Ok(())
}

#[test]
fn aligns_root_help_doctor_summary_with_doctor_workspace_flag() -> Result<(), Box<dyn Error>> {
    let root_output = build_cli().arg("--help").output()?;
    assert!(
        root_output.status.success(),
        "root --help stderr: {}",
        String::from_utf8_lossy(&root_output.stderr)
    );
    let root_help = String::from_utf8(root_output.stdout)?;

    let doctor_output = build_cli().args(["doctor", "--help"]).output()?;
    assert!(
        doctor_output.status.success(),
        "doctor --help stderr: {}",
        String::from_utf8_lossy(&doctor_output.stderr)
    );
    let doctor_help = String::from_utf8(doctor_output.stdout)?;

    let mut doctor_summary = String::new();
    let mut is_collecting = false;
    for line in root_help.lines() {
        let trimmed = line.trim_start();
        if !is_collecting {
            if trimmed == "doctor"
                || trimmed.starts_with("doctor ")
                || trimmed.starts_with("doctor\t")
            {
                is_collecting = true;
                doctor_summary.push_str(trimmed);
            }
        } else if line.starts_with("      ") && !trimmed.is_empty() {
            doctor_summary.push(' ');
            doctor_summary.push_str(trimmed);
        } else {
            break;
        }
    }
    assert!(
        !doctor_summary.is_empty(),
        "root --help did not list the doctor subcommand: {root_help}"
    );
    if doctor_summary.to_ascii_lowercase().contains("workspace") {
        assert!(
            doctor_help.contains("--workspace"),
            "root --help doctor summary mentions workspace ({doctor_summary}), but doctor --help lacks --workspace: {doctor_help}"
        );
    }
    Ok(())
}

#[test]
fn exposes_canonical_research_examples_with_populated_fields() -> Result<(), Box<dyn Error>> {
    let list_json = run_cli_json(&["research", "example", "--list"])?;
    let operations: Vec<&str> = list_json["operations"]
        .as_array()
        .ok_or("research example --list missing operations array")?
        .iter()
        .map(|entry| entry.as_str().ok_or("operation entry must be a string"))
        .collect::<Result<Vec<_>, _>>()?;
    for expected_op in ["problem-form-outcome", "budget", "gate-override"] {
        assert!(
            operations.contains(&expected_op),
            "expected {expected_op} in example list: {operations:?}"
        );
    }
    for forbidden in [
        "import-response",
        "forming-import",
        "fulltext",
        "fulltext-resume",
        "fulltext-start",
        "problem-search-origin",
        "select-main-capture",
    ] {
        assert!(
            !operations.contains(&forbidden),
            "unexpected legacy example '{forbidden}' in list"
        );
    }

    let form_outcome = run_cli_json(&["research", "example", "problem-form-outcome"])?;
    assert!(
        form_outcome.is_object(),
        "expected JSON object for problem-form-outcome: {form_outcome}"
    );
    let form_outcome_alias = run_cli_json(&["research", "example", "form-outcome"])?;
    assert!(
        form_outcome_alias.is_object(),
        "expected JSON object for form-outcome alias: {form_outcome_alias}"
    );

    let forming = run_cli_json(&["research", "example", "forming"])?;
    assert!(
        forming["question"]["places"]
            .as_array()
            .is_some_and(|places| !places.is_empty()),
        "expected non-empty question.places in forming example: {forming}"
    );

    let problem_value = run_cli_json(&["research", "example", "problem-value"])?;
    let accounts = &problem_value["accounts"];
    let alternatives = accounts["alternatives"]
        .as_array()
        .ok_or("problem-value missing accounts.alternatives array")?;
    assert!(
        !alternatives.is_empty(),
        "expected non-empty accounts.alternatives: {problem_value}"
    );
    assert!(
        alternatives
            .iter()
            .all(|item| is_populated_field(item.get("role"))),
        "expected every accounts.alternatives entry to contain role: {problem_value}"
    );
    let answer_evidence = accounts["answer_evidence"]
        .as_array()
        .ok_or("problem-value missing accounts.answer_evidence array")?;
    assert!(
        !answer_evidence.is_empty(),
        "expected non-empty accounts.answer_evidence: {problem_value}"
    );
    assert!(
        answer_evidence
            .iter()
            .all(|item| is_populated_field(item.get("direction"))),
        "expected every accounts.answer_evidence entry to contain direction: {problem_value}"
    );
    for field in ["refuted_conjectures", "replacement", "boundaries"] {
        assert!(
            accounts[field]
                .as_array()
                .is_some_and(|items| !items.is_empty()),
            "expected non-empty accounts.{field}: {problem_value}"
        );
    }

    let openness_export = run_cli_json(&["research", "example", "problem-openness-export"])?;
    let duplicate_resolutions = openness_export["minimum"]["duplicate_resolutions"]
        .as_array()
        .ok_or("problem-openness-export missing minimum.duplicate_resolutions array")?;
    let first_duplicate = duplicate_resolutions
        .first()
        .ok_or("expected non-empty minimum.duplicate_resolutions in problem-openness-export")?;
    let _ = require_non_empty_str(first_duplicate, "search_digest")?;
    let work_id = require_non_empty_str(first_duplicate, "work_id")?;
    let canonical_work_id = require_non_empty_str(first_duplicate, "canonical_work_id")?;
    assert_ne!(
        work_id, canonical_work_id,
        "duplicate_resolutions[0] must use distinct work_id and canonical_work_id"
    );

    let search = run_cli_json(&["research", "example", "search"])?;
    assert!(
        is_populated_field(search.get("coverage")),
        "expected coverage field in search example: {search}"
    );
    Ok(())
}

#[test]
fn handles_broken_stdout_pipe_without_panic_or_broken_pipe_error() -> Result<(), Box<dyn Error>> {
    let invocations: &[&[&str]] = &[
        &["skills", "show", "math-conjecturer"],
        &["research", "example", "problem-value"],
    ];
    for &args in invocations {
        let mut child = build_cli()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout_pipe = child.stdout.take().ok_or("missing piped stdout")?;
        drop(stdout_pipe);
        let output = child.wait_with_output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr_lower = stderr.to_ascii_lowercase();
        assert!(
            !stderr_lower.contains("panicked"),
            "command `exactory {}` panicked on broken pipe: {stderr}",
            args.join(" ")
        );
        assert!(
            !stderr_lower.contains("broken pipe"),
            "command `exactory {}` reported broken pipe on stderr: {stderr}",
            args.join(" ")
        );
    }
    Ok(())
}

#[test]
fn keeps_embedded_math_conjecturer_skill_flags_and_export_names_current()
-> Result<(), Box<dyn Error>> {
    let output = build_cli()
        .args(["skills", "show", "math-conjecturer"])
        .output()?;
    assert!(
        output.status.success(),
        "skills show math-conjecturer stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let skill_text = String::from_utf8(output.stdout)?;
    let mut found_synopsis = false;
    for line in skill_text.lines() {
        let Some((_, tail)) = line.split_once("exactory research artifact") else {
            continue;
        };
        // The synopsis and its flags occupy separate Markdown code spans.
        let Some(flags) = tail.split('`').find(|span| span.contains("--media-type")) else {
            continue;
        };
        found_synopsis |= flags.contains("--id <ID>");
        let mut tokens = flags.split_whitespace();
        let id = tokens
            .find(|&token| token == "--id")
            .and_then(|_| tokens.next());
        assert!(
            id.is_some_and(|value| {
                let value = value.trim_matches(['\'', '"']);
                !value.is_empty() && !value.starts_with('-')
            }),
            "expected an artifact ID after --id in {line}"
        );
    }
    assert!(
        found_synopsis,
        "expected the exactory research artifact synopsis to document --id <ID>"
    );
    for stale_path in [
        "$EXPORT/problem-export.json",
        "$EXPORT/state.md",
        "$EXPORT/criteria.md",
    ] {
        assert!(
            !skill_text.contains(stale_path),
            "embedded math-conjecturer SKILL.md still references '{stale_path}'"
        );
    }
    Ok(())
}
