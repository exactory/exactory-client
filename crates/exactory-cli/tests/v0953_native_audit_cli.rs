// The native audit uses descriptor-relative reads on Unix.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::SystemTime;

use assert_cmd::Command;
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::math_search::{add_journal_move, finish_attack, init_attack, stall_attack};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir_in};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROOF: &str = "attack/a/units/1/A.md";
const ORIGINAL: &str = "work/ORIGINAL-A.md";
const DATA: &str = "attack/a/units/1/data.txt";
const DATA_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const MARKDOWN: [&str; 8] = [
    "--markdown",
    "attack/SEARCH_TREE.md",
    "--markdown",
    "work/COMPILATION-1.md",
    "--markdown",
    "work/COMPILATION-2.md",
    "--markdown",
    "work/CHECKPOINT.md",
];

#[derive(Eq, PartialEq)]
struct Entry {
    mode: u32,
    identity: (u64, u64),
    length: u64,
    modified: SystemTime,
    link: Option<PathBuf>,
    content: Option<(String, Vec<u8>)>,
}

fn snapshot_tree(root: &Path) -> TestResult<BTreeMap<PathBuf, Entry>> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            for child in fs::read_dir(&path)? {
                pending.push(child?.path());
            }
        }
        let content = if meta.is_file() {
            let bytes = fs::read(&path)?;
            Some((compute_sha256_hex(&bytes), bytes))
        } else {
            None
        };
        entries.insert(
            path.strip_prefix(root)?.to_owned(),
            Entry {
                mode: meta.mode(), // Includes the file type.
                identity: (meta.dev(), meta.ino()),
                length: meta.len(),
                modified: meta.modified()?,
                link: meta
                    .is_symlink()
                    .then(|| fs::read_link(&path))
                    .transpose()?,
                content,
            },
        );
    }
    Ok(entries)
}

fn prepare_attack(root: &Path, slug: &str) -> TestResult<Value> {
    let demo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/v0952/native-only/workspace/attack/demo");
    init_attack(root, slug, Some("root"))?;
    for file in [
        "problem.json",
        "preconditions.json",
        "openings.json",
        "ranking.json",
        "study/problem.md",
        "study/prove-the-barrier-first.md",
        "novelty.md",
        "tasks.json",
    ] {
        fs::copy(demo.join(file), root.join(slug).join(file))?;
    }
    let mut row: Value = serde_json::from_slice(&fs::read(demo.join("journal.jsonl"))?)?;
    row.as_object_mut()
        .ok_or("invalid move")?
        .remove("problem_digest");
    row["costs_paid"] = json!([]);
    Ok(row)
}

fn build_workspace(workspace: &Path) -> TestResult {
    let root = workspace.join("attack");
    init_attack(&root, "root", None)?;
    for (slug, count) in [("a", 1), ("b", 2)] {
        let mut row = prepare_attack(&root, slug)?;
        for n in 1..=count {
            row["move"] = json!(n);
            row["closes"] = json!(n == count);
            row["action"] = json!("Inspect the endpoint of a longest path.");
            row["output"] = if slug == "a" {
                json!("A cycle exists. See [data](units/1/data.txt).")
            } else if n == count {
                json!("The second neighbour closes a cycle.")
            } else {
                json!("All neighbours are on the path.")
            };
            add_journal_move(&root, slug, row.clone())?;
        }
        stall_attack(&root, slug)?;
        let unit = root.join(slug).join("units/1");
        fs::create_dir(&unit)?;
        let (statement, evidence) = if slug == "a" {
            fs::write(workspace.join(PROOF), "Proof with [data](data.txt).\n")?;
            fs::write(workspace.join(DATA), "abc")?;
            (
                "See [proof](A.md).",
                vec!["units/1/A.md", "units/1/data.txt"],
            )
        } else {
            fs::write(unit.join("B.md"), "The second neighbour closes a cycle.")?;
            ("A cycle exists.", vec!["units/1/B.md"])
        };
        let metadata = serde_json::to_vec(&json!({
            "form":"full-proof", "statement":statement, "novelty":"Elementary proof.",
            "moves": (1..=count).collect::<Vec<_>>(), "costs":[], "evidence":evidence
        }))?;
        fs::write(unit.join("unit.json"), &metadata)?;
        // A historical stamp leaves the proof bytes available for independent comparisons.
        fs::write(
            unit.join("check-unit.json"),
            json!({"unit_sha256":compute_sha256_hex(&metadata)}).to_string(),
        )?;
        fs::write(
            unit.join("draft.md"),
            "The path and the second edge form a cycle.",
        )?;
        fs::write(
            unit.join("evaluation.md"),
            "The path has distinct vertices.",
        )?;
        finish_attack(&root, slug)?;
    }
    fs::write(
        root.join("SEARCH_TREE.md"),
        "[A](a/units/1/A.md) [again](a/units/1/A.md#proof) [B](b/units/1/B.md)",
    )?;
    fs::create_dir(workspace.join("work"))?;
    fs::copy(workspace.join(PROOF), workspace.join(ORIGINAL))?;
    fs::copy(workspace.join(DATA), workspace.join("work/original.txt"))?;
    for (name, target) in [
        ("COMPILATION-1", PROOF),
        ("COMPILATION-2", "attack/b/units/1/B.md"),
        ("CHECKPOINT", PROOF),
    ] {
        fs::write(
            workspace.join(format!("work/{name}.md")),
            format!("[proof](../{target})"),
        )?;
    }
    Ok(())
}

