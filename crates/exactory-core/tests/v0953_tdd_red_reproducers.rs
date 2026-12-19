use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use exactory_core::CLI_VERSION_STR;
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::gates::{
    GateDecision, ToolAction, evaluate_attack_files_gate, evaluate_unit_flow_gate,
};
use exactory_core::math_search::{
    SearchCommandRequest, add_journal_move, check_attack_unit, compute_attack_budget,
    compute_attack_status, execute_search_command, finish_attack, format_search_command_help,
    plan_attack, stall_attack,
};
use exactory_core::plugin::{
    HookEvent, HookTarget, PluginHost, execute_plugin_hook, generate_plugin_files,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const NODE_ID: &str = "node-000001";
const STRATEGY_NAME: &str = "prove-the-barrier-first";
const JOURNAL_BYTES: &[u8] = include_bytes!("fixtures/v0952/journal.jsonl");
const JOURNAL_SHA256: &str = "d8a59e7f4a5f6cb0e14150c7022215a3433294fb362a071bc463d22cb8073338";

fn read_json(path: impl AsRef<Path>) -> TestResult<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn resolve_fixture_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../exactory-cli/tests/fixtures/v0952")
        .join(name)
}

// Use the release input files even when the current planner or controller changes.
fn copy_fixture(name: &str) -> TestResult<TempDir> {
    let ws = tempdir()?;
    let src = resolve_fixture_dir(name);
    let expected = read_json(src.join("expected.json"))?;
    for path in expected["files"]
        .as_object()
        .ok_or("missing file manifest")?
        .keys()
    {
        assert!(
            Path::new(path)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        );
        let dest = ws.path().join(path);
        fs::create_dir_all(dest.parent().ok_or("missing parent")?)?;
        fs::write(dest, fs::read(src.join("workspace").join(path))?)?;
    }
    Ok(ws)
}

fn build_plugin() -> TestResult<TempDir> {
    let repo = tempdir()?;
    for dir in [".claude-plugin", ".codex-plugin", ".antigravity-plugin"] {
        fs::create_dir(repo.path().join(dir))?;
        fs::write(
            repo.path().join(dir).join("plugin.json"),
            json!({"name": "exactory", "version": CLI_VERSION_STR}).to_string(),
        )?;
    }
    let skill = repo.path().join("skills/demo");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: demo\ndescription: Run a demo.\n---\n\nDemo.\n",
    )?;
    let bin = repo.path().join("bin");
    fs::create_dir(&bin)?;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin");
    for name in ["exactory", "exactory-hook", "_resolve_exactory.sh"] {
        fs::copy(source.join(name), bin.join(name))?;
    }
    generate_plugin_files(repo.path(), false)?;
    generate_plugin_files(repo.path(), true)?;
    Ok(repo)
}

#[test]
fn detect_missing_research_launcher_in_plugin_check() -> TestResult {
    let repo = build_plugin()?;
    let path = repo.path().join("bin/exactory-research");
    if path.try_exists()? {
        fs::remove_file(&path)?;
    }
    let checked = generate_plugin_files(repo.path(), true);
    assert!(
        checked.is_err(),
        "plugin generate --check accepted missing bin/exactory-research"
    );
    assert!(!path.try_exists()?);
    Ok(())
}

#[cfg(unix)]
#[test]
fn detect_symlinked_math_launcher_in_plugin_check() -> TestResult {
    let repo = build_plugin()?;
    let path = repo.path().join("bin/exactory-math");
    if path.try_exists()? {
        fs::remove_file(&path)?;
    }
    std::os::unix::fs::symlink("exactory", &path)?;
    let checked = generate_plugin_files(repo.path(), true);
    assert!(
        checked.is_err(),
        "plugin generate --check accepted symlink bin/exactory-math"
    );
    assert_eq!(fs::read_link(path)?, Path::new("exactory"));
    Ok(())
}

