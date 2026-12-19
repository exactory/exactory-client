use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::math_search::{
    add_journal_move, compute_attack_status, finish_attack, init_attack, plan_attack, rank_attack,
    stall_attack,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const CLI_PATH: &str = env!("CARGO_BIN_EXE_exactory");
const MANAGED_ROOT: &str = "projects/graphs/attacks";
const WRAPPER_NAMES: [&str; 9] = [
    "check", "cohort", "derive", "draft", "lab", "math", "problem", "research", "review",
];

fn resolve_plugin_bin() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin")
}

fn resolve_fixture_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/v0952")
        .join(name)
}

fn read_json(path: impl AsRef<Path>) -> TestResult<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn parse_output(out: &Output) -> TestResult<Value> {
    assert!(
        out.status.success(),
        "{:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

// New display fields are allowed. Every field captured from the release remains binding.
fn assert_frozen_fields(actual: &Value, expected: &Value) {
    if let Some(fields) = expected.as_object() {
        for (key, value) in fields {
            assert!(
                actual.get(key).is_some(),
                "missing historical field {key} in {actual}"
            );
            assert_frozen_fields(&actual[key], value);
        }
    } else {
        assert_eq!(actual, expected);
    }
}

#[derive(PartialEq, Eq)]
struct Entry {
    kind: fs::FileType,
    length: u64,
    modified: SystemTime,
    permissions: fs::Permissions,
    #[cfg(unix)]
    identity: (u64, u64),
    link: Option<PathBuf>,
    content: Option<(String, Vec<u8>)>,
}

type Snapshot = BTreeMap<PathBuf, Entry>;

fn snapshot_tree(root: &Path) -> TestResult<Snapshot> {
    let mut entries = Snapshot::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let meta = fs::symlink_metadata(&path)?;
        let content = if meta.is_file() {
            let bytes = fs::read(&path)?;
            Some((compute_sha256_hex(&bytes), bytes))
        } else {
            None
        };
        if meta.is_dir() {
            for item in fs::read_dir(&path)? {
                pending.push(item?.path());
            }
        }
        entries.insert(
            path.strip_prefix(root)?.to_path_buf(),
            Entry {
                kind: meta.file_type(),
                length: meta.len(),
                modified: meta.modified()?,
                permissions: meta.permissions(),
                #[cfg(unix)]
                identity: (meta.dev(), meta.ino()),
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

#[cfg(unix)]
fn set_fixture_permissions(path: &Path, restricted: bool) -> TestResult {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_symlink() {
        return Ok(());
    }
    let mode = if meta.is_dir() { 0o700 } else { 0o600 };
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if restricted { mode & !0o200 } else { mode }),
    )?;
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            set_fixture_permissions(&entry?.path(), restricted)?;
        }
    }
    Ok(())
}

struct Sandbox {
    dir: TempDir,
    workspace: PathBuf,
    cwd: PathBuf,
}

impl Sandbox {
    fn create() -> TestResult<Self> {
        let dir = tempdir()?;
        let workspace = dir.path().join("fixture/workspace with spaces");
        let cwd = dir.path().join("sentinel");
        fs::create_dir_all(&workspace)?;
        fs::create_dir(&cwd)?;
        fs::create_dir(dir.path().join("home"))?;
        fs::write(cwd.join("untouched.txt"), "outside the workspace\n")?;
        Ok(Self {
            dir,
            workspace,
            cwd,
        })
    }

    fn load(name: &str) -> TestResult<(Self, Value)> {
        let sandbox = Self::create()?;
        let source = resolve_fixture_dir(name);
        let expected = read_json(source.join("expected.json"))?;
        let dest = sandbox
            .workspace
            .parent()
            .ok_or("missing fixture directory")?;
        for file in ["README.md", "expected.json"] {
            fs::copy(source.join(file), dest.join(file))?;
        }
        let mut hashes = json!({});
        for (relative, entry) in snapshot_tree(&source.join("workspace"))? {
            let path = sandbox.workspace.join(&relative);
            if entry.kind.is_dir() {
                fs::create_dir_all(path)?;
            } else {
                let (sha, bytes) = entry.content.ok_or("nonregular fixture file")?;
                hashes[relative.to_str().ok_or("fixture path")?] = json!(sha);
                fs::write(path, bytes)?;
            }
        }
        assert_eq!(hashes, expected["files"], "historical file digest drift");
        // Git does not retain empty directories from math init.
        let attack = sandbox
            .workspace
            .join(expected["attack_root"].as_str().ok_or("attack root")?)
            .join("demo");
        for dir in ["deterministic", "units"] {
            fs::create_dir_all(attack.join(dir))?;
        }
        Ok((sandbox, expected))
    }

    fn resolve_workspace_arg(&self) -> TestResult<&str> {
        self.workspace
            .to_str()
            .ok_or_else(|| "non-UTF-8 workspace".into())
    }

    fn build_command(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.current_dir(&self.cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.dir.path().join("home"))
            .env("XDG_CONFIG_HOME", self.dir.path().join("home/config"))
            .env("EXACTORY_UPDATE_MODE", "off");
        cmd
    }

    fn inspect_twice(&self, args: &[&str]) -> TestResult<Output> {
        let first = self.inspect(args, None)?;
        let second = self.inspect(args, None)?;
        assert_eq!(first.status, second.status, "{args:?}");
        assert_eq!(first.stdout, second.stdout, "{args:?}");
        Ok(first)
    }

    // Include the copied fixture, the unrelated caller's directory and the isolated home.
    // Take a fresh pair of snapshots even for a command expected to fail.
    fn inspect(&self, args: &[&str], payload: Option<&str>) -> TestResult<Output> {
        let before = snapshot_tree(self.dir.path())?;
        let mut cmd = self.build_command(CLI_PATH);
        cmd.args(args);
        let output = if let Some(input) = payload {
            let mut child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            child
                .stdin
                .take()
                .ok_or("hook stdin")?
                .write_all(input.as_bytes())?;
            child.wait_with_output()?
        } else {
            cmd.output()?
        };
        let after = snapshot_tree(self.dir.path())?;
        let changed: BTreeSet<_> = before
            .keys()
            .chain(after.keys())
            .filter(|p| before.get(*p) != after.get(*p))
            .collect();
        assert!(
            changed.is_empty(),
            "read-only {args:?} {payload:?} changed {changed:?}"
        );
        Ok(output)
    }
}

#[cfg(unix)]
impl Drop for Sandbox {
    fn drop(&mut self) {
        // Restore directory write access for TempDir, even after an assertion failure.
        let _ = set_fixture_permissions(&self.workspace, false);
    }
}

fn check_frozen_reads(name: &str) -> TestResult {
    let (sandbox, expected) = Sandbox::load(name)?;
    let ws = sandbox.resolve_workspace_arg()?;
    let root = expected["attack_root"].as_str().ok_or("attack root")?;
    let mut calls = vec![
        ("math status", None),
        ("math budget", None),
        ("math task list", None),
        ("math check-problem", None),
    ];
    if name == "managed" {
        assert_eq!(root, MANAGED_ROOT);
        calls.extend([
            ("research record-check", None),
            ("research status --summary", None),
            ("research next --summary", None),
            ("search status", None),
            ("search guard-status", None),
            ("search next", None),
            ("search strategy-context", None),
            ("search review-packet proposal-000002", None),
            ("search review-packet", None),
            ("search audit", None),
            (
                "search review-packet proposal-999999",
                Some("unknown_review_target"),
            ),
        ]);
    } else {
        assert_eq!(root, "attack");
        assert!(!sandbox.workspace.join("attack/.search").try_exists()?);
        assert!(!sandbox.workspace.join(".exactory").try_exists()?);
        calls.extend([
            ("search status", Some("tree.json")),
            ("search next", Some("tree.json")),
            ("research record-check", Some("store_missing")),
        ]);
    }
    for restricted in [true, false] {
        #[cfg(unix)]
        set_fixture_permissions(&sandbox.workspace, restricted)?;
        #[cfg(not(unix))]
        if restricted {
            continue;
        }
        let mut hooks = Vec::new();
        for &(key, error) in &calls {
            let (group, subcommand) = key.split_once(' ').ok_or("missing subcommand")?;
            let mut args = if group == "research" {
                vec!["research", "--workspace", ws]
            } else {
                vec!["math", "--workspace-root", ws, "--attack-root", root]
            };
            if group == "search" {
                args.push("search");
            }
            args.extend(subcommand.split_ascii_whitespace());
            match group {
                "math" => args.push("demo"),
                "search" => args.push("--json"),
                _ => {}
            }
            let output = sandbox.inspect_twice(&args)?;
            if let Some(code) = error {
                let stderr = String::from_utf8(output.stderr)?;
                assert!(
                    !output.status.success() && stderr.contains(code),
                    "{key}: {stderr}"
                );
            } else {
                let fields = expected.get(key).ok_or_else(|| format!("missing {key}"))?;
                assert_frozen_fields(&parse_output(&output)?, fields);
            }
            let command = args
                .iter()
                .map(|arg| {
                    if *arg == ws {
                        format!("'{ws}'")
                    } else {
                        arg.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            hooks.push(
                json!({
                    "cwd": sandbox.cwd, "session_id": "resume", "tool_name": "Bash",
                    "tool_input": {"command": format!("exactory {command}")},
                    "tool_response": {"isError": error.is_some()}
                })
                .to_string(),
            );
        }
        for payload in hooks {
            for _ in 0..2 {
                let result = sandbox.inspect(
                    &[
                        "plugin",
                        "hook",
                        "--host",
                        "claude",
                        "--event",
                        "post-tool-use",
                        "record-attack-activity",
                    ],
                    Some(&payload),
                )?;
                assert!(result.status.success(), "{:?}", result.stderr);
            }
        }
    }
    Ok(())
}

fn check_native_variants() -> TestResult {
    let (native, expected) = Sandbox::load("native-only")?;
    let (managed, shared) = Sandbox::load("managed")?;
    let ws = native.resolve_workspace_arg()?;
    let root = native.workspace.join("attack");
    for dir in [".exactory", "research"] {
        fs::rename(managed.workspace.join(dir), native.workspace.join(dir))?;
    }
    let status = ["math", "--workspace-root", ws, "status", "demo"];
    let check = ["research", "--workspace", ws, "record-check"];
    assert_frozen_fields(
        &parse_output(&native.inspect_twice(&check)?)?,
        &shared["research record-check"],
    );
    assert_frozen_fields(
        &parse_output(&native.inspect_twice(&status)?)?,
        &expected["math status"],
    );
    let unknown = native.inspect_twice(&[
        "math",
        "--workspace-root",
        ws,
        "check-problem",
        "wrong-slug",
    ])?;
    assert!(!unknown.status.success());
    finish_attack(&root, "demo")?;
    assert_eq!(
        parse_output(&native.inspect_twice(&status)?)?["stage"],
        "finished (solved-in-literature)"
    );
    fs::write(root.join("demo/journal.jsonl"), b"{\n")?;
    let malformed = native.inspect_twice(&["math", "--workspace-root", ws, "budget", "demo"])?;
    assert!(!malformed.status.success());
    Ok(())
}

fn check_managed_variants() -> TestResult {
    let (sandbox, expected) = Sandbox::load("managed")?;
    let ws = sandbox.resolve_workspace_arg()?;
    let tree = sandbox
        .workspace
        .join(MANAGED_ROOT)
        .join(".search/tree.json");
    let next = [
        "math",
        "--workspace-root",
        ws,
        "--attack-root",
        MANAGED_ROOT,
        "search",
        "next",
        "--json",
    ];
    let base = read_json(&tree)?;
    // A standalone neighbour must not inherit the nested controller.
    init_attack(&sandbox.workspace.join("attack"), "neighbour", None)?;
    let missing =
        sandbox.inspect_twice(&["math", "--workspace-root", ws, "search", "status", "--json"])?;
    assert!(!missing.status.success());
    for name in ["pause", "end-objective"] {
        let case = &expected["control_variants"][name];
        let mut variant = base.clone();
        variant["events"]
            .as_array_mut()
            .ok_or("events")?
            .push(case["event"].clone());
        fs::write(&tree, serde_json::to_vec(&variant)?)?;
        assert_frozen_fields(
            &parse_output(&sandbox.inspect_twice(&next)?)?,
            &case["next"],
        );
    }
    let golden = read_json(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../exactory-core/tests/fixtures/v0950_golden_math_search.json"),
    )?;
    fs::write(&tree, serde_json::to_vec(&golden["tree_before_deliver"])?)?;
    let resolved = parse_output(&sandbox.inspect_twice(&next)?)?;
    assert_eq!(resolved["action"], "resolved");
    assert_eq!(resolved["proof_status"], "proved");
    fs::write(&tree, b"{")?;
    assert!(!sandbox.inspect_twice(&next)?.status.success());

    let check = ["research", "--workspace", ws, "record-check"];
    let store = sandbox.workspace.join(".exactory/store-v2.json");
    let object = compute_sha256_hex(&fs::read(sandbox.workspace.join("work/observation.md"))?);
    fs::remove_file(
        sandbox
            .workspace
            .join("research/sources/objects")
            .join(object),
    )?;
    let missing = sandbox.inspect_twice(&check)?;
    assert!(!missing.status.success());
    let report: Value = serde_json::from_slice(&missing.stdout)?;
    assert_eq!(report["ready"], false);
    assert_eq!(report["checked_artifacts"], 1);
    fs::write(store, b"{")?;
    assert!(!sandbox.inspect_twice(&check)?.status.success());
    Ok(())
}

#[test]
fn inspect_native_only_history_without_creating_state() -> TestResult {
    check_native_variants()?;
    check_frozen_reads("native-only")
}

#[test]
fn inspect_managed_history_without_changing_records_or_views() -> TestResult {
    check_managed_variants()?;
    check_proposal_review_replay()?;
    check_frozen_reads("managed")
}

// Use a different writable copy. Bind an independent approval to the historical packet.
fn check_proposal_review_replay() -> TestResult {
    let (sandbox, expected) = Sandbox::load("managed")?;
    let packet = &expected["search review-packet proposal-000002"];
    let digest = &packet["packet_sha256"];
    let target = &packet["target_id"];
    let artifact = serde_json::to_vec(&json!({
        "target_id": target, "decision": "approve", "packet_sha256": digest, "reviewer_id": "second-reader",
        "subagent_id": "fresh-session", "blocking_objections": []
    }))?;
    let path = "work/second-approval.json";
    fs::write(sandbox.workspace.join(path), &artifact)?;
    let spec = json!({
        "target_id": target, "kind": "proposal", "decision": "approve", "blocking_objections": [],
        "reviewer": {"id": "second-reader", "attestation_id": "isolated-same-family:second",
            "isolated_subagent": {"host": "antigravity", "model_family": "google", "subagent_id": "fresh-session",
                "blind_packet_sha256": digest, "artifact_path": path, "artifact_sha256": compute_sha256_hex(&artifact),
                "author_context_excluded": true}},
        "findings": {"statement": "The alternative route is relevant."}
    });
    let spec_path = sandbox.workspace.join("work/second-review.json");
    fs::write(&spec_path, serde_json::to_vec(&spec)?)?;
    let review = || -> TestResult<Value> {
        parse_output(
            &sandbox
                .build_command(CLI_PATH)
                .args([
                    "math",
                    "--workspace-root",
                    sandbox.resolve_workspace_arg()?,
                    "--attack-root",
                    MANAGED_ROOT,
                    "search",
                    "review",
                    "--request-id",
                    "approve-second",
                    "--expected-revision",
                    "6",
                    "--json",
                    "--spec",
                ])
                .arg(&spec_path)
                .output()?,
        )
    };
    let receipt = review()?;
    assert_eq!(receipt["revision"], 7);
    assert_eq!(receipt["result"]["review_id"], "review-000002");
    let tree = sandbox
        .workspace
        .join(MANAGED_ROOT)
        .join(".search/tree.json");
    let committed = fs::read(&tree)?;
    let doc: Value = serde_json::from_slice(&committed)?;
    assert_eq!(doc["events"].as_array().map(Vec::len), Some(7));
    let payload = &doc["events"][6]["payload"];
    assert_eq!(payload["spec"]["target_id"], *target);
    assert_eq!(payload["admission"]["reviewed_packet_sha256"], *digest);
    assert_eq!(review()?, receipt);
    assert_eq!(fs::read(tree)?, committed);
    Ok(())
}

#[test]
fn relocate_leading_workspace_to_collect_on_the_research_wrapper() -> TestResult {
    let (sandbox, _) = Sandbox::load("managed")?;
    let ws = sandbox.resolve_workspace_arg()?;
    // A missing collection exercises the selected store without contacting an external service.
    let options = [
        "--resume",
        "no-such-cohort",
        "--request-id",
        "collect-test",
        "--max-requests",
        "1",
    ];
    let canonical = sandbox
        .build_command(CLI_PATH)
        .args(["cohort", "collect", "--workspace", ws])
        .args(options)
        .output()?;
    assert!(
        String::from_utf8_lossy(&canonical.stderr).contains("unknown collection 'no-such-cohort'")
    );
    let run_legacy = |prefix: &[&str]| {
        sandbox
            .build_command(resolve_plugin_bin().join("exactory-research"))
            .env("EXACTORY_BIN", CLI_PATH)
            .args(prefix)
            .arg("collect")
            .args(options)
            .output()
    };
    for legacy in [
        run_legacy(&["--workspace", ws])?,
        run_legacy(&[&format!("--workspace={ws}")])?,
    ] {
        assert_eq!(
            String::from_utf8(legacy.stderr)?,
            String::from_utf8_lossy(&canonical.stderr)
        );
        assert_eq!(legacy.status.code(), canonical.status.code());
        assert_eq!(legacy.stdout, canonical.stdout);
    }
    Ok(())
}

#[test]
fn ship_all_nine_executable_wrappers_as_regular_files() -> TestResult {
    let bin = resolve_plugin_bin();
    let mut invalid = Vec::new();
    for name in WRAPPER_NAMES {
        let path = bin.join(format!("exactory-{name}"));
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_symlink() || !metadata.is_file() {
            invalid.push(name);
            continue;
        }
        #[cfg(unix)]
        assert_ne!(
            metadata.permissions().mode() & 0o111,
            0,
            "{} is not executable",
            path.display()
        );
    }
    assert!(
        invalid.is_empty(),
        "nonregular compatibility wrappers: {invalid:?}"
    );
    Ok(())
}

fn build_audit_workspace(workspace: &Path) -> TestResult {
    let source = resolve_fixture_dir("native-only").join("workspace/attack/demo");
    let root = workspace.join("attack");
    init_attack(&root, "root", None)?;
    fs::copy(source.join("problem.json"), root.join("root/problem.json"))?;
    let mut row = read_json(source.join("journal.jsonl"))?;
    row.as_object_mut().ok_or("move")?.remove("problem_digest");
    row["costs_paid"] = json!([]);
    for (slug, count) in [("a", 1), ("b", 2)] {
        init_attack(&root, slug, Some("root"))?;
        let attack = root.join(slug);
        for rel in [
            "problem.json",
            "preconditions.json",
            "ranking.json",
            "study/problem.md",
            "study/prove-the-barrier-first.md",
            "novelty.md",
        ] {
            fs::copy(source.join(rel), attack.join(rel))?;
        }
        plan_attack(&root, slug)?;
        rank_attack(&root, slug)?;
        for n in 1..=count {
            let mut entry = row.clone();
            entry["move"] = json!(n);
            entry["closes"] = json!(n == count);
            entry["action"] = json!("Inspect the endpoint of a longest simple path.");
            entry["output"] = if slug == "a" {
                json!("The second neighbour closes a cycle. See [data](units/1/data.txt).")
            } else if n == count {
                json!("The second neighbour closes a cycle.")
            } else {
                json!("All neighbours are on the path.")
            };
            add_journal_move(&root, slug, entry)?;
        }
        stall_attack(&root, slug)?;
        let unit = attack.join("units/1");
        fs::create_dir(&unit)?;
        let (statement, evidence) = if slug == "a" {
            fs::write(
                unit.join("A.md"),
                "The second neighbour closes a cycle. See [example](data.txt).\n",
            )?;
            fs::write(unit.join("data.txt"), "0 1 2 0\n")?;
            (
                "A cycle exists by the [path argument](A.md).",
                vec!["units/1/A.md", "units/1/data.txt"],
            )
        } else {
            fs::write(
                unit.join("B.md"),
                "The last vertex has two neighbours on the path.\n",
            )?;
            ("The longest path contains a cycle.", vec!["units/1/B.md"])
        };
        let metadata = serde_json::to_vec(&json!({
            "form": "full-proof", "statement": statement, "novelty": "Elementary proof.",
            "moves": (1..=count).collect::<Vec<_>>(), "costs": [], "evidence": evidence
        }))?;
        fs::write(unit.join("unit.json"), &metadata)?;
        // Preserve the v0.95.2 metadata-only stamp so exactly three evidence files are unbound.
        fs::write(
            unit.join("check-unit.json"),
            serde_json::to_vec(&json!({
                "unit_sha256": compute_sha256_hex(&metadata)
            }))?,
        )?;
        fs::write(
            unit.join("draft.md"),
            "The path and the second edge form a cycle.",
        )?;
        fs::write(
            unit.join("evaluation.md"),
            "The path is finite and has distinct vertices.",
        )?;
        finish_attack(&root, slug)?;
        assert_eq!(
            compute_attack_status(&root, slug)?["stage"],
            "finished (cashed-out)"
        );
    }
    assert_eq!(
        compute_attack_status(&root, "root")?["children"],
        json!(["a", "b"])
    );
    fs::write(
        root.join("SEARCH_TREE.md"),
        "[A](a/units/1/A.md) [section](a/units/1/A.md#proof) [B](b/units/1/B.md)\n",
    )?;
    let work = workspace.join("work");
    fs::create_dir(&work)?;
    fs::copy(root.join("a/units/1/A.md"), work.join("ORIGINAL-A.md"))?;
    for (name, link) in [
        ("COMPILATION-1", "a/units/1/A.md"),
        ("COMPILATION-2", "b/units/1/B.md"),
        ("CHECKPOINT", "a/units/1/A.md"),
    ] {
        fs::write(
            work.join(format!("{name}.md")),
            format!("[proof](../attack/{link})\n"),
        )?;
    }
    Ok(())
}

#[test]
fn audit_two_finished_children_and_nine_markdown_links_without_writes() -> TestResult {
    let sandbox = Sandbox::create()?;
    build_audit_workspace(&sandbox.workspace)?;
    let output = sandbox.inspect_twice(&[
        "math",
        "--workspace-root",
        sandbox.resolve_workspace_arg()?,
        "audit",
        "--slug",
        "root",
        "--markdown",
        "attack/SEARCH_TREE.md",
        "--markdown",
        "work/COMPILATION-1.md",
        "--markdown",
        "work/COMPILATION-2.md",
        "--markdown",
        "work/CHECKPOINT.md",
        "--json",
    ])?;
    let report = parse_output(&output)?;
    assert_frozen_fields(
        &report,
        &json!({
            "schema_version": 1, "command": "math audit", "read_only": true, "ok": true, "complete": true,
            "summary": {
                "attacks": 3, "children": 2, "finished": 2, "unfinished": 1, "invalid_finishes": 0,
                "journal_moves": 3, "units": 2, "evidence_entries": 3, "evidence_files": 3,
                "stale_units": 0, "stale_evidence": 0, "unbound_evidence": 3,
                "local_links": 9, "unique_targets": 3, "missing_links": 0, "unsafe_links": 0, "errors": 0
            }
        }),
    );
    assert_eq!(report["attacks"].as_array().map(Vec::len), Some(3));
    assert_eq!(report["links"].as_array().map(Vec::len), Some(9));
    Ok(())
}