struct Fixture {
    dir: TempDir,
    workspace: PathBuf,
}

impl Fixture {
    fn create() -> TestResult<Self> {
        let dir = tempdir_in(std::env::temp_dir().canonicalize()?)?;
        let workspace = dir.path().join("workspace with spaces");
        for name in [
            "home",
            "config",
            "state",
            "tmp",
            "plugin/bin",
            "plugin/.claude-plugin",
        ] {
            fs::create_dir_all(dir.path().join(name))?;
        }
        fs::write(
            dir.path().join("plugin/.claude-plugin/plugin.json"),
            r#"{"name":"exactory","version":"9.9.9"}"#,
        )?;
        build_workspace(&workspace)?;
        Ok(Self { dir, workspace })
    }

    fn command(&self, program: &Path) -> Command {
        let root = self.dir.path();
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.workspace)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("TMPDIR", root.join("tmp"))
            .env("EXACTORY_PLUGIN_ROOT", root.join("plugin"))
            .env("EXACTORY_UPDATE_MODE", "auto");
        cmd
    }

    fn cli(&self) -> Command {
        self.command(assert_cmd::cargo::cargo_bin!("exactory"))
    }

    fn inspect(&self, cmd: &mut Command, code: i32) -> TestResult<Output> {
        let mut run = || -> TestResult<Output> {
            let before = snapshot_tree(self.dir.path())?;
            let result = cmd.assert();
            let after = snapshot_tree(self.dir.path())?;
            for path in before.keys().chain(after.keys()) {
                assert!(
                    before.get(path) == after.get(path),
                    "{cmd:?} changed {path:?}"
                );
            }
            Ok(result.try_code(code)?.get_output().clone())
        };
        let first = run()?;
        let second = run()?;
        assert_eq!(first.stdout, second.stdout);
        assert_eq!(first.stderr, second.stderr);
        Ok(first)
    }

    fn audit(&self, args: &[&str], code: i32) -> TestResult<Output> {
        self.inspect(self.cli().args(["math", "audit"]).args(args), code)
    }

    fn report(&self, args: &[&str], code: i32) -> TestResult<Value> {
        Ok(serde_json::from_slice(&self.audit(args, code)?.stdout)?)
    }
}

#[test]
fn audit_formats_the_same_nine_links_and_full_digests_without_updates() -> TestResult {
    let fixture = Fixture::create()?;
    let pretty = fixture.audit(&MARKDOWN, 0)?;
    let report: Value = serde_json::from_slice(&pretty.stdout)?;
    assert_eq!(
        pretty.stdout,
        format!("{}\n", serde_json::to_string_pretty(&report)?).as_bytes()
    );
    assert!(pretty.stderr.is_empty());
    assert_eq!(report["read_only"], true);
    assert_eq!(report["ok"], true);
    assert_eq!(report["complete"], true);
    assert_eq!(
        report["summary"],
        json!({
            "attacks":3, "children":2, "finished":2, "unfinished":1, "invalid_finishes":0,
            "journal_moves":3, "units":2, "evidence_entries":3, "evidence_files":3,
            "stale_units":0, "stale_evidence":0, "unbound_evidence":3, "local_links":9,
            "unique_targets":3, "missing_links":0, "unsafe_links":0, "errors":0
        })
    );
    let mut indexes = MARKDOWN;
    indexes[0] = "--index";
    let compact = fixture.inspect(
        fixture
            .cli()
            .env_remove("EXACTORY_PLUGIN_ROOT")
            .args(["math", "audit", "--json"])
            .args(indexes),
        0,
    )?;
    assert_eq!(compact.stdout, format!("{report}\n").as_bytes());
    let human = fixture.inspect(
        fixture
            .cli()
            .args(["math", "audit", "--human"])
            .args(MARKDOWN),
        0,
    )?;
    let text = String::from_utf8(human.stdout)?;
    assert!(text.contains("ATTACK") && text.contains("PARENT"));
    assert!(text.contains("9 local references, 3 unique targets"));
    assert!(text.ends_with("Result: PASS\n"));
    for path in [
        PROOF,
        DATA,
        "attack/b/units/1/B.md",
        "attack/a/units/1/unit.json",
    ] {
        let digest = compute_sha256_hex(&fs::read(fixture.workspace.join(path))?);
        assert!(text.contains(&digest), "{path}");
    }
    Ok(())
}