#[test]
fn keep_math_status_out_of_the_activity_log() -> TestResult {
    let ws = copy_fixture("native-only")?;
    let activity = ws.path().join("attack/demo/activity.jsonl");
    assert!(!activity.try_exists()?);
    let response = execute_plugin_hook(
        PluginHost::Claude,
        HookEvent::PostToolUse,
        HookTarget::RecordAttackActivity,
        None,
        &json!({"cwd": ws.path(), "session_id": "read-only", "tool_name": "Bash",
            "tool_input": {"command": "exactory math status demo"}, "tool_response": {"isError": false}})
        .to_string(),
    );
    assert_eq!(response.exit_code, 0);
    assert!(
        !activity.try_exists()?,
        "PostToolUse logged read-only math status in activity.jsonl"
    );
    Ok(())
}

#[test]
fn plan_complete_root_level_strategy_map() -> TestResult {
    let ws = copy_fixture("native-only")?;
    let root = ws.path().join("attack");
    let path = root.join("demo/preconditions.json");
    let preconditions = read_json(&path)?;
    let mut map = json!({});
    for mut row in preconditions["strategies"]
        .as_array()
        .ok_or("strategies")?
        .iter()
        .cloned()
    {
        let name = row
            .as_object_mut()
            .and_then(|obj| obj.remove("name"))
            .ok_or("strategy name")?;
        map[name.as_str().ok_or("name")?] = row;
    }
    assert_eq!(map.as_object().map(serde_json::Map::len), Some(15));
    fs::write(path, serde_json::to_vec(&map)?)?;
    fs::remove_file(root.join("demo/openings.json"))?;
    let plan = plan_attack(&root, "demo")?;
    assert_eq!(plan["openings"].as_array().map(Vec::len), Some(1));
    assert_eq!(plan["openings"][0]["strategy"], STRATEGY_NAME);
    assert_eq!(plan["openings"][0]["verdict"], "yes");
    assert_eq!(read_json(root.join("demo/openings.json"))?, plan);
    Ok(())
}

fn verify_search_help(command: &str) -> TestResult {
    let help = format_search_command_help(Some(command))?;
    assert_eq!(help["command"], command);
    assert_eq!(help["mutating"], true);
    Ok(())
}

#[test]
fn describe_reassess() -> TestResult {
    verify_search_help("reassess")
}

#[test]
fn describe_run() -> TestResult {
    verify_search_help("run")
}

#[test]
fn describe_amend_computation() -> TestResult {
    verify_search_help("amend-computation")
}

struct Search {
    ws: TempDir,
    root: PathBuf,
}

impl Search {
    fn open_history(disposed: bool) -> TestResult<Self> {
        let ws = copy_fixture("managed")?;
        let root = ws.path().join("projects/graphs/attacks");
        // Git omits the two empty directories created by math init.
        fs::create_dir_all(root.join("demo/deterministic"))?;
        fs::create_dir_all(root.join("demo/units"))?;
        let history = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v0952");
        let tree = if disposed {
            "disposed.json"
        } else {
            "cashout.json"
        };
        if disposed {
            for file in ["result-1.json", "result-2.json"] {
                fs::copy(history.join(file), ws.path().join("work").join(file))?;
            }
        }
        fs::write(
            root.join(".search/tree.json"),
            fs::read(history.join(tree))?,
        )?;
        fs::write(root.join("demo/journal.jsonl"), JOURNAL_BYTES)?;
        let search = Self { ws, root };
        let status = search.inspect("status", None)?;
        assert_eq!(status["revision"], if disposed { 35 } else { 29 });
        assert_eq!(status["used_moves"], 24);
        Ok(search)
    }