#[test]
fn audit_selects_subtrees_and_resolves_global_roots_from_an_unrelated_directory() -> TestResult {
    let fixture = Fixture::create()?;
    let single = fixture.report(&["--slug", "a"], 0)?;
    assert_eq!(single["summary"]["attacks"], 1);
    assert_eq!(single["summary"]["evidence_files"], 2);
    let mut args = MARKDOWN.to_vec();
    args.extend([
        "--slug",
        "a",
        "--slug",
        "root",
        "--index",
        "attack/SEARCH_TREE.md",
    ]);
    let all = fixture.report(&args, 0)?;
    assert_eq!(all["scope"]["slugs"], json!(["a", "root"]));
    assert_eq!(all["summary"]["attacks"], 3);
    assert_eq!(all["summary"]["local_links"], 9);
    assert_eq!(
        fixture.report(&MARKDOWN[2..], 0)?["summary"]["local_links"],
        6
    );

    let nested = fixture.workspace.join("records/native");
    fs::create_dir(fixture.workspace.join("records"))?;
    fs::rename(fixture.workspace.join("attack"), &nested)?;
    for root in [Path::new("records/native"), &nested] {
        let output = fixture.inspect(
            fixture
                .cli()
                .current_dir(fixture.dir.path())
                .env("EXACTORY_API_URL", "invalid configuration")
                .args([
                    "math",
                    "--workspace",
                    "workspace with spaces",
                    "--attack-root",
                ])
                .arg(root)
                .args(["audit", "--slug", "a"]),
            0,
        )?;
        let report: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(report["scope"]["attack_root"], "records/native");
        assert_eq!(report["summary"], single["summary"]);
    }
    Ok(())
}

#[test]
fn refuse_symlinked_roots_and_out_of_workspace_attacks() -> TestResult {
    let fixture = Fixture::create()?;
    let alias = fixture.dir.path().join("alias");
    symlink(&fixture.workspace, &alias)?;
    symlink("attack", fixture.workspace.join("linked"))?;
    let outside = fixture.dir.path().join("other");
    fs::create_dir(&outside)?;
    for (flag, root) in [
        ("--workspace-root", alias.as_path()),
        ("--attack-root", Path::new("linked")),
        ("--attack-root", outside.as_path()),
    ] {
        let output = fixture.inspect(fixture.cli().args(["math", "audit", flag]).arg(root), 1)?;
        let report: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(report["findings"][0]["code"], "unsafe_path");
        assert_eq!(report["complete"], false);
    }
    Ok(())
}

#[test]
fn audit_reports_missing_links_and_incomplete_requests_without_writes() -> TestResult {
    let fixture = Fixture::create()?;
    fs::write(
        fixture.workspace.join("work/CHECKPOINT.md"),
        "[lost](missing.md)",
    )?;
    let report = fixture.report(&MARKDOWN, 1)?;
    assert_eq!(report["summary"]["local_links"], 9);
    assert_eq!(report["summary"]["unique_targets"], 4);
    assert_eq!(report["summary"]["missing_links"], 1);
    assert_eq!(report["findings"][0]["code"], "missing_link");
    assert_eq!(report["findings"][0]["target"], "work/missing.md");
    let human = fixture.audit(&["--human", "--markdown", "work/CHECKPOINT.md"], 1)?;
    let text = String::from_utf8(human.stdout)?;
    assert!(text.contains("missing_link") && text.ends_with("Result: FAIL\n"));
    assert!(text.contains("line=1 column=1 target=work/missing.md"));
    for (flag, finding) in [
        ("--slug", "missing_attack"),
        ("--attack-root", "missing_attack_root"),
    ] {
        let missing = fixture.report(&[flag, "absent", "--json"], 1)?;
        assert_eq!(missing["ok"], false);
        assert_eq!(missing["complete"], false);
        assert_eq!(missing["findings"][0]["code"], finding);
    }
    symlink("ORIGINAL-A.md", fixture.workspace.join("work/link.md"))?;
    let unsafe_input = fixture.report(&["--markdown", "work/link.md"], 1)?;
    assert_eq!(unsafe_input["findings"][0]["code"], "unsafe_path");
    Ok(())
}

#[test]
fn human_findings_locate_links_in_journal_fields() -> TestResult {
    let fixture = Fixture::create()?;
    let sample = fixture.workspace.join("attack/sample");
    fs::create_dir(&sample)?;
    fs::write(sample.join("problem.json"), "{}")?;
    fs::write(
        sample.join("journal.jsonl"),
        json!({"move":1, "output":"First line\nSee [proof](missing.md)"}).to_string(),
    )?;
    let text = String::from_utf8(fixture.audit(&["--human", "--slug", "sample"], 1)?.stdout)?;
    let finding = text
        .lines()
        .find(|line| line.starts_with("missing_link"))
        .ok_or("missing finding")?;
    assert!(finding.contains("attack/sample/journal.jsonl"));
    assert!(finding.contains("line=2 column=5 target=attack/sample/missing.md"));
    assert!(finding.contains("move=1 pointer=/output"));
    Ok(())
}

#[test]
fn audit_compares_each_source_and_expected_digest_without_restamping() -> TestResult {
    let fixture = Fixture::create()?;
    let expected = compute_sha256_hex(&fs::read(fixture.workspace.join(ORIGINAL))?);
    let sources = [
        "--source",
        DATA,
        "work/original.txt",
        "--source",
        PROOF,
        ORIGINAL,
    ];
    let digests = ["--expect", DATA, DATA_SHA, "--expect", PROOF, &expected];
    let clean = fixture.report(&[sources, digests].concat(), 0)?;
    let evidence = &clean["attacks"][0]["units"][0]["evidence"];
    for i in [0, 1] {
        assert_eq!(evidence[i]["source"]["match"], true);
        assert_eq!(evidence[i]["digest_state"], "match");
    }
    let edited = "Changed proof with [data](data.txt).\n";
    fs::write(fixture.workspace.join(PROOF), edited)?;
    for (args, code) in [
        (sources, "source_mismatch"),
        (digests, "evidence_digest_mismatch"),
    ] {
        let report = fixture.report(&args, 1)?;
        assert_eq!(report["summary"]["errors"], 1);
        let finding = &report["findings"][0];
        assert_eq!(finding["code"], code);
        assert_eq!(finding["path"], PROOF);
        assert_eq!(finding["expected"], expected);
        let actual = compute_sha256_hex(edited.as_bytes());
        assert_eq!(finding["actual"], actual);
        let human = fixture.audit(&[&["--human"][..], &args].concat(), 1)?;
        let text = String::from_utf8(human.stdout)?;
        assert!(text.lines().any(|line| line.starts_with(code)
            && line.contains(&format!("expected={expected} actual={actual}"))));
    }
    Ok(())
}

#[test]
fn conflicting_expectations_mark_the_file_stale_in_either_order() -> TestResult {
    let fixture = Fixture::create()?;
    // Sort the mismatch after the real digest to catch first-digest selection.
    let wrong = "f".repeat(64);
    for (first, second) in [(DATA_SHA, wrong.as_str()), (wrong.as_str(), DATA_SHA)] {
        let report = fixture.report(&["--expect", DATA, first, "--expect", DATA, second], 1)?;
        assert_eq!(report["ok"], false);
        let file = &report["attacks"][0]["units"][0]["evidence"][1];
        assert_eq!(file["path"], DATA);
        assert_eq!(file["digest_state"], "mismatch");
        assert_eq!(report["summary"]["stale_evidence"], 1);
        assert_eq!(report["summary"]["unbound_evidence"], 2);
        assert_eq!(report["summary"]["errors"], 1);
        let finding = &report["findings"][0];
        assert_eq!(finding["code"], "evidence_digest_mismatch");
        assert_eq!(finding["path"], DATA);
        assert_eq!(finding["expected"], wrong);
        assert_eq!(finding["actual"], DATA_SHA);
    }
    Ok(())
}