    fn inspect(&self, command: &str, target: Option<&str>) -> TestResult<Value> {
        Ok(execute_search_command(
            &self.root,
            &SearchCommandRequest {
                command,
                target,
                spec: json!({}),
                workspace_root: Some(self.ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?)
    }

    fn record(&self, command: &str, target: Option<&str>, spec: Value) -> TestResult<Value> {
        let revision = if command == "init" {
            0
        } else {
            self.inspect("status", None)?["revision"]
                .as_u64()
                .ok_or("revision")?
        };
        let result = execute_search_command(
            &self.root,
            &SearchCommandRequest {
                command,
                target,
                spec,
                workspace_root: Some(self.ws.path()),
                expected_revision: Some(revision),
                request_id: Some(&format!("record-{command}-{revision}")),
                is_check: false,
            },
        )?;
        assert_eq!(result["revision"], revision + 1);
        Ok(result["result"].clone())
    }
}

#[test]
fn reject_interpretation_of_an_unknown_run() -> TestResult {
    let search = Search::open_history(false)?;
    let tree = search.root.join(".search/tree.json");
    let before = fs::read(&tree)?;
    let spec = json!({
        "result_digest": "a".repeat(64), "computation_digest": "b".repeat(64),
        "outcome": null, "inconclusive_reason": "The checker timed out.",
        "classification": "undecided", "root_decision": {"kind": "undecided", "reason": "Incomplete check."},
        "remaining_obligation_ids": ["obligation-000001"], "next_action": "Review the checker cost."
    });
    let result = search.record("interpret", Some("run-999999"), spec);
    assert!(result.is_err(), "interpret accepted run-999999: {result:?}");
    let error = result.err().ok_or("missing run diagnostic")?;
    assert!(
        error.to_string().contains("run"),
        "unexpected refusal: {error}"
    );
    assert_eq!(fs::read(tree)?, before);
    Ok(())
}

fn build_move(number: usize, pass: usize) -> TestResult<Value> {
    let mut row =
        read_json(resolve_fixture_dir("native-only").join("workspace/attack/demo/journal.jsonl"))?;
    row.as_object_mut().ok_or("move")?.remove("problem_digest");
    row["move"] = json!(number);
    row["pass"] = json!(pass);
    Ok(row)
}

fn write_legacy_journal(root: &Path) -> TestResult<Vec<u8>> {
    let mut bytes = Vec::new();
    for line in JOURNAL_BYTES.split(|&b| b == b'\n').take(21) {
        let mut row: Value = serde_json::from_slice(line)?;
        row["pass"] = json!(1);
        bytes.extend_from_slice(b"  ");
        bytes.extend(serde_json::to_vec(&row)?);
        bytes.extend_from_slice(b" \r\n");
    }
    fs::write(root.join("demo/journal.jsonl"), &bytes)?;
    Ok(bytes)
}

#[test]
fn derive_effective_pass_after_21_historical_pass_one_moves() -> TestResult {
    let ws = copy_fixture("native-only")?;
    let root = ws.path().join("attack");
    write_legacy_journal(&root)?;
    let budget = compute_attack_budget(&root, "demo")?;
    assert_eq!(budget["moves_used"], 21);
    assert_eq!(compute_attack_status(&root, "demo")?["budget"], budget);
    assert_eq!(
        json!([
            budget["current_pass"],
            budget["moves_in_pass"],
            budget["next_move"]
        ]),
        json!([3, 5, 22])
    );
    Ok(())
}

#[test]
fn reject_move_25_without_rewriting_the_journal() -> TestResult {
    let ws = copy_fixture("native-only")?;
    let root = ws.path().join("attack");
    let path = root.join("demo/journal.jsonl");
    fs::write(&path, JOURNAL_BYTES)?;
    assert_eq!(compute_attack_budget(&root, "demo")?["moves_remaining"], 0);
    let result = add_journal_move(&root, "demo", build_move(25, 3)?);
    assert!(
        result.is_err(),
        "journal add accepted move 25 beyond the hard cap"
    );
    assert_eq!(fs::read(path)?, JOURNAL_BYTES);
    Ok(())
}

#[test]
fn append_move_22_preserving_noncanonical_historical_bytes() -> TestResult {
    let ws = copy_fixture("native-only")?;
    let root = ws.path().join("attack");
    let prefix = write_legacy_journal(&root)?;
    add_journal_move(&root, "demo", build_move(22, 3)?)?;
    let bytes = fs::read(root.join("demo/journal.jsonl"))?;
    assert!(
        bytes.starts_with(&prefix),
        "append rewrote historical JSON spacing or CRLF"
    );
    let added: Value = serde_json::from_slice(&bytes[prefix.len()..])?;
    assert_eq!(added["move"], 22);
    assert_eq!(added["pass"], 3);
    Ok(())
}

fn prepare_unit() -> TestResult<TempDir> {
    let ws = copy_fixture("native-only")?;
    let root = ws.path().join("attack");
    fs::remove_file(root.join("demo/journal.jsonl"))?;
    let mut closing = build_move(1, 1)?;
    closing["costs_paid"] = json!([]);
    closing["closes"] = json!(true);
    closing["action"] = json!("Take a longest simple path.");
    closing["output"] =
        json!("Its last vertex has a second neighbour on the path, forming a cycle.");
    add_journal_move(&root, "demo", closing)?;
    stall_attack(&root, "demo")?;
    let unit = root.join("demo/units/1");
    fs::create_dir(&unit)?;
    fs::write(
        unit.join("unit.json"),
        serde_json::to_vec(&json!({
            "statement": "Every finite graph of minimum degree two contains a cycle.",
            "form": "full-proof", "evidence": ["units/1/ORTHANT.md"], "novelty": "A direct argument.",
            "moves": [1], "costs": []
        }))?,
    )?;
    fs::write(unit.join("ORTHANT.md"), b"abc")?;
    Ok(ws)
}

#[test]
fn bind_both_proof_vectors_to_unchanged_unit_metadata() -> TestResult {
    let ws = prepare_unit()?;
    let root = ws.path().join("attack");
    let unit = root.join("demo/units/1");
    let metadata_digest = compute_sha256_hex(&fs::read(unit.join("unit.json"))?);
    let mut actual = Vec::new();
    for bytes in [b"abc", b"abd"] {
        fs::write(unit.join("ORTHANT.md"), bytes)?;
        let stamp = check_attack_unit(&root, "demo", 1)?;
        assert_eq!(stamp, read_json(unit.join("check-unit.json"))?);
        assert_eq!(stamp["unit_sha256"], metadata_digest);
        actual.push(json!([
            stamp["evidence_sha256"],
            stamp["evidence_manifest"]
        ]));
    }
    assert_eq!(
        actual,
        [
            json!(["704f69704f6efde2ff36f4d538a7373cb68f5b7b38e1a93fb391ca3c9b41778d",
            [{"path": "units/1/ORTHANT.md", "size_bytes": 3, "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}]]),
            json!(["68e8b6cec381b5f06dcb42be4cea0f581b2613e01cbb37852fb4a0f6b8ac02af",
            [{"path": "units/1/ORTHANT.md", "size_bytes": 3, "sha256": "a52d159f262b2c6ddb724a61840befc36eb30c88877a4030b65cbe86298449c9"}]])
        ]
    );
    Ok(())
}

#[test]
fn block_drafting_after_a_proof_only_edit() -> TestResult {
    let ws = prepare_unit()?;
    let root = ws.path().join("attack");
    let draft = root.join("demo/units/1/draft.md");
    check_attack_unit(&root, "demo", 1)?;
    assert_eq!(
        evaluate_unit_flow_gate(ws.path(), &draft),
        GateDecision::Allow
    );
    fs::write(draft.with_file_name("ORTHANT.md"), b"abd")?;
    let decision = evaluate_unit_flow_gate(ws.path(), &draft);
    assert!(
        matches!(&decision, GateDecision::Deny { rule, .. } if rule == "enforce-unit-flow"),
        "draft after proof edit: {decision:?}"
    );
    check_attack_unit(&root, "demo", 1)?;
    assert_eq!(
        evaluate_unit_flow_gate(ws.path(), &draft),
        GateDecision::Allow
    );
    Ok(())
}

#[test]
fn reject_finish_after_a_proof_only_edit() -> TestResult {
    let ws = prepare_unit()?;
    let root = ws.path().join("attack");
    let unit = root.join("demo/units/1");
    check_attack_unit(&root, "demo", 1)?;
    fs::write(unit.join("draft.md"), "Complete proof.")?;
    fs::write(unit.join("evaluation.md"), "All steps verified.")?;
    fs::write(unit.join("ORTHANT.md"), b"abd")?;
    let result = finish_attack(&root, "demo");
    assert!(
        result.is_err(),
        "finish accepted changed proof bytes: {result:?}"
    );
    assert!(!root.join("demo/units/FINISHED.json").try_exists()?);
    check_attack_unit(&root, "demo", 1)?;
    finish_attack(&root, "demo")?;
    Ok(())
}

#[test]
fn schedule_local_cashout_for_an_exhausted_active_node() -> TestResult {
    let search = Search::open_history(false)?;
    let budget = compute_attack_budget(&search.root, "demo")?;
    assert_eq!(budget["moves_used"], 24);
    assert_eq!(budget["cashout_due"], true);
    let next = search.inspect("next", None)?;
    assert_eq!(next["action"], "local_cashout");
    assert_eq!(next["node_id"], NODE_ID);
    assert_eq!(next["step"], "inventory");
    Ok(())
}

#[test]
fn render_journal_digest_cost_ledger_and_all_24_moves_on_stall() -> TestResult {
    let ws = copy_fixture("native-only")?;
    let root = ws.path().join("attack");
    assert_eq!(compute_sha256_hex(JOURNAL_BYTES), JOURNAL_SHA256);
    fs::write(root.join("demo/journal.jsonl"), JOURNAL_BYTES)?;
    stall_attack(&root, "demo")?;
    let inventory = fs::read_to_string(root.join("demo/units/INVENTORY.md"))?;
    assert!(
        inventory.contains(JOURNAL_SHA256),
        "missing journal SHA-256 in {inventory}"
    );
    assert!(inventory.contains("## Cost ledger"));
    for line in [
        "| constructivity | 12 |",
        "| object | 24 |",
        "| obligations | 24 |",
    ] {
        assert!(inventory.contains(line), "missing cost row {line}");
    }
    let moves: Vec<usize> = inventory
        .lines()
        .filter_map(|line| {
            line.strip_prefix('|')?
                .split('|')
                .next()?
                .trim()
                .parse()
                .ok()
        })
        .collect();
    assert_eq!(moves, (1..=24).collect::<Vec<_>>());
    Ok(())
}

fn record_obstruction(search: &Search) -> TestResult {
    let bytes = fs::read(search.root.join("demo/proof/near-miss.md"))?;
    let digest = compute_sha256_hex(&bytes);
    let spec = json!({
        "kind": "obstruction", "obligation_id": "obligation-000001",
        "origin": {"kind": "external_result", "source_id": JOURNAL_SHA256},
        "classification": "analytical", "standard": "reviewed", "intended_outcome": "obstruction",
        "dependency_ids": [], "evidence_digests": [digest],
        "analytical_artifacts": [{"path": "proof/near-miss.md", "size": bytes.len(), "sha256": digest}]
    });
    let result = search.record("checkpoint", Some(NODE_ID), spec)?;
    assert_eq!(result["checkpoint_id"], "checkpoint-000001");
    Ok(())
}

fn approve_packet(search: &Search, target: &str, kind: &str) -> TestResult {
    let packet = search.inspect("review-packet", Some(target))?;
    let digest = packet["packet_sha256"].as_str().ok_or("packet digest")?;
    let findings = json!({"statement": "The infinite path defeats the local argument."});
    let bytes = serde_json::to_vec(&json!({
        "target_id": target, "decision": "approve", "packet_sha256": digest,
        "objective_id": packet["objective_id"], "contract_digest": packet["contract_digest"],
        "reviewer_id": "independent-reader", "subagent_id": "review-session-2",
        "blocking_objections": [], "findings": findings
    }))?;
    let path = "work/independent.json";
    fs::create_dir_all(search.ws.path().join("work"))?;
    fs::write(search.ws.path().join(path), &bytes)?;
    let spec = json!({
        "target_id": target, "kind": kind, "decision": "approve", "blocking_objections": [],
        "reviewer": {"id": "independent-reader", "attestation_id": "isolated-same-family:review-2",
            "isolated_subagent": {"host": "antigravity", "model_family": "google", "subagent_id": "review-session-2",
                "blind_packet_sha256": digest, "artifact_path": path,
                "artifact_sha256": compute_sha256_hex(&bytes), "author_context_excluded": true}},
        "findings": findings
    });
    let review = search.record("review", None, spec)?;
    assert_eq!(review["standing"], "isolated_same_family_review");
    Ok(())
}

#[test]
fn accept_independently_reviewed_analytical_obstruction() -> TestResult {
    let search = Search::open_history(false)?;
    record_obstruction(&search)?;
    approve_packet(&search, "checkpoint-000001", "result")?;
    let spec = json!({
        "classification": "analytical", "outcome": "obstruction", "standard": "reviewed", "dependency_ids": []
    });
    let accepted = search.record("accept", Some("checkpoint-000001"), spec)?;
    assert_eq!(accepted["acceptance_id"], "acceptance-000001");
    let status = search.inspect("status", None)?;
    assert_eq!(status["acceptances"], 1);
    assert_eq!(status["proof_status"], "open");
    Ok(())
}

#[test]
fn accept_documented_set_aside_provenance() -> TestResult {
    let search = Search::open_history(false)?;
    record_obstruction(&search)?;
    let spec = json!({
        "objective_id": "objective-000001", "message_id": "message-1", "session_id": "claude:fixture",
        "instruction": "Set aside checkpoint-000001 and continue the original problem.",
        "provenance": {"source": "reported_by_agent"}
    });
    let disposition = search.record("set-aside", Some("checkpoint-000001"), spec)?;
    assert_eq!(disposition["target"], "checkpoint-000001");
    Ok(())
}

#[test]
fn clear_prepare_result_after_both_historical_dispositions() -> TestResult {
    let search = Search::open_history(true)?;
    let status = search.inspect("status", None)?;
    assert_eq!(status["acceptances"], 0);
    assert_eq!(status["proof_status"], "open");
    for id in ["checkpoint-000001", "checkpoint-000002"] {
        assert_eq!(search.inspect("review-packet", Some(id))?["target_id"], id);
    }
    let next = search.inspect("next", None)?;
    assert_ne!(
        next["action"], "prepare_result",
        "both pending results were set aside"
    );
    assert_eq!(next["action"], "local_cashout");
    Ok(())
}

fn init_search() -> TestResult<Search> {
    let ws = tempdir()?;
    let root = ws.path().join("attack");
    let search = Search { ws, root };
    let contract = read_json(resolve_fixture_dir("managed").join("workspace/work/contract.json"))?;
    search.record("init", None, contract)?;
    Ok(search)
}

#[test]
fn preserve_authored_lineage_through_admission_and_render() -> TestResult {
    let ws = copy_fixture("managed")?;
    let root = ws.path().join("projects/graphs/attacks");
    let search = Search { ws, root };
    let dir = search.root.join("continuation");
    fs::create_dir_all(dir.join("study"))?;
    let src = resolve_fixture_dir("native-only").join("workspace/attack/demo");
    for rel in [
        "problem.json",
        "novelty.md",
        "study/problem.md",
        "study/prove-the-barrier-first.md",
        "preconditions.json",
        "openings.json",
        "ranking.json",
    ] {
        fs::copy(src.join(rel), dir.join(rel))?;
    }
    let path = dir.join("LINEAGE.md");
    let authored = b"# Local argument\r\n\r\nCompare the path and the cycle.  \r\n";
    fs::write(&path, authored)?;
    let mut spec = read_json(search.ws.path().join("work/main.json"))?;
    spec["slug"] = json!("continuation");
    spec["logical_parent"] = json!(NODE_ID);
    let proposal = search.record("propose", None, spec)?;
    let id = proposal["proposal_id"].as_str().ok_or("proposal")?;
    approve_packet(&search, id, "proposal")?;
    search.record("admit", Some(id), json!({}))?;
    assert_eq!(fs::read(&path)?, authored);
    search.record("render", None, json!({}))?;
    assert!(
        fs::read(&path)? == authored,
        "render overwrote pre-admission LINEAGE.md"
    );
    use exactory_core::math_search::{NativeAuditRequest, audit_native_attacks};
    let audit = audit_native_attacks(
        &fs::canonicalize(search.ws.path())?,
        Path::new("projects/graphs/attacks"),
        &NativeAuditRequest {
            slugs: vec!["continuation".into()],
            markdown_files: vec![
                "projects/graphs/attacks/SEARCH_TREE.md".into(),
                "final/math/SUMMARY.md".into(),
            ],
            ..Default::default()
        },
    )?;
    assert!(audit.findings.is_empty(), "{:?}", audit.findings);
    assert!(audit.ok && audit.complete);
    for path in [
        "projects/graphs/attacks/SEARCH_TREE.md",
        "final/math/SUMMARY.md",
    ] {
        assert!(
            audit.links.iter().any(|row| row["path"] == path
                && row["target"] == "projects/graphs/attacks/continuation/LINEAGE.generated.md"),
            "{:?}",
            audit.links
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn allow_read_only_archive_member_inspection() -> TestResult {
    // Cargo sets loader variables that the archive gate must reject.
    if std::env::var_os("EXACTORY_TEST_ARCHIVE_CLEAN").is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "allow_read_only_archive_member_inspection"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("EXACTORY_TEST_ARCHIVE_CLEAN", "1")
            .status()?;
        assert!(status.success());
        return Ok(());
    }
    let search = init_search()?;
    let lineage = search.root.join("demo/LINEAGE.md");
    fs::write(&lineage, b"Live notes\n")?;
    // Create the reported archive exclusively. Never overwrite a pre-existing backup.
    let archive = tempfile::Builder::new()
        .prefix("backup")
        .suffix(".tar.gz")
        .rand_bytes(0)
        .tempfile_in("/tmp")
        .or_else(|_| {
            tempfile::Builder::new()
                .prefix("backup-")
                .suffix(".tar.gz")
                .tempfile_in("/tmp")
        })?;
    let encoder = flate2::write::GzEncoder::new(archive.as_file(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    tar.append_path_with_name(&lineage, "attack/demo/LINEAGE.md")?;
    tar.into_inner()?.finish()?;
    let decision = evaluate_attack_files_gate(
        search.ws.path(),
        &ToolAction::RunCommand {
            command: format!(
                "tar -xOf {} attack/demo/LINEAGE.md",
                archive.path().display()
            ),
        },
    );
    assert_eq!(fs::read(lineage)?, b"Live notes\n");
    assert_eq!(decision, GateDecision::Allow);
    Ok(())
}

#[test]
fn deny_pre_tool_use_without_a_shell_command() -> TestResult {
    let ws = tempdir()?;
    let response = execute_plugin_hook(
        PluginHost::Antigravity,
        HookEvent::PreToolUse,
        HookTarget::GuardAttackFiles,
        None,
        &json!({
            "cwd": ws.path(), "conversationId": "conv-1", "toolCall": {"name": "run_command", "args": {}}
        })
        .to_string(),
    );
    assert_eq!(response.exit_code, 0);
    let payload: Value = serde_json::from_str(response.stdout.as_deref().ok_or("hook output")?)?;
    assert_eq!(payload["decision"], "deny");
    Ok(())
}