#[test]
fn reject_malformed_options_before_inspection() -> TestResult {
    let fixture = Fixture::create()?;
    let uppercase = DATA_SHA.to_uppercase();
    for (args, diagnostic) in [
        (vec!["--slug"], "--slug"),
        (vec!["--slug", "root", "--slug", "../bad"], "slug"),
        (vec!["--expect", PROOF, "abc"], "SHA-256"),
        (vec!["--expect", PROOF, &uppercase], "SHA-256"),
        (vec!["--expect", PROOF], "--expect"),
        (vec!["--source", PROOF], "--source"),
        (vec!["--human", "--json"], "--json"),
        (vec!["--check"], "--check"),
        (vec!["--fix"], "--fix"),
        (vec!["--output", "report.json"], "--output"),
        (vec!["--request-id", "id"], "--request-id"),
        (vec!["--expected-revision", "1"], "--expected-revision"),
    ] {
        // Invalid input takes precedence even when the requested attack root is missing.
        let output = fixture.inspect(
            fixture
                .cli()
                .args(["math", "--attack-root", "absent", "audit"])
                .args(&args),
            2,
        )?;
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr)?;
        assert!(error.contains(diagnostic), "{args:?} produced {error}");
    }
    Ok(())
}

#[test]
fn run_installed_multicall_wrapper_and_activity_hook_without_writes() -> TestResult {
    let fixture = Fixture::create()?;
    let bin = fixture.dir.path().join("plugin/bin");
    for file in ["exactory-math", "_resolve_exactory.sh"] {
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../bin")
                .join(file),
            bin.join(file),
        )?;
    }
    fs::write(fixture.workspace.join("attack/a/activity.jsonl"), "{}\n")?;
    let args = ["--slug", "a", "--index", "attack/SEARCH_TREE.md", "--json"];
    let canonical = fixture.audit(&args, 0)?;
    let alias = fixture.inspect(
        fixture
            .command(&bin.join("exactory-math"))
            .env("EXACTORY_BIN", assert_cmd::cargo::cargo_bin!("exactory"))
            .arg("audit")
            .args(args),
        0,
    )?;
    assert_eq!(canonical.stdout, alias.stdout);
    assert_eq!(canonical.stderr, alias.stderr);
    for executable in ["exactory math", "exactory-math"] {
        fixture.inspect(
            fixture
                .cli()
                .args([
                    "plugin",
                    "hook",
                    "--host",
                    "claude",
                    "--event",
                    "post-tool-use",
                    "record-attack-activity",
                ])
                .write_stdin(
                    json!({
                        "cwd":fixture.workspace, "session_id":"audit", "tool_name":"Bash",
                        "tool_input":{"command":format!("{executable} audit {}", args.join(" "))},
                        "tool_response":{"isError":false}
                    })
                    .to_string(),
                ),
            0,
        )?;
    }
    Ok(())
}

#[test]
fn audit_succeeds_on_a_read_only_workspace() -> TestResult {
    let fixture = Fixture::create()?;
    let entries = snapshot_tree(&fixture.workspace)?;
    for path in entries.keys() {
        let path = fixture.workspace.join(path);
        let mode = if path.is_dir() { 0o555 } else { 0o444 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    let result = fixture.report(&MARKDOWN, 0);
    for (path, entry) in entries {
        fs::set_permissions(
            fixture.workspace.join(path),
            fs::Permissions::from_mode(entry.mode),
        )?;
    }
    assert_eq!(result?["summary"]["local_links"], 9);
    Ok(())
}

#[test]
fn accept_historical_problem_before_without_changing_the_journal_schema() -> TestResult {
    let fixture = Fixture::create()?;
    let root = fixture.workspace.join("attack");
    for slug in ["legacy", "recovery"] {
        let row = prepare_attack(&root, slug)?;
        let mut cmd = fixture.cli();
        cmd.env("EXACTORY_UPDATE_MODE", "off").args([
            "math",
            "journal",
            "add",
            slug,
            "--json",
            &row.to_string(),
        ]);
        if slug == "recovery" {
            cmd.args(["--problem-before", "attack/recovery/problem.json"]);
        }
        cmd.assert().success();
    }
    assert_eq!(
        fs::read(root.join("legacy/journal.jsonl"))?,
        fs::read(root.join("recovery/journal.jsonl"))?
    );
    Ok(())
}
