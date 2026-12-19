use std::collections::{BTreeMap, HashSet};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use crate::check::{
    BibEntry, extract_entry_arxiv_id, extract_entry_doi, extract_entry_hexagon_id, parse_bibtex,
};
use crate::fs_atomic::{
    compute_sha256_hex, read_confined_regular_file, read_regular_file, write_atomic_bytes,
};
use crate::math_search::{SearchCommandRequest, execute_search_command};
use crate::sources::{find_scholarly_source, find_scholarly_source_by_prefix};
use crate::store::compute_canonical_digest;
use crate::validation::{
    DEFAULT_JSON_MAX_DEPTH, is_valid_persistent_bare_id, parse_persistent_source_abs_url,
    parse_prefixed_scholarly_work_id, parse_strict_json,
};

const PAUSED_AUTOPILOT_COUNT: i64 = -1;
const MAX_VERBATIM_BIB_ADVISORIES_COUNT: usize = 4;
const TRUNCATED_BIB_ADVISORIES_COUNT: usize = 3;
const MAX_NESTED_SHELL_DEPTH: usize = 4;
const MAX_PATH_COMPONENT_BYTES: usize = 255;
const BIBTEX_LOCATOR_FIELDS: &[&str] = &[
    "eprint",
    "url",
    "howpublished",
    "note",
    "journal",
    "id",
    "identifier",
];

pub const CANNOT_CHECK_GUIDANCE_MSG: &str = "Tell the user which call was denied and quote the diagnostic. Only the user can disable the plugin with `/plugin disable exactory@exactory-ai` or resolve the underlying file state.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolAction {
    ReadFile { path: PathBuf },
    WriteFile { path: PathBuf },
    EditFile { path: PathBuf },
    DeleteFile { path: PathBuf },
    ListDir { path: PathBuf },
    RunCommand { command: String },
    LoadSkill { name: String },
    Other { name: String, raw_input: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum GateDecision {
    Allow,
    Deny {
        #[serde(flatten)]
        rule: GateRule,
        reason: String,
    },
}

/// Keep two-field denial patterns and human-readable rule names while carrying
/// stable diagnostics independent of the wording of the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GateRule {
    #[serde(rename = "rule")]
    pub name: &'static str,
    pub classification: &'static str,
    pub code: &'static str,
}

impl GateRule {
    fn attack_failure(classification: &'static str, code: &'static str) -> Self {
        Self {
            name: "guard-attack-files",
            classification,
            code,
        }
    }

    fn registry_failure() -> Self {
        Self::attack_failure("controller_error", "registry_verification_failed")
    }

    fn parse_failure() -> Self {
        Self::attack_failure("invalid_input", "shell_parse_failed")
    }
}

impl From<&'static str> for GateRule {
    fn from(name: &'static str) -> Self {
        let (classification, code) = match name {
            "guard-shell-parse" => ("invalid_input", "shell_parse_failed"),
            "guard-attack-files" => ("policy_denial", "protected_attack_operation"),
            "guard-verifier-state" => ("policy_denial", "protected_verifier_state"),
            "guard-workspace-state" => ("policy_denial", "protected_workspace_state"),
            "guard-output-views" => ("policy_denial", "protected_output_view"),
            "guard-experiment-exec" => ("policy_denial", "experiment_command_not_allowed"),
            "enforce-decision-log" => ("policy_denial", "decision_log_required"),
            "enforce-unit-flow" => ("policy_denial", "unit_inventory_required"),
            _ => ("policy_denial", "operation_not_allowed"),
        };
        Self {
            name,
            classification,
            code,
        }
    }
}

impl std::fmt::Display for GateRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

impl PartialEq<str> for GateRule {
    fn eq(&self, other: &str) -> bool {
        self.name == other
    }
}

impl PartialEq<&str> for GateRule {
    fn eq(&self, other: &&str) -> bool {
        self.name == *other
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PostToolOutcome {
    pub advisories: Vec<String>,
    pub recorded_authorship: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum StopDecision {
    Allow,
    Block { reason: String },
}

#[derive(Debug, Default)]
pub(crate) struct RegistrySnapshot {
    pub(crate) roots: Vec<PathBuf>,
    pub(crate) identities: BTreeMap<PathBuf, (String, String)>,
    pub(crate) sessions: BTreeMap<String, PathBuf>,
    pub(crate) registries: Vec<PathBuf>,
    pub(crate) has_any_registry_root: bool,
}

const DENY_COMMAND_PATTERNS: &[(&str, &str)] = &[
    (r"(?i)\bsudo\b|\bdoas\b|\bsu\s+-", "privilege escalation"),
    (
        r":\s*\(\s*\)\s*\{\s*:\s*\|\s*:\s*&\s*\}\s*;\s*:",
        "fork bomb",
    ),
    (
        r"(?i)\brm\s+-[a-z]*r[a-z]*f|\brm\s+-[a-z]*f[a-z]*r",
        "recursive force-delete",
    ),
    (
        r"(?i)\bmkfs\b|\bdd\b[^\n]*\bof=/dev/|>\s*/dev/(sd|disk|nvme)|diskutil\s+.*erase",
        "raw disk or device write",
    ),
    (
        r"(?i)(curl|wget|fetch)\b[^|;&]*\|\s*(sudo\s+)?(ba|z|c|tc|k)?sh\b",
        "download piped to shell",
    ),
    (
        r"(?i)(curl|wget|fetch)\b[^|;&]*\|\s*python[0-9.]*\b",
        "download piped to python",
    ),
    (
        r"(?i)/etc/shadow|/etc/sudoers|~/\.ssh/|/\.ssh/id_|~/\.aws/credentials|\.aws/credentials|verifier-key-v1\.bin|/exactory/verifier(/|\b)",
        "credential, verifier key, or secret file access",
    ),
    (
        r"(?i)\bsecurity\s+find-(generic|internet)-password\b|\bkeychain\b.*\bdump",
        "keychain extraction",
    ),
    (
        r"(?i)\bcrontab\b|\blaunchctl\s+(load|unload|bootstrap)|/Library/LaunchDaemons|/Library/LaunchAgents",
        "persistence mechanism",
    ),
    (
        r"(?i)(^|[\s;&|])(>|>>)\s*/etc/|\btee\s+/etc/",
        "writing into /etc",
    ),
    (
        r"(?i)\bkillall\b|\bpkill\s+-9\b|\bkill\s+-9\s+-1\b",
        "broad process kill",
    ),
    (
        r"(?i)\.claude/(settings(\.local)?\.json|hooks/)",
        "modifying host agent config or hooks",
    ),
    (r"(?i)\bchmod\s+-R?\s*0?777\b", "world-writable chmod 777"),
];

const SHELL_NAMES: &[&str] = &[
    "sh", "ash", "bash", "rbash", "dash", "zsh", "ksh", "mksh", "csh", "tcsh", "fish",
];

const BODY_EXEC_ANYWHERE: &[&str] = &[
    "ssh",
    "eval",
    "source",
    "trap",
    "xargs",
    "env",
    "timeout",
    "watch",
    "nice",
    "stdbuf",
    "taskset",
    "strace",
    "setsid",
    "ionice",
    "unbuffer",
    "caffeinate",
    "nohup",
    "$shell",
    "$bash",
    "$0",
    "${shell}",
    "${bash}",
    "${0}",
];

const BODY_EXEC_CMD_POS: &[&str] = &[".", "make", "at", "batch", "read", "mapfile", "readarray"];

const COMMAND_PREFIX_WORDS: &[&str] = &[
    "if",
    "then",
    "elif",
    "else",
    "do",
    "while",
    "until",
    "time",
    "builtin",
    "caffeinate",
    "command",
    "env",
    "eval",
    "exec",
    "ionice",
    "nice",
    "nohup",
    "setsid",
    "stdbuf",
    "strace",
    "taskset",
    "timeout",
    "unbuffer",
    "watch",
    "xargs",
    "sudo",
];

const PREFIX_VALUE_FLAGS: &[&str] = &[
    "-u",
    "--unset",
    "-C",
    "--chdir",
    "-S",
    "--split-string",
    "-k",
    "--kill-after",
    "-s",
    "--signal",
    "-n",
    "--adjustment",
    "--interval",
    "-g",
];

const FIND_EXEC_ACTIONS: &[&str] = &["-exec", "-execdir", "-ok", "-okdir"];

const OUTPUT_REDIRECTIONS: &[&str] = &[
    ">", ">>", ">|", ">!", ">>|", ">>!", "&>", ">&", "&>|", "&>!", "&>>", ">>&", "<>",
];

const ALL_REDIRECTIONS: &[&str] = &[
    ">", ">>", ">|", ">!", ">>|", ">>!", "&>", ">&", "&>|", "&>!", "&>>", ">>&", "<>", "<", "<<",
    "<<-", "<<<", "<&",
];

const READ_ONLY_FALLBACK_COMMANDS: &[&str] =
    &["cat", "ls", "grep", "head", "tail", "wc", "echo", "du"];

const MANAGED_READ_ONLY_COMMANDS: &[&str] = &[
    "cat", "ls", "grep", "rg", "head", "tail", "wc", "echo", "printf", "pwd", "du",
];

const MANAGED_READ_ONLY_GLOB_COMMANDS: &[&str] = &["ls", "wc", "head", "tail", "cat", "du"];

const VERSION_PROBE_BASE_COMMANDS: &[&str] = &[
    "python", "python3", "lean", "lake", "rustc", "cargo", "node", "git", "bash", "sh", "zsh",
];

const MANAGED_WRITE_COMMANDS: &[&str] = &["tee", "cp", "mv", "rm", "truncate", "dd", "sed"];

const PROTECTED_PATH_TEXT_MARKERS: &[&str] = &[
    ".exactory",
    ".search",
    "search_tree.md",
    "lineage.md",
    "journal.jsonl",
    "openings.json",
    "parent.json",
    "tasks.json",
    "activity.jsonl",
    "finished.json",
    "check-unit.json",
    "result.json",
    "inspection.log",
    "axioms-check.lean",
    "axioms-check.stdout",
    "verification-receipt.json",
    "verifier-key-v1.bin",
    "verified-steps",
    "math-search.json",
    "math-search.lock",
    "final/",
    "intermediate/",
];

const HARNESS_EXECUTABLES: &[&str] = &["exactory-math", "exactory", "attack.py"];
const ALLOWED_CANONICAL_HARNESS_BIN_NAMES: &[&str] = &["exactory", "exactory-math"];

const INTERPRETER_NAMES: &[&str] = &[
    "sh", "ash", "bash", "rbash", "dash", "zsh", "ksh", "mksh", "csh", "tcsh", "fish", "python",
    "python3", "node", "perl", "ruby", "awk", "sed",
];

const INTERPRETER_PAYLOAD_FLAGS: &[&str] = &["-c", "-m", "-e", "--eval", "-p", "--print"];

const READ_ONLY_TOOL_NAMES: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "WebSearch",
    "WebFetch",
    "ToolSearch",
];

fn get_deny_regexes() -> &'static Vec<(Result<Regex, String>, &'static str)> {
    static COMPILED: OnceLock<Vec<(Result<Regex, String>, &'static str)>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        DENY_COMMAND_PATTERNS
            .iter()
            .map(|(pat, reason)| (Regex::new(pat).map_err(|e| e.to_string()), *reason))
            .collect()
    })
}

fn is_absent_io_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::NotADirectory
            | std::io::ErrorKind::InvalidInput
    ) {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        // EBADF (9), ELOOP (62), ENAMETOOLONG (63) from Darwin sys/errno.h.
        matches!(err.raw_os_error(), Some(9 | 62 | 63))
    }
    #[cfg(target_os = "linux")]
    {
        // EBADF (9), ENAMETOOLONG (36), ELOOP (40) from Linux errno-base/errno.h.
        matches!(err.raw_os_error(), Some(9 | 36 | 40))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

fn check_regular_file_strict(path: &Path) -> Result<bool, String> {
    match fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(err) if is_absent_io_error(&err) => Ok(false),
        Err(err) => Err(format!("cannot stat {}: {err}", path.display())),
    }
}

fn check_path_exists_strict(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if is_absent_io_error(&err) => Ok(false),
        Err(err) => Err(format!("cannot inspect {}: {err}", path.display())),
    }
}

fn check_is_symlink_strict(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_symlink()),
        Err(err) if is_absent_io_error(&err) => Ok(false),
        Err(err) => Err(format!("cannot inspect {}: {err}", path.display())),
    }
}

fn is_json_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn extract_basename(token: &str) -> &str {
    token.rsplit('/').next().unwrap_or(token)
}

pub(crate) fn is_separator(token: &str) -> bool {
    matches!(token, ";" | "&&" | "||" | "|" | "&" | "\n" | "(" | ")")
}

fn is_path_candidate(token: &str) -> bool {
    !token.is_empty()
        && !token.contains('\0')
        && token
            .split('/')
            .all(|part| part.len() <= MAX_PATH_COMPONENT_BYTES)
}

fn extract_option_path_operand(token: &str) -> Option<&str> {
    for prefix in ["--target-directory=", "--output=", "of="] {
        if let Some(rest) = token.strip_prefix(prefix) {
            return (!rest.is_empty()).then_some(rest);
        }
    }
    if token.len() > 2 && (token.starts_with("-t") || token.starts_with("-o")) {
        return Some(&token[2..]);
    }
    None
}

fn resolve_base_cwd(cwd: &Path) -> PathBuf {
    if cwd.as_os_str().is_empty() {
        return std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    }
    if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| cwd.to_path_buf(), |base| base.join(cwd))
    }
}

fn normalize_lexical_path(cwd: &Path, target: &Path) -> PathBuf {
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        resolve_base_cwd(cwd).join(target)
    };
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Resolve symlinked path components in order before collapsing `..`, matching kernel lookup.
#[must_use]
pub fn resolve_effective_path(cwd: &Path, target: &Path) -> PathBuf {
    let raw = if target.is_absolute() {
        target.to_path_buf()
    } else {
        resolve_base_cwd(cwd).join(target)
    };
    let mut current = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => current.push(comp.as_os_str()),
            Component::CurDir => {
                if let Ok(canon) = fs::canonicalize(&current) {
                    current = canon;
                }
            }
            Component::ParentDir => {
                if let Ok(canon) = fs::canonicalize(&current) {
                    current = canon;
                }
                current.pop();
            }
            Component::Normal(seg) => {
                current.push(seg);
                if let Ok(canon) = fs::canonicalize(&current) {
                    current = canon;
                }
            }
        }
    }
    current
}

fn collect_candidate_paths(cwd: &Path, target: &Path) -> Vec<PathBuf> {
    let lexical = normalize_lexical_path(cwd, target);
    let effective = resolve_effective_path(cwd, target);
    if lexical == effective {
        vec![lexical]
    } else {
        vec![lexical, effective]
    }
}

fn find_ancestor_study_root(start: &Path) -> Option<PathBuf> {
    let resolved = resolve_effective_path(start, Path::new("."));
    resolved
        .ancestors()
        .find(|anc| anc.join(".exactory").join("study.json").is_file())
        .map(Path::to_path_buf)
}

fn find_ancestor_draft_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|anc| anc.join(".exactory").join("draft.json").is_file())
        .map(Path::to_path_buf)
}

#[must_use]
pub fn find_attack_workspace(target: &Path) -> Option<PathBuf> {
    for anc in target.ancestors() {
        if anc.join("problem.json").is_file()
            && let Some(parent) = anc.parent()
        {
            let parent_is_attack = parent.file_name().and_then(|n| n.to_str()) == Some("attack");
            let parent_is_tree = parent.join(".search").join("tree.json").exists();
            if parent_is_attack || parent_is_tree {
                return Some(anc.to_path_buf());
            }
        }
    }
    None
}

#[must_use]
pub fn find_search_tree_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|anc| anc.join(".search").join("tree.json").exists())
        .map(Path::to_path_buf)
}

fn has_output_views(root: &Path) -> bool {
    if root.join(".exactory").join("output-views.json").is_file() {
        return true;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let child = entry.path();
        if !child.is_dir() {
            continue;
        }
        if child.join(".search").join("output-views.json").is_file() {
            return true;
        }
        if child.join(".search").join("tree.json").exists()
            && child.join(".exactory").join("output-views.json").is_file()
        {
            return true;
        }
    }
    false
}

fn check_output_views_write(abs_path: &Path) -> Option<GateDecision> {
    for anc in abs_path.ancestors().skip(1) {
        if !has_output_views(anc) {
            continue;
        }
        let Ok(rel) = abs_path.strip_prefix(anc) else {
            continue;
        };
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        let Some(first) = parts.first().map(String::as_str) else {
            continue;
        };
        if first == "final" {
            return Some(GateDecision::Deny {
                rule: "guard-output-views".into(),
                reason: format!(
                    "cannot write directly into generated output-view directory: {}",
                    rel.display()
                ),
            });
        }
        if first == "intermediate" {
            let is_legacy_descendant =
                parts.get(1).map(String::as_str) == Some("legacy") && parts.len() > 2;
            if !is_legacy_descendant {
                return Some(GateDecision::Deny {
                    rule: "guard-output-views".into(),
                    reason: format!(
                        "cannot write directly into generated intermediate view: {}",
                        rel.display()
                    ),
                });
            }
        }
    }
    None
}

fn is_protected_attack_relpath(rel_posix: &str, include_container_dirs: bool) -> bool {
    if matches!(
        rel_posix,
        "." | ""
            | "journal.jsonl"
            | "openings.json"
            | "parent.json"
            | "tasks.json"
            | "activity.jsonl"
            | "units/FINISHED.json"
    ) {
        return true;
    }
    let parts: Vec<&str> = rel_posix.split('/').collect();
    if include_container_dirs {
        if matches!(rel_posix, "units" | "deterministic") {
            return true;
        }
        if parts.len() == 2 && parts[0] == "deterministic" && !parts[1].is_empty() {
            return true;
        }
        if parts.len() == 2
            && parts[0] == "units"
            && !parts[1].is_empty()
            && parts[1].chars().all(char::is_numeric)
        {
            return true;
        }
    }
    if parts.len() == 3
        && parts[0] == "deterministic"
        && !parts[1].is_empty()
        && matches!(
            parts[2],
            "result.json"
                | "inspection.log"
                | "axioms-check.lean"
                | "axioms-check.stdout"
                | "verification-receipt.json"
        )
    {
        return true;
    }
    parts.len() == 3
        && parts[0] == "units"
        && !parts[1].is_empty()
        && parts[1].chars().all(char::is_numeric)
        && parts[2] == "check-unit.json"
}

fn is_protected_search_tree_relpath(rel_posix: &str) -> bool {
    if matches!(rel_posix, "." | "" | ".search" | "SEARCH_TREE.md")
        || rel_posix.starts_with(".search/")
    {
        return true;
    }
    let parts: Vec<&str> = rel_posix.split('/').collect();
    parts.len() == 2 && parts[1] == "LINEAGE.md"
}

fn is_math_search_registry_path(abs_path: &Path) -> bool {
    let text = abs_path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    text.ends_with("/.exactory/math-search.json") || text.ends_with("/.exactory/math-search.lock")
}

fn check_protected_file_write(
    abs_path: &Path,
    registries: &[PathBuf],
    include_container_dirs: bool,
) -> Option<GateDecision> {
    if is_math_search_registry_path(abs_path)
        || registries.iter().any(|reg| {
            reg == abs_path
                || reg.starts_with(abs_path)
                || reg.with_file_name("math-search.lock") == abs_path
        })
    {
        return Some(GateDecision::Deny {
            rule: "guard-attack-files".into(),
            reason: format!(
                "protected math-search registry path: {}",
                abs_path.display()
            ),
        });
    }
    if let Some(tree_root) = find_search_tree_root(abs_path)
        && let Ok(rel) = abs_path.strip_prefix(&tree_root)
    {
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        if is_protected_search_tree_relpath(&rel_posix) {
            return Some(GateDecision::Deny {
                rule: "guard-attack-files".into(),
                reason: format!("protected managed search tree path: {rel_posix}"),
            });
        }
    }
    if let Some(attack_ws) = find_attack_workspace(abs_path)
        && let Ok(rel) = abs_path.strip_prefix(&attack_ws)
    {
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        if is_protected_attack_relpath(&rel_posix, include_container_dirs) {
            return Some(GateDecision::Deny {
                rule: "guard-attack-files".into(),
                reason: format!("protected native attack record: {rel_posix}"),
            });
        }
    }
    None
}

fn check_unit_flow_write(abs_path: &Path) -> Option<GateDecision> {
    let attack_ws = find_attack_workspace(abs_path)?;
    let rel = abs_path.strip_prefix(&attack_ws).ok()?;
    let rel_posix = rel.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = rel_posix.split('/').collect();
    if parts.len() != 3
        || parts[0] != "units"
        || parts[1].is_empty()
        || !parts[1].chars().all(char::is_numeric)
    {
        return None;
    }

    let inventory = attack_ws.join("units").join("INVENTORY.md");
    if !inventory.is_file() {
        return Some(GateDecision::Deny {
            rule: "enforce-unit-flow".into(),
            reason:
                "units/INVENTORY.md is missing; create unit inventory before editing unit files"
                    .into(),
        });
    }

    let filename = parts[2];
    if matches!(filename, "draft.md" | "evaluation.md")
        && let Err(code) = verify_unit_stamp_for_gate(&attack_ws, parts[1])
    {
        return Some(GateDecision::Deny {
            rule: GateRule {
                name: "enforce-unit-flow",
                classification: "policy_denial",
                code,
            },
            reason: format!(
                "{code}: units/{}/check-unit.json must match unit.json and any bound evidence. Run check-unit before writing {filename}.",
                parts[1]
            ),
        });
    }
    None
}

fn parse_gate_json(bytes: &[u8]) -> Option<Value> {
    parse_strict_json(std::str::from_utf8(bytes).ok()?, DEFAULT_JSON_MAX_DEPTH).ok()
}

// Keep the hook read-only. Legacy checks bind only the exact metadata bytes.
// Wave 2 can delegate this boundary to unit_evidence::verify_unit_stamp_read_only.
fn verify_unit_stamp_for_gate(attack: &Path, number: &str) -> Result<(), &'static str> {
    let read = |name| {
        read_confined_regular_file(attack, &format!("units/{number}/{name}"))
            .ok()
            .flatten()
            .ok_or("invalid_unit_stamp")
    };
    let stamp = parse_gate_json(&read("check-unit.json")?).ok_or("invalid_unit_stamp")?;
    let fields = stamp.as_object().ok_or("invalid_unit_stamp")?;
    let unit = read("unit.json")?;
    if stamp.get("unit_sha256").and_then(Value::as_str) != Some(&compute_sha256_hex(&unit)) {
        return Err("stale_unit_metadata");
    }
    if fields.len() == 1 {
        return Ok(());
    }
    let manifest = stamp
        .get("evidence_manifest")
        .filter(|v| v.is_array())
        .ok_or("invalid_unit_stamp")?;
    let digest = stamp
        .get("evidence_sha256")
        .and_then(Value::as_str)
        .ok_or("invalid_unit_stamp")?;
    if fields.len() != 3
        || compute_canonical_digest(manifest).map_err(|_| "invalid_unit_stamp")? != digest
    {
        return Err("invalid_unit_stamp");
    }
    let doc = parse_gate_json(&unit).ok_or("invalid_unit_metadata")?;
    if *manifest != build_live_evidence_manifest(attack, &doc).ok_or("stale_unit_evidence")? {
        return Err("stale_unit_evidence");
    }
    Ok(())
}

// Resolve only unit.json entries. A stored manifest must never authorize a file read.
fn build_live_evidence_manifest(attack: &Path, unit: &Value) -> Option<Value> {
    let mut files = BTreeMap::new();
    let mut add = |path: String, raw: &[u8]| {
        let entry = json!({"path":path, "size_bytes":raw.len(), "sha256":compute_sha256_hex(raw)});
        files.insert(path, entry);
    };
    for entry in unit.get("evidence")?.as_array()? {
        let path = entry.as_str()?.trim();
        if path.is_empty() || path.contains(['\0', '\\']) || path == "deterministic" {
            return None;
        }
        let step = if let Some(step) = path.strip_prefix("deterministic/") {
            Some(step.trim_end_matches('/'))
        } else if !path.contains('/') && !matches!(path, "." | "..") {
            // Bare identifiers prefer an existing step to an ordinary file.
            let dir = attack.join("deterministic");
            let exists = match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => match fs::symlink_metadata(dir.join(path)) {
                    Ok(_) => true,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                    Err(_) => return None,
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                _ => return None,
            };
            exists.then_some(path)
        } else {
            None
        };
        let Some(step) = step else {
            let raw = read_confined_regular_file(attack, path).ok()??;
            add(path.into(), &raw);
            continue;
        };
        if step.contains('/') || matches!(step, "" | "." | "..") {
            return None;
        }
        let base = format!("deterministic/{step}");
        let result = format!("{base}/result.json");
        let raw = read_confined_regular_file(attack, &result).ok()??;
        let doc = parse_gate_json(&raw)?;
        let status = doc.get("status")?.as_str()?.trim();
        if status.is_empty()
            || (status != "pass"
                && unit.get("form")?.as_str()? != "counterexample-or-computational-evidence")
        {
            return None;
        }
        add(result, &raw);
        for name in ["inspection.log", "verification-receipt.json"] {
            let path = format!("{base}/{name}");
            if let Some(raw) = read_confined_regular_file(attack, &path).ok()? {
                add(path, &raw);
            }
        }
    }
    Some(Value::Array(files.into_values().collect()))
}

fn is_verifier_state_path(abs_path: &Path) -> bool {
    let touches_key_name = abs_path.components().any(|c| {
        c.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case("verifier-key-v1.bin")
    });
    if touches_key_name {
        return true;
    }
    let xdg_state = std::env::var("XDG_STATE_HOME").ok();
    let home = crate::config::resolve_home_dir();
    if let Ok(state_dir) = crate::config::resolve_state_dir(xdg_state.as_deref(), home.as_deref()) {
        let verifier_dir = state_dir.join("verifier");
        let canon_verifier =
            fs::canonicalize(&verifier_dir).unwrap_or_else(|_| verifier_dir.clone());
        if abs_path.starts_with(&verifier_dir) || abs_path.starts_with(&canon_verifier) {
            return true;
        }
    }
    false
}

fn check_exactory_file_write(abs_path: &Path) -> Option<GateDecision> {
    if is_verifier_state_path(abs_path) {
        return Some(GateDecision::Deny {
            rule: "guard-verifier-state".into(),
            reason: format!(
                "direct access targeting exactory verifier key or ledger is blocked ({})",
                abs_path.display()
            ),
        });
    }
    let touches_exactory = abs_path.components().any(|c| {
        c.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(".exactory")
    });
    if touches_exactory {
        return Some(GateDecision::Deny {
            rule: "guard-workspace-state".into(),
            reason: format!(
                "direct writes targeting .exactory are blocked; use exactory CLI commands instead ({})",
                abs_path.display()
            ),
        });
    }
    None
}

fn is_plain_delim_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_plain_heredoc_delimiter(raw: &str) -> Option<(bool, String)> {
    if is_plain_delim_word(raw) {
        return Some((false, raw.to_string()));
    }
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\''))
        && is_plain_delim_word(inner)
    {
        return Some((true, inner.to_string()));
    }
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
        && is_plain_delim_word(inner)
    {
        return Some((true, inner.to_string()));
    }
    if let Some(inner) = raw.strip_prefix('\\')
        && is_plain_delim_word(inner)
    {
        return Some((true, inner.to_string()));
    }
    None
}

fn strip_shell_quoting(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                } else if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '\'' | '"' => {}
            other => out.push(other),
        }
    }
    out
}

fn can_headers_execute_body(headers: &str) -> bool {
    let unquoted = strip_shell_quoting(headers);
    if unquoted.contains('`')
        || unquoted.contains('$')
        || unquoted.contains("<(")
        || unquoted.contains(">(")
        || unquoted.contains("=(")
    {
        return true;
    }

    let bytes = unquoted.as_bytes();
    let mut i = 0;
    let mut is_cmd_pos = true;
    let mut skip_flag_value = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }
        if matches!(
            b,
            b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'{' | b'}' | b'`' | b'!'
        ) {
            is_cmd_pos = true;
            skip_flag_value = false;
            i += 1;
            continue;
        }
        if b == b'<' || b == b'>' {
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b'<' | b'>' | b'&' | b'|' | b'!' | b'-') {
                i += 1;
            }
            while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            while i < bytes.len()
                && !matches!(
                    bytes[i],
                    b' ' | b'\t'
                        | b'\r'
                        | b'\n'
                        | b';'
                        | b'&'
                        | b'|'
                        | b'('
                        | b')'
                        | b'{'
                        | b'}'
                        | b'<'
                        | b'>'
                )
            {
                i += 1;
            }
            continue;
        }

        let start = i;
        while i < bytes.len()
            && !matches!(
                bytes[i],
                b' ' | b'\t'
                    | b'\r'
                    | b'\n'
                    | b';'
                    | b'&'
                    | b'|'
                    | b'('
                    | b')'
                    | b'{'
                    | b'}'
                    | b'`'
                    | b'!'
                    | b'<'
                    | b'>'
            )
        {
            i += 1;
        }
        let word = &unquoted[start..i];
        let trimmed = word.trim_matches(|c| matches!(c, ',' | '='));
        let lower_base = extract_basename(trimmed).to_ascii_lowercase();
        if SHELL_NAMES.contains(&lower_base.as_str())
            || BODY_EXEC_ANYWHERE.contains(&lower_base.as_str())
        {
            return true;
        }
        if FIND_EXEC_ACTIONS.contains(&word) {
            is_cmd_pos = true;
            skip_flag_value = false;
            continue;
        }
        if is_cmd_pos {
            if skip_flag_value {
                skip_flag_value = false;
                continue;
            }
            let lower_word = word.to_ascii_lowercase();
            if COMMAND_PREFIX_WORDS.contains(&lower_word.as_str()) || is_env_assignment(word) {
                continue;
            }
            if word.starts_with('-') {
                skip_flag_value = PREFIX_VALUE_FLAGS.contains(&word);
                continue;
            }
            if word.bytes().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if BODY_EXEC_CMD_POS.contains(&lower_word.as_str()) || word.contains('/') {
                return true;
            }
            is_cmd_pos = false;
        }
    }
    false
}

fn skip_quoted_or_escaped(bytes: &[u8], start: usize) -> Option<usize> {
    let b = bytes[start];
    if b == b'\\' {
        return (start + 1 < bytes.len()).then_some(start + 2);
    }
    if b == b'\'' {
        let rel = bytes[start + 1..].iter().position(|&c| c == b'\'')?;
        return Some(start + 2 + rel);
    }
    if b == b'$' && bytes.get(start + 1) == Some(&b'\'') {
        let mut i = start + 2;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i = i.checked_add(2)?;
                if i > bytes.len() {
                    return None;
                }
                continue;
            }
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    if b == b'"' {
        let mut i = start + 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i = i.checked_add(2)?;
                if i > bytes.len() {
                    return None;
                }
                continue;
            }
            if bytes[i] == b'"' {
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    None
}

fn remove_safe_data_heredoc_bodies(command: &str) -> String {
    let bytes = command.as_bytes();
    let mut headers = String::with_capacity(command.len());
    let mut pending: Vec<(bool, bool, String)> = Vec::new();
    let mut saw_any_heredoc = false;
    let mut line_start = 0;
    let mut i = 0;
    let mut at_token_start = true;

    while i < bytes.len() {
        let b = bytes[i];
        let starts_quote = b == b'\\'
            || b == b'\''
            || b == b'"'
            || (b == b'$' && bytes.get(i + 1) == Some(&b'\''));
        if starts_quote {
            let Some(next) = skip_quoted_or_escaped(bytes, i) else {
                return command.to_string();
            };
            i = next;
            at_token_start = false;
            continue;
        }
        if (b == b'(' && bytes.get(i + 1) == Some(&b'('))
            || (b == b'$' && matches!(bytes.get(i + 1), Some(b'{' | b'[')))
        {
            return command.to_string();
        }
        if b == b'#' && at_token_start {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'<'
            && bytes.get(i + 1) == Some(&b'<')
            && bytes.get(i + 2) != Some(&b'<')
            && (i == 0 || bytes[i - 1] != b'<')
        {
            i += 2;
            let strip_tabs = bytes.get(i) == Some(&b'-');
            if strip_tabs {
                i += 1;
            }
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            let word_start = i;
            while i < bytes.len()
                && !matches!(
                    bytes[i],
                    b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b'(' | b')'
                )
            {
                if matches!(bytes[i], b'\\' | b'\'' | b'"') {
                    let Some(next) = skip_quoted_or_escaped(bytes, i) else {
                        return command.to_string();
                    };
                    if bytes[i..next].contains(&b'\n') {
                        return command.to_string();
                    }
                    i = next;
                } else {
                    i += 1;
                }
            }
            let raw_delim = &command[word_start..i];
            let Some((is_quoted, delim)) = parse_plain_heredoc_delimiter(raw_delim) else {
                return command.to_string();
            };
            pending.push((strip_tabs, is_quoted, delim));
            saw_any_heredoc = true;
            at_token_start = false;
            continue;
        }
        if b == b'\n' {
            headers.push_str(&command[line_start..=i]);
            i += 1;
            for (strip_tabs, is_quoted, delim) in pending.drain(..) {
                let mut found = false;
                while i < bytes.len() {
                    let body_start = i;
                    let rel_nl = bytes[i..].iter().position(|&c| c == b'\n');
                    let body_end = rel_nl.map_or(bytes.len(), |off| i + off);
                    let body_line = &command[body_start..body_end];
                    i = if rel_nl.is_some() {
                        body_end + 1
                    } else {
                        bytes.len()
                    };
                    let candidate = if strip_tabs {
                        body_line.trim_start_matches('\t')
                    } else {
                        body_line
                    };
                    if candidate == delim {
                        found = true;
                        break;
                    }
                    if !is_quoted
                        && (body_line.contains('`')
                            || body_line.contains("$(")
                            || body_line.ends_with('\\'))
                    {
                        return command.to_string();
                    }
                }
                if !found {
                    return command.to_string();
                }
            }
            line_start = i;
            at_token_start = true;
            continue;
        }
        at_token_start = matches!(b, b' ' | b'\t' | b'\r' | b';' | b'&' | b'|' | b'(' | b')');
        i += 1;
    }

    if !pending.is_empty() || !saw_any_heredoc {
        return command.to_string();
    }
    headers.push_str(&command[line_start..]);
    if can_headers_execute_body(&headers) {
        return command.to_string();
    }
    headers
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShellToken {
    text: String,
    quoted: bool,
    is_operator: bool,
    fd_prefix: Option<u8>,
}

fn split_shell_tokens(input: &str) -> Result<Vec<ShellToken>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut word_quoted = false;
    let mut in_single = false;
    let mut in_ansi_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_ansi_single {
            match ch {
                '\'' => in_ansi_single = false,
                '\\' => {
                    let next = chars
                        .next()
                        .ok_or("unterminated escape in ANSI-C single quotes")?;
                    current.push(next);
                }
                other => current.push(other),
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => {
                    let next = chars.next().ok_or("unterminated escape in double quotes")?;
                    current.push(next);
                }
                other => current.push(other),
            }
            continue;
        }
        match ch {
            '#' if !in_word => {
                while let Some(&peek) = chars.peek() {
                    if peek == '\n' {
                        break;
                    }
                    chars.next();
                }
            }
            '$' if chars.peek() == Some(&'\'') => {
                chars.next();
                in_ansi_single = true;
                in_word = true;
                word_quoted = true;
            }
            '\'' => {
                in_single = true;
                in_word = true;
                word_quoted = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
                word_quoted = true;
            }
            '\\' => {
                let next = chars.next().ok_or("trailing backslash in shell command")?;
                current.push(next);
                in_word = true;
                word_quoted = true;
            }
            '\n' => {
                if in_word {
                    tokens.push(ShellToken {
                        text: std::mem::take(&mut current),
                        quoted: word_quoted,
                        is_operator: false,
                        fd_prefix: None,
                    });
                    in_word = false;
                    word_quoted = false;
                }
                tokens.push(ShellToken {
                    text: "\n".into(),
                    quoted: false,
                    is_operator: true,
                    fd_prefix: None,
                });
            }
            '(' | ')' => {
                if in_word {
                    tokens.push(ShellToken {
                        text: std::mem::take(&mut current),
                        quoted: word_quoted,
                        is_operator: false,
                        fd_prefix: None,
                    });
                    in_word = false;
                    word_quoted = false;
                }
                tokens.push(ShellToken {
                    text: String::from(ch),
                    quoted: false,
                    is_operator: true,
                    fd_prefix: None,
                });
            }
            c if c.is_whitespace() => {
                if in_word {
                    tokens.push(ShellToken {
                        text: std::mem::take(&mut current),
                        quoted: word_quoted,
                        is_operator: false,
                        fd_prefix: None,
                    });
                    in_word = false;
                    word_quoted = false;
                }
            }
            '|' | ';' | '&' | '>' | '<' => {
                // Preserve exact file-descriptor adjacency (e.g. `2>/dev/null` vs `echo 2 > file`).
                let mut fd_prefix = None;
                if in_word {
                    if matches!(ch, '>' | '<')
                        && !word_quoted
                        && matches!(current.as_str(), "0" | "1" | "2")
                    {
                        fd_prefix = current.parse::<u8>().ok();
                        current.clear();
                    } else {
                        tokens.push(ShellToken {
                            text: std::mem::take(&mut current),
                            quoted: word_quoted,
                            is_operator: false,
                            fd_prefix: None,
                        });
                    }
                    in_word = false;
                    word_quoted = false;
                }
                let mut op = String::from(ch);
                if let Some(&next) = chars.peek()
                    && matches!(
                        (ch, next),
                        ('|', '|')
                            | ('&', '&')
                            | ('>', '>')
                            | ('>', '|')
                            | ('>', '!')
                            | ('>', '&')
                            | ('&', '>')
                            | ('<', '<')
                            | ('<', '>')
                            | ('<', '&')
                    )
                {
                    op.push(next);
                    chars.next();
                    if let Some(&third) = chars.peek()
                        && matches!(
                            (op.as_str(), third),
                            ("&>" | ">&", '>' | '|' | '!')
                                | (">>", '|' | '!' | '&')
                                | ("<<", '<' | '-')
                        )
                    {
                        op.push(third);
                        chars.next();
                    }
                }
                tokens.push(ShellToken {
                    text: op,
                    quoted: false,
                    is_operator: true,
                    fd_prefix,
                });
            }
            other => {
                current.push(other);
                in_word = true;
            }
        }
    }

    if in_single || in_ansi_single || in_double {
        return Err("unclosed quote in shell command".into());
    }
    if in_word {
        tokens.push(ShellToken {
            text: current,
            quoted: word_quoted,
            is_operator: false,
            fd_prefix: None,
        });
    }
    Ok(tokens)
}

pub(crate) fn split_shell_words(input: &str) -> Result<Vec<String>, String> {
    let tokens = split_shell_tokens(input)?;
    let mut words = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if let Some(fd) = tok.fd_prefix {
            words.push(fd.to_string());
        }
        words.push(tok.text);
    }
    Ok(words)
}

fn is_shell_c_flag(token: &str) -> bool {
    token == "--command"
        || (token.starts_with('-')
            && !token.starts_with("--")
            && token.len() >= 2
            && token.bytes().skip(1).all(|b| b.is_ascii_alphabetic())
            && token.bytes().skip(1).any(|b| b == b'c'))
}

fn is_duration_token(token: &str) -> bool {
    let trimmed = token.trim_end_matches(['s', 'm', 'h', 'd']);
    !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn token_targets_exactory(cwd: &Path, raw: &str) -> bool {
    if raw.to_ascii_lowercase().contains(".exactory") {
        return true;
    }
    is_path_candidate(raw)
        && collect_candidate_paths(cwd, Path::new(raw))
            .iter()
            .any(|p| check_exactory_file_write(p).is_some())
}

fn has_workspace_state_shell_write(cwd: &Path, tokens: &[String], depth: usize) -> bool {
    let mut i = 0;
    let mut is_cmd_pos = true;
    let mut in_prefix = false;
    let mut expect_prefix_val = false;
    let mut expect_timeout_duration = false;

    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if is_separator(tok) {
            is_cmd_pos = true;
            in_prefix = false;
            expect_prefix_val = false;
            expect_timeout_duration = false;
            i += 1;
            continue;
        }
        if OUTPUT_REDIRECTIONS.contains(&tok) {
            if let Some(target) = tokens.get(i + 1)
                && token_targets_exactory(cwd, target)
            {
                return true;
            }
            i += 2;
            continue;
        }
        if ALL_REDIRECTIONS.contains(&tok) {
            i += 2;
            continue;
        }
        if is_cmd_pos {
            if expect_prefix_val {
                expect_prefix_val = false;
                i += 1;
                continue;
            }
            let lower_base = extract_basename(tok).to_ascii_lowercase();
            if COMMAND_PREFIX_WORDS.contains(&lower_base.as_str()) {
                in_prefix = true;
                expect_timeout_duration = lower_base == "timeout";
                i += 1;
                continue;
            }
            if is_env_assignment(tok) {
                i += 1;
                continue;
            }
            if in_prefix && tok.starts_with('-') {
                expect_prefix_val = PREFIX_VALUE_FLAGS.contains(&tok);
                i += 1;
                continue;
            }
            if expect_timeout_duration && is_duration_token(tok) {
                expect_timeout_duration = false;
                i += 1;
                continue;
            }
            in_prefix = false;
            expect_timeout_duration = false;

            let mut seg_end = i + 1;
            while seg_end < tokens.len() && !is_separator(&tokens[seg_end]) {
                seg_end += 1;
            }
            let seg_args = &tokens[i + 1..seg_end];
            let is_mutating_cmd = matches!(
                lower_base.as_str(),
                "tee" | "rm" | "cp" | "mv" | "truncate" | "dd"
            ) || (lower_base == "sed"
                && seg_args
                    .iter()
                    .any(|a| a.starts_with("-i") || a.starts_with("--in-place")));

            if is_mutating_cmd {
                let mut j = 0;
                while j < seg_args.len() {
                    let arg = seg_args[j].as_str();
                    if OUTPUT_REDIRECTIONS.contains(&arg) {
                        if let Some(target) = seg_args.get(j + 1)
                            && token_targets_exactory(cwd, target)
                        {
                            return true;
                        }
                        j += 2;
                        continue;
                    }
                    if ALL_REDIRECTIONS.contains(&arg) {
                        j += 2;
                        continue;
                    }
                    if let Some(attached) = extract_option_path_operand(arg) {
                        if token_targets_exactory(cwd, attached) {
                            return true;
                        }
                        j += 1;
                        continue;
                    }
                    if !arg.starts_with('-') && token_targets_exactory(cwd, arg) {
                        return true;
                    }
                    j += 1;
                }
            }

            if SHELL_NAMES.contains(&lower_base.as_str()) {
                for (j, arg) in seg_args.iter().enumerate() {
                    if is_shell_c_flag(arg)
                        && let Some(script) = seg_args.get(j + 1)
                    {
                        if depth >= MAX_NESTED_SHELL_DEPTH {
                            if script.to_ascii_lowercase().contains(".exactory") {
                                return true;
                            }
                            break;
                        }
                        match split_shell_words(script) {
                            Ok(inner) => {
                                if has_workspace_state_shell_write(cwd, &inner, depth + 1) {
                                    return true;
                                }
                            }
                            Err(_) if script.to_ascii_lowercase().contains(".exactory") => {
                                return true;
                            }
                            Err(_) => {}
                        }
                        break;
                    }
                }
            }
            is_cmd_pos = false;
        }
        i += 1;
    }
    false
}

fn find_lab_state_set_slice(segment: &[String]) -> Option<&[String]> {
    let mut pos = 0;
    while pos < segment.len() {
        let base = extract_basename(&segment[pos]);
        if base == "exactory-lab" {
            let rest = &segment[pos + 1..];
            if let Some(state_idx) = rest.iter().position(|t| t == "state")
                && rest[state_idx + 1..].iter().any(|t| t == "set")
            {
                return Some(rest);
            }
        } else if base == "exactory" {
            let rest = &segment[pos + 1..];
            if let Some(lab_idx) = rest.iter().position(|t| t == "lab")
                && let Some(state_rel) = rest[lab_idx + 1..].iter().position(|t| t == "state")
                && rest[lab_idx + 1 + state_rel + 1..]
                    .iter()
                    .any(|t| t == "set")
            {
                return Some(&rest[lab_idx + 1..]);
            }
        }
        pos += 1;
    }
    None
}

fn check_single_stage_decision(
    study_root: &Path,
    target_stage: Option<&str>,
) -> Option<GateDecision> {
    let stage_to_check = match target_stage {
        Some(s) if s != "complete" => s.to_string(),
        _ => {
            let Ok(bytes) = read_regular_file(&study_root.join(".exactory/study.json")) else {
                return Some(GateDecision::Deny {
                    rule: "enforce-decision-log".into(),
                    reason: "[decision-log] Cannot read .exactory/study.json to verify current stage decision.".into(),
                });
            };
            let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
                return Some(GateDecision::Deny {
                    rule: "enforce-decision-log".into(),
                    reason: "[decision-log] .exactory/study.json contains invalid JSON; refusing state completion.".into(),
                });
            };
            val.get("stage")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        }
    };

    let log_path = study_root.join(".exactory/decisions.jsonl");
    let count = read_regular_file(&log_path).ok().map_or(0, |bytes| {
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|line| {
                serde_json::from_str::<Value>(line)
                    .ok()
                    .and_then(|v| v.get("stage").and_then(Value::as_str).map(str::to_string))
                    .as_deref()
                    == Some(stage_to_check.as_str())
            })
            .count()
    });

    if count == 0 {
        return Some(GateDecision::Deny {
            rule: "enforce-decision-log".into(),
            reason: format!(
                "[decision-log] Stage '{stage_to_check}' has no recorded decision in .exactory/decisions.jsonl. Run `exactory lab decide` first."
            ),
        });
    }
    None
}

fn check_decision_log_command(cwd: &Path, tokens: &[String], depth: usize) -> Option<GateDecision> {
    for segment in tokens.split(|tok| is_separator(tok)) {
        if let Some(rest) = find_lab_state_set_slice(segment) {
            let mut seg_status: Option<&str> = None;
            let mut seg_stage: Option<&str> = None;
            let mut idx = 0;
            while idx < rest.len() {
                let tok = rest[idx].as_str();
                if let Some(val) = tok.strip_prefix("--status=") {
                    if seg_status.is_none() {
                        seg_status = Some(val);
                    }
                } else if tok == "--status"
                    && let Some(val) = rest.get(idx + 1)
                {
                    if seg_status.is_none() {
                        seg_status = Some(val.as_str());
                    }
                    idx += 1;
                } else if let Some(val) = tok.strip_prefix("--stage=") {
                    if seg_stage.is_none() {
                        seg_stage = Some(val);
                    }
                } else if tok == "--stage"
                    && let Some(val) = rest.get(idx + 1)
                {
                    if seg_stage.is_none() {
                        seg_stage = Some(val.as_str());
                    }
                    idx += 1;
                }
                idx += 1;
            }
            if (seg_status == Some("done") || seg_stage == Some("complete"))
                && let Some(study_root) = find_ancestor_study_root(cwd)
                && let Some(denied) = check_single_stage_decision(&study_root, seg_stage)
            {
                return Some(denied);
            }
        }

        for (pos, tok) in segment.iter().enumerate() {
            let lower_base = extract_basename(tok).to_ascii_lowercase();
            if SHELL_NAMES.contains(&lower_base.as_str()) {
                for (j, arg) in segment[pos + 1..].iter().enumerate() {
                    if is_shell_c_flag(arg)
                        && let Some(script) = segment.get(pos + 2 + j)
                    {
                        if depth >= MAX_NESTED_SHELL_DEPTH {
                            if script.contains("exactory") && script.contains("state") {
                                return Some(GateDecision::Deny {
                                    rule: "enforce-decision-log".into(),
                                    reason: "[decision-log] Nested shell exceeds inspection depth for state command.".into(),
                                });
                            }
                            break;
                        }
                        if let Ok(inner) = split_shell_words(script)
                            && let Some(denied) = check_decision_log_command(cwd, &inner, depth + 1)
                        {
                            return Some(denied);
                        }
                        break;
                    }
                }
            }
        }
    }
    None
}

fn check_experiment_rules(cwd: &Path, command: &str) -> GateDecision {
    let scrubbed = remove_safe_data_heredoc_bodies(command);
    for (compiled, reason) in get_deny_regexes() {
        match compiled {
            Ok(re) => {
                if re.is_match(&scrubbed) {
                    return GateDecision::Deny {
                        rule: "guard-experiment-exec".into(),
                        reason: format!("[guard-experiment-exec] Blocked: {reason}"),
                    };
                }
            }
            Err(err) => {
                return GateDecision::Deny {
                    rule: "guard-experiment-exec".into(),
                    reason: format!("fail-closed gate regex error: {err}"),
                };
            }
        }
    }

    let tokens = match split_shell_words(&scrubbed) {
        Ok(t) => t,
        Err(err) => {
            return GateDecision::Deny {
                rule: "guard-shell-parse".into(),
                reason: format!("fail-closed: cannot parse shell command ({err})"),
            };
        }
    };

    if has_workspace_state_shell_write(cwd, &tokens, 0) {
        return GateDecision::Deny {
            rule: "guard-experiment-exec".into(),
            reason: "[guard-experiment-exec] Blocked: shell write targeting .exactory".into(),
        };
    }

    GateDecision::Allow
}

fn is_hex_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

type ParsedRegistry = (
    BTreeMap<PathBuf, (String, String)>,
    BTreeMap<String, PathBuf>,
);

fn parse_and_validate_registry(reg_path: &Path) -> Result<ParsedRegistry, String> {
    let bytes = read_regular_file(reg_path)
        .map_err(|e| format!("cannot read registry {}: {e}", reg_path.display()))?;
    let doc = parse_gate_json(&bytes)
        .ok_or_else(|| format!("invalid registry JSON {}", reg_path.display()))?;
    let obj = doc
        .as_object()
        .ok_or_else(|| format!("registry {} must be a JSON object", reg_path.display()))?;
    if obj.len() != 3
        || !obj.contains_key("schema_version")
        || !obj.contains_key("roots")
        || !obj.contains_key("sessions")
    {
        return Err(format!(
            "registry {} has unexpected keys",
            reg_path.display()
        ));
    }
    if obj.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err(format!(
            "registry {} has unsupported schema_version",
            reg_path.display()
        ));
    }
    let roots_arr = obj
        .get("roots")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("registry {} roots must be an array", reg_path.display()))?;
    let mut identities: BTreeMap<PathBuf, (String, String)> = BTreeMap::new();
    for entry in roots_arr {
        let Some(map) = entry.as_object() else {
            return Err(format!(
                "registry {} root entry must be an object",
                reg_path.display()
            ));
        };
        let path_str = map
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| Path::new(s).is_absolute())
            .ok_or_else(|| format!("registry {} contains invalid root path", reg_path.display()))?;
        let obj_id = map
            .get("objective_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                format!(
                    "registry {} root entry missing objective_id",
                    reg_path.display()
                )
            })?;
        let digest = map
            .get("contract_digest")
            .and_then(Value::as_str)
            .filter(|s| is_hex_sha256(s))
            .ok_or_else(|| {
                format!(
                    "registry {} root entry missing valid contract_digest",
                    reg_path.display()
                )
            })?;
        let pb = resolve_effective_path(Path::new("/"), Path::new(path_str));
        let identity = (obj_id.to_string(), digest.to_string());
        if let Some(prev) = identities.insert(pb.clone(), identity.clone())
            && prev != identity
        {
            return Err(format!(
                "registry {} contains conflicting root identity for {}",
                reg_path.display(),
                pb.display()
            ));
        }
    }
    let sessions_obj = obj
        .get("sessions")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("registry {} sessions must be an object", reg_path.display()))?;
    let mut sessions = BTreeMap::new();
    for (key, value) in sessions_obj {
        let valid_prefix = key.starts_with("claude:")
            || key.starts_with("codex:")
            || key.starts_with("antigravity:");
        let has_suffix = key.split_once(':').is_some_and(|(_, id)| !id.is_empty());
        if !valid_prefix || !has_suffix {
            return Err(format!(
                "registry {} contains invalid session key '{key}'",
                reg_path.display()
            ));
        }
        if let Some(path_str) = value
            .get("target")
            .and_then(|t| t.get("root"))
            .and_then(|r| r.get("path"))
            .and_then(Value::as_str)
        {
            let resolved = resolve_effective_path(Path::new("/"), Path::new(path_str));
            sessions.insert(key.clone(), resolved);
        }
    }
    Ok((identities, sessions))
}

pub(crate) fn discover_registries_strict(
    cwd: &Path,
    extra_paths: &[PathBuf],
) -> Result<RegistrySnapshot, String> {
    let mut roots_set: HashSet<PathBuf> = HashSet::new();
    let mut identities: BTreeMap<PathBuf, (String, String)> = BTreeMap::new();
    let mut sessions: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut registries_set: HashSet<PathBuf> = HashSet::new();
    let mut has_any_registry_root = false;

    let mut seeds = collect_candidate_paths(cwd, Path::new("."));
    for path in extra_paths {
        seeds.extend(collect_candidate_paths(cwd, path));
    }

    for seed in seeds {
        for anc in seed.ancestors() {
            let tree = anc.join(".search").join("tree.json");
            if check_regular_file_strict(&tree)? {
                roots_set.insert(resolve_effective_path(cwd, anc));
            }
            let meta_dir = anc.join(".exactory");
            let reg_path = meta_dir.join("math-search.json");
            if check_is_symlink_strict(&meta_dir)? || check_is_symlink_strict(&reg_path)? {
                return Err(format!(
                    "symlinked math-search registry rejected at {}",
                    reg_path.display()
                ));
            }
            if check_path_exists_strict(&reg_path)? {
                let resolved_reg = resolve_effective_path(cwd, &reg_path);
                if registries_set.insert(resolved_reg.clone()) {
                    let (reg_identities, reg_sessions) =
                        parse_and_validate_registry(&resolved_reg)?;
                    if !reg_identities.is_empty() {
                        has_any_registry_root = true;
                    }
                    for (root_path, identity) in reg_identities {
                        if let Some(prev) = identities.insert(root_path.clone(), identity.clone())
                            && prev != identity
                        {
                            return Err(format!(
                                "conflicting math-search registry identity for {}",
                                root_path.display()
                            ));
                        }
                        roots_set.insert(root_path);
                    }
                    for (sid, root_path) in reg_sessions {
                        if let Some(prev) = sessions.insert(sid.clone(), root_path.clone())
                            && prev != root_path
                        {
                            return Err(format!(
                                "conflicting math-search session binding for '{sid}'"
                            ));
                        }
                    }
                }
            }
        }
    }

    let mut roots: Vec<PathBuf> = roots_set.into_iter().collect();
    roots.sort();
    let mut registries: Vec<PathBuf> = registries_set.into_iter().collect();
    registries.sort();
    Ok(RegistrySnapshot {
        roots,
        identities,
        sessions,
        registries,
        has_any_registry_root,
    })
}

fn is_trusted_harness_bin_dir(
    dir: &Path,
    cwd: &Path,
    roots: &[PathBuf],
    trusted_plugin_roots: &[PathBuf],
) -> bool {
    if !dir.is_absolute() || !is_safe_real_directory(dir) {
        return false;
    }
    let Ok(canon) = fs::canonicalize(dir) else {
        return false;
    };
    let norm_cwd = resolve_effective_path(cwd, Path::new("."));
    if canon.starts_with(&norm_cwd) || roots.iter().any(|r| canon.starts_with(r)) {
        return false;
    }
    if trusted_plugin_roots
        .iter()
        .any(|root| canon == root.join("bin"))
    {
        return true;
    }
    if let Ok(self_exe) = std::env::current_exe().and_then(fs::canonicalize)
        && let Some(self_dir) = self_exe.parent()
        && canon == self_dir
        && !self_dir.starts_with(&norm_cwd)
        && !roots.iter().any(|r| self_dir.starts_with(r))
    {
        return true;
    }
    false
}

fn strip_leading_path_export_with_dir<'a>(
    command: &'a str,
    cwd: &Path,
    roots: &[PathBuf],
    trusted_plugin_roots: &[PathBuf],
) -> (&'a str, Option<PathBuf>) {
    let trimmed = command.trim_start();
    let Some(rest) = trimmed.strip_prefix("export PATH=") else {
        return (trimmed, None);
    };
    let Some(semi_idx) = rest.find(';') else {
        return (trimmed, None);
    };
    let raw_value = rest[..semi_idx].trim();
    let Some(dir_part) = raw_value
        .strip_suffix(":\"$PATH\"")
        .or_else(|| raw_value.strip_suffix(":$PATH"))
    else {
        return (trimmed, None);
    };
    if dir_part.chars().any(|c| {
        matches!(
            c,
            ';' | '&'
                | '|'
                | '<'
                | '>'
                | '$'
                | '`'
                | '\n'
                | '\r'
                | '('
                | ')'
                | '{'
                | '}'
                | '*'
                | '?'
                | '['
                | '~'
                | ':'
        )
    }) {
        return (trimmed, None);
    }
    let Ok(tokens) = split_shell_words(dir_part) else {
        return (trimmed, None);
    };
    if tokens.len() != 1 {
        return (trimmed, None);
    }
    let candidate_dir = PathBuf::from(&tokens[0]);
    if is_trusted_harness_bin_dir(&candidate_dir, cwd, roots, trusted_plugin_roots) {
        (rest[semi_idx + 1..].trim_start(), Some(candidate_dir))
    } else {
        (trimmed, None)
    }
}

fn strip_leading_path_export<'a>(
    command: &'a str,
    cwd: &Path,
    roots: &[PathBuf],
    trusted_plugin_roots: &[PathBuf],
) -> &'a str {
    strip_leading_path_export_with_dir(command, cwd, roots, trusted_plugin_roots).0
}

fn is_exec_resolution_env_assignment(raw_assignment: &str) -> bool {
    let Some((key, _)) = raw_assignment.split_once('=') else {
        return false;
    };
    let upper = key.trim().to_ascii_uppercase();
    if upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper.starts_with("PYTHON")
        || upper.starts_with("GIT_")
        || upper.starts_with("EXACTORY_")
    {
        return true;
    }
    matches!(
        upper.as_str(),
        "PATH"
            | "CDPATH"
            | "FPATH"
            | "IFS"
            | "ENV"
            | "BASH_ENV"
            | "ZDOTDIR"
            | "SHELL"
            | "NODE_OPTIONS"
            | "NODE_PATH"
            | "RUBYOPT"
            | "PERL5OPT"
            | "PERL5LIB"
            | "RUSTC"
            | "RUSTC_WRAPPER"
            | "CARGO"
            | "LAKE"
            | "LEAN_PATH"
            | "LEAN_SYSROOT"
            | "ELAN_HOME"
            | "XDG_STATE_HOME"
            | "HOME"
            | "USERPROFILE"
    )
}

fn is_trusted_system_command_exec(
    cwd: &Path,
    raw_exec: &str,
    roots: &[PathBuf],
    prepended_bin_dir: Option<&Path>,
) -> bool {
    if raw_exec.contains('/') {
        return is_trusted_system_exec_path(cwd, Path::new(raw_exec), roots);
    }
    let norm_cwd = resolve_effective_path(cwd, Path::new("."));
    if let Some(dir) = prepended_bin_dir {
        let candidate = dir.join(raw_exec);
        match check_effective_executable_file(&candidate) {
            EffectiveExecAccess::Executable => {
                return is_trusted_system_exec_path(cwd, &candidate, roots);
            }
            EffectiveExecAccess::NotExecutable => {}
            EffectiveExecAccess::Ambiguous => return false,
        }
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            let candidate = cwd.join(&dir).join(raw_exec);
            match check_effective_executable_file(&candidate) {
                EffectiveExecAccess::NotExecutable => continue,
                EffectiveExecAccess::Executable | EffectiveExecAccess::Ambiguous => return false,
            }
        }
        let candidate = dir.join(raw_exec);
        match check_effective_executable_file(&candidate) {
            EffectiveExecAccess::Executable => {
                if dir.starts_with(&norm_cwd) || roots.iter().any(|r| dir.starts_with(r)) {
                    return false;
                }
                return is_trusted_system_exec_path(cwd, &candidate, roots);
            }
            EffectiveExecAccess::NotExecutable => {}
            EffectiveExecAccess::Ambiguous => return false,
        }
    }
    // Not installed anywhere on PATH (and not shadowed locally); invoking it only yields command-not-found.
    true
}

fn is_safe_real_directory(dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    if meta.permissions().mode() & 0o002 != 0 {
        return false;
    }
    true
}

fn has_verified_exactory_plugin_manifest(plugin_root: &Path) -> bool {
    for rel in [
        ".claude-plugin/plugin.json",
        ".codex-plugin/plugin.json",
        ".antigravity-plugin/plugin.json",
    ] {
        let manifest_path = plugin_root.join(rel);
        let Ok(meta) = fs::symlink_metadata(&manifest_path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        if meta.permissions().mode() & 0o002 != 0 {
            continue;
        }
        let Ok(bytes) = fs::read(&manifest_path) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        if let Ok(val) = serde_json::from_str::<Value>(text)
            && val.get("name").and_then(Value::as_str).map(str::trim) == Some("exactory")
        {
            return true;
        }
    }
    false
}

fn canonicalize_verified_plugin_root(
    candidate: &Path,
    cwd: &Path,
    roots: &[PathBuf],
) -> Option<PathBuf> {
    if !candidate.is_absolute() || !is_safe_real_directory(candidate) {
        return None;
    }
    let canon = fs::canonicalize(candidate).ok()?;
    let norm_cwd = resolve_effective_path(cwd, Path::new("."));
    if canon.starts_with(&norm_cwd) || roots.iter().any(|r| canon.starts_with(r)) {
        return None;
    }
    if !has_verified_exactory_plugin_manifest(&canon) {
        return None;
    }
    Some(canon)
}

fn resolve_trusted_plugin_roots(
    cwd: &Path,
    roots: &[PathBuf],
    explicit_plugin_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut trusted = Vec::new();
    if let Some(root) = explicit_plugin_root {
        if let Some(canon) = canonicalize_verified_plugin_root(root, cwd, roots) {
            trusted.push(canon);
        }
        return trusted;
    }
    if let Ok(exe) = std::env::current_exe().and_then(fs::canonicalize) {
        let mut cursor = exe.parent();
        while let Some(anc) = cursor {
            if let Some(canon) = canonicalize_verified_plugin_root(anc, cwd, roots) {
                if !trusted.contains(&canon) {
                    trusted.push(canon);
                }
                break;
            }
            cursor = anc.parent();
        }
    }
    if let Some(env_root) = std::env::var_os("EXACTORY_PLUGIN_ROOT") {
        let candidate = PathBuf::from(env_root);
        if let Some(canon) = canonicalize_verified_plugin_root(&candidate, cwd, roots)
            && !trusted.contains(&canon)
        {
            trusted.push(canon);
        }
    }
    trusted
}

fn is_allowed_harness_script(
    cwd: &Path,
    raw_script: &str,
    roots: &[PathBuf],
    trusted_plugin_roots: &[PathBuf],
) -> bool {
    if extract_basename(raw_script) != "attack.py" {
        return false;
    }
    // Python resolves script operands relative to cwd (never via PATH); canonicalize using Python semantics (P1-L).
    let raw_path = Path::new(raw_script);
    let resolved = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        cwd.join(raw_path)
    };
    let Ok(link_meta) = fs::symlink_metadata(&resolved) else {
        return false;
    };
    if link_meta.file_type().is_symlink() || !link_meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    if link_meta.permissions().mode() & 0o002 != 0 {
        return false;
    }
    let Ok(canon_script) = fs::canonicalize(&resolved) else {
        return false;
    };
    let norm_cwd = resolve_effective_path(cwd, Path::new("."));
    if canon_script.starts_with(&norm_cwd) || roots.iter().any(|r| canon_script.starts_with(r)) {
        return false;
    }
    // Resolve harness script ONLY against independently established canonical plugin installation roots (P1-9).
    for plugin_root in trusted_plugin_roots {
        let expected_skill = plugin_root.join("skills/math-solver/scripts/attack.py");
        if canon_script == expected_skill {
            let skills_dir = plugin_root.join("skills");
            let skill_dir = skills_dir.join("math-solver");
            let scripts_dir = skill_dir.join("scripts");
            if is_safe_real_directory(&skills_dir)
                && is_safe_real_directory(&skill_dir)
                && is_safe_real_directory(&scripts_dir)
            {
                return true;
            }
        }
        let expected_bin = plugin_root.join("bin/attack.py");
        if canon_script == expected_bin {
            let bin_dir = plugin_root.join("bin");
            if is_safe_real_directory(&bin_dir) {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EffectiveExecAccess {
    Executable,
    NotExecutable,
    Ambiguous,
}

fn check_effective_executable_file(path: &Path) -> EffectiveExecAccess {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return EffectiveExecAccess::NotExecutable;
        }
        Err(_) => return EffectiveExecAccess::Ambiguous,
    };
    if !meta.is_file() {
        return EffectiveExecAccess::NotExecutable;
    }
    #[cfg(unix)]
    {
        if meta.permissions().mode() & 0o111 == 0 {
            return EffectiveExecAccess::NotExecutable;
        }
        if !path.is_absolute() {
            return EffectiveExecAccess::Ambiguous;
        }
        // Query kernel effective credentials (euid, egid, supplementary groups, ACLs, noexec)
        // via POSIX `test -x` without unsafe code; fail closed as Ambiguous if unavailable (P1-K).
        for test_bin in ["/bin/test", "/usr/bin/test"] {
            if !Path::new(test_bin).is_file() {
                continue;
            }
            let Ok(status) = std::process::Command::new(test_bin)
                .arg("-x")
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
            else {
                return EffectiveExecAccess::Ambiguous;
            };
            return match status.code() {
                Some(0) => EffectiveExecAccess::Executable,
                Some(1) => EffectiveExecAccess::NotExecutable,
                _ => EffectiveExecAccess::Ambiguous,
            };
        }
        EffectiveExecAccess::Ambiguous
    }
    #[cfg(not(unix))]
    {
        EffectiveExecAccess::Executable
    }
}

fn is_allowed_harness_exec(
    cwd: &Path,
    raw_exec: &str,
    roots: &[PathBuf],
    prepended_bin_dir: Option<&Path>,
    trusted_plugin_roots: &[PathBuf],
) -> bool {
    let base = extract_basename(raw_exec);
    if !HARNESS_EXECUTABLES.contains(&base) {
        return false;
    }
    if base == "attack.py" {
        return is_allowed_harness_script(cwd, raw_exec, roots, trusted_plugin_roots);
    }
    let check_abs = |exec_path: &Path| -> bool {
        if !exec_path.is_absolute()
            || check_effective_executable_file(exec_path) != EffectiveExecAccess::Executable
        {
            return false;
        }
        let Ok(meta) = fs::metadata(exec_path) else {
            return false;
        };
        #[cfg(unix)]
        if meta.permissions().mode() & 0o002 != 0 {
            return false;
        }
        let Ok(canon_exec) = fs::canonicalize(exec_path) else {
            return false;
        };
        let norm_cwd = resolve_effective_path(cwd, Path::new("."));
        if canon_exec.starts_with(&norm_cwd) || roots.iter().any(|r| canon_exec.starts_with(r)) {
            return false;
        }
        if let Ok(self_exe) = std::env::current_exe().and_then(fs::canonicalize)
            && canon_exec == self_exe
        {
            return true;
        }
        // Require BOTH an exact allowed canonical executable name AND canonical residence inside
        // an independently established trusted harness bin directory (P1-11).
        let Some(canon_name) = canon_exec.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        if !ALLOWED_CANONICAL_HARNESS_BIN_NAMES.contains(&canon_name) {
            return false;
        }
        canon_exec
            .parent()
            .is_some_and(|p| is_trusted_harness_bin_dir(p, cwd, roots, trusted_plugin_roots))
    };
    if raw_exec.contains('/') {
        return check_abs(Path::new(raw_exec));
    }
    // Mirror POSIX shell PATH search semantics using kernel effective credentials: skip confirmed
    // non-executable entries, and fail closed immediately on any ambiguous resolution (P1-11, P1-K).
    if let Some(dir) = prepended_bin_dir {
        let candidate = dir.join(raw_exec);
        match check_effective_executable_file(&candidate) {
            EffectiveExecAccess::Executable => return check_abs(&candidate),
            EffectiveExecAccess::NotExecutable => {}
            EffectiveExecAccess::Ambiguous => return false,
        }
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            let candidate = cwd.join(&dir).join(raw_exec);
            match check_effective_executable_file(&candidate) {
                EffectiveExecAccess::NotExecutable => continue,
                EffectiveExecAccess::Executable | EffectiveExecAccess::Ambiguous => return false,
            }
        }
        let candidate = dir.join(raw_exec);
        match check_effective_executable_file(&candidate) {
            EffectiveExecAccess::Executable => return check_abs(&candidate),
            EffectiveExecAccess::NotExecutable => {}
            EffectiveExecAccess::Ambiguous => return false,
        }
    }
    // Fail closed when bare harness executable identity cannot be resolved on PATH (P1-I).
    false
}

fn is_safe_managed_sed(args: &[String]) -> bool {
    let mut has_quiet = false;
    let mut expect_script = false;
    let mut saw_script = false;
    for arg in args {
        if expect_script {
            expect_script = false;
            saw_script = true;
            if arg.is_empty()
                || !arg
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, ',' | '$' | ';' | 'p' | ' ' | '\t'))
            {
                return false;
            }
            continue;
        }
        if arg == "-n" || arg == "--quiet" || arg == "--silent" {
            has_quiet = true;
            continue;
        }
        if arg == "-e" || arg == "--expression" {
            expect_script = true;
            continue;
        }
        if arg.starts_with('-') {
            return false;
        }
        if !saw_script {
            saw_script = true;
            if arg.is_empty()
                || !arg
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, ',' | '$' | ';' | 'p' | ' ' | '\t'))
            {
                return false;
            }
        }
    }
    has_quiet && saw_script && !expect_script
}

fn has_glob_meta(token: &str) -> bool {
    token.contains('*') || token.contains('?') || token.contains('[')
}

fn is_archive_command(tokens: &[ShellToken]) -> bool {
    tokens.split(is_token_separator).any(|segment| {
        let mut words = segment.iter();
        while let Some(token) = words.next() {
            let word = token.text.as_str();
            if token.is_operator && ALL_REDIRECTIONS.contains(&word) {
                words.next();
                continue;
            }
            if is_env_assignment(word) || matches!(word, "{" | "!") {
                continue;
            }
            let base = extract_basename(word);
            if COMMAND_PREFIX_WORDS.contains(&base) {
                // Prefixes (including env with its own options) never qualify.
                return words.any(|t| matches!(extract_basename(&t.text), "tar" | "gtar"));
            }
            return matches!(base, "tar" | "gtar");
        }
        false
    })
}

// Only short options are recognized. Requiring f last keeps its argument a
// separate, unambiguous local path, even when flags are grouped differently.
fn parse_archive_operands(tokens: &[ShellToken]) -> Option<&str> {
    let mut flags = HashSet::new();
    let mut args = tokens.iter();
    loop {
        let group = args.next()?.text.strip_prefix('-')?;
        if group.is_empty() {
            return None;
        }
        for flag in group.chars() {
            if flags.contains(&'f') || !"txOzjJf".contains(flag) || !flags.insert(flag) {
                return None;
            }
        }
        if flags.contains(&'f') {
            break;
        }
    }
    let stdout = flags.contains(&'x');
    if flags.contains(&'t') == stdout
        || flags.contains(&'O') != stdout
        || ['z', 'j', 'J']
            .iter()
            .filter(|flag| flags.contains(flag))
            .count()
            > 1
    {
        return None;
    }
    let archive = args.next()?.text.as_str();
    if archive.is_empty() || archive.starts_with('-') || (stdout && args.len() == 0) {
        return None;
    }
    for member in args {
        let name = member.text.as_str();
        if name.starts_with(['/', '-']) || name.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return None;
        }
    }
    Some(archive)
}

fn is_system_archive_binary(path: &Path) -> bool {
    matches!(
        path.parent().and_then(Path::to_str),
        Some("/bin" | "/usr/bin" | "/usr/local/bin" | "/opt/homebrew/bin")
    )
}

fn is_trusted_archive_program(cwd: &Path, command: &str, roots: &[PathBuf]) -> bool {
    let base = extract_basename(command);
    let is_tar = matches!(base, "tar" | "gtar");
    let candidate = if command.contains('/') {
        PathBuf::from(command)
    } else {
        let Some(path) = std::env::var_os("PATH") else {
            return false;
        };
        let mut found = None;
        for dir in std::env::split_paths(&path) {
            if !dir.is_absolute() {
                return false;
            }
            let file = dir.join(command);
            match fs::symlink_metadata(&file) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return false,
                Ok(_) => {
                    found = Some(file);
                    break;
                }
            }
        }
        let Some(file) = found else {
            // Some tar implementations decompress internally. An absent
            // optional helper cannot shadow one, but tar itself must resolve.
            return !is_tar;
        };
        file
    };
    if !is_system_archive_binary(&candidate) || !is_trusted_system_exec_path(cwd, &candidate, roots)
    {
        return false;
    }
    let Ok(resolved) = fs::canonicalize(&candidate) else {
        return false;
    };
    let Some(name) = resolved.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if is_tar {
        // macOS /usr/bin/tar is a link to /usr/bin/bsdtar.
        if !matches!(name, "tar" | "gtar" | "bsdtar") {
            return false;
        }
    } else if name != base {
        return false;
    }
    if is_system_archive_binary(&resolved) {
        return true;
    }
    let package = if is_tar { "gnu-tar" } else { base };
    ["/opt/homebrew/Cellar", "/usr/local/Cellar"]
        .iter()
        .any(|prefix| {
            resolved
                .strip_prefix(Path::new(prefix).join(package))
                .is_ok_and(|rel| {
                    rel.components().count() == 3
                        && rel.parent().is_some_and(|p| p.ends_with("bin"))
                })
        })
}

fn resolve_inspection_archive(cwd: &Path, archive: &str) -> Option<Vec<PathBuf>> {
    let raw = resolve_base_cwd(cwd).join(archive);
    // Inspect the original components before normalizing any '..'. A link
    // followed by '..' need not name the lexical parent.
    for ancestor in raw.ancestors().skip(1) {
        if !fs::symlink_metadata(ancestor).ok()?.is_dir() {
            return None;
        }
    }
    let meta = fs::symlink_metadata(&raw).ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return None;
    }
    let lexical = normalize_lexical_path(cwd, &raw);
    let resolved = fs::canonicalize(&raw).ok()?;
    if lexical == resolved {
        Some(vec![lexical])
    } else {
        Some(vec![lexical, resolved])
    }
}

fn evaluate_archive_inspection(cwd: &Path, command: &str) -> Option<GateDecision> {
    let tokens = match split_shell_tokens(command) {
        Ok(tokens) if is_archive_command(&tokens) => tokens,
        Err(_)
            if command
                .split_whitespace()
                .any(|w| matches!(extract_basename(w), "tar" | "gtar")) =>
        {
            return Some(GateDecision::Deny {
                rule: GateRule::parse_failure(),
                reason: "cannot parse archive inspection command".into(),
            });
        }
        _ => return None,
    };
    let denied = Some(GateDecision::Deny {
        rule: GateRule::attack_failure("policy_denial", "archive_inspection_not_allowed"),
        reason: "archive inspection requires trusted tar, a local unprotected archive and literal members in list or stdout mode".into(),
    });
    let (exec, args) = tokens.split_first()?;
    // Restrict raw shell syntax too. Tokenization discards escapes, comments
    // and quote boundaries, so checking only parsed words would be ambiguous.
    if !matches!(extract_basename(&exec.text), "tar" | "gtar")
        || tokens.iter().any(|t| t.is_operator)
        || !command
            .chars()
            .all(|c| c.is_alphanumeric() || " \t_./+-'\"".contains(c))
        || [
            "TAR_OPTIONS",
            "TAPE",
            "GZIP",
            "BZIP",
            "BZIP2",
            "XZ_DEFAULTS",
            "XZ_OPT",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "BASH_FUNC_tar%%",
            "BASH_FUNC_gtar%%",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return denied;
    }
    let Some(archive) = parse_archive_operands(args) else {
        return denied;
    };
    let Some(paths) = resolve_inspection_archive(cwd, archive) else {
        return denied;
    };
    // Member names are never discovery seeds. Verify the roots discovered
    // from the cwd and the archive itself, even for a list without members.
    let state = match discover_registries_strict(cwd, &paths) {
        Ok(state) => state,
        Err(err) => {
            return Some(GateDecision::Deny {
                rule: GateRule::registry_failure(),
                reason: format!("cannot check archive: {err}. {CANNOT_CHECK_GUIDANCE_MSG}"),
            });
        }
    };
    // Tar can auto-detect compression and search PATH for a decompressor
    // even without a compression flag.
    if !is_trusted_archive_program(cwd, &exec.text, &state.roots)
        || ["gzip", "bzip2", "xz", "zstd", "lzip", "lzop"]
            .iter()
            .any(|name| !is_trusted_archive_program(cwd, name, &state.roots))
        || paths.iter().any(|path| {
            state.roots.iter().any(|root| path.starts_with(root))
                || path
                    .components()
                    .any(|part| part.as_os_str().eq_ignore_ascii_case(".search"))
                || check_exactory_file_write(path).is_some()
                || check_protected_file_write(path, &state.registries, false).is_some()
                || (path.components().any(|part| {
                    matches!(part.as_os_str().to_str(), Some("final" | "intermediate"))
                }) && check_output_views_write(path).is_some())
        })
    {
        return denied;
    }
    Some(check_roots_guard_status(&state.roots, &state.identities).unwrap_or(GateDecision::Allow))
}

fn extract_shell_path_candidates(cwd: &Path, command: &str, roots: &[PathBuf]) -> Vec<PathBuf> {
    let trusted_plugin_roots = resolve_trusted_plugin_roots(cwd, roots, None);
    let stripped = strip_leading_path_export(command, cwd, roots, &trusted_plugin_roots);
    let Ok(tokens) = split_shell_words(stripped) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut is_cmd_pos = true;
    let mut is_interpreter = false;
    let mut skip_next = false;
    for tok in &tokens {
        if is_separator(tok) {
            is_cmd_pos = true;
            is_interpreter = false;
            skip_next = false;
            continue;
        }
        if skip_next {
            skip_next = false;
            continue;
        }
        if ALL_REDIRECTIONS.contains(&tok.as_str()) {
            continue;
        }
        if is_cmd_pos && !is_env_assignment(tok) && !tok.starts_with('-') {
            let base = extract_basename(tok).to_ascii_lowercase();
            if !COMMAND_PREFIX_WORDS.contains(&base.as_str()) {
                is_interpreter = INTERPRETER_NAMES.contains(&base.as_str());
                is_cmd_pos = false;
            }
            continue;
        }
        if is_interpreter && INTERPRETER_PAYLOAD_FLAGS.contains(&tok.as_str()) {
            skip_next = true;
            continue;
        }
        let candidate = extract_option_path_operand(tok)
            .or_else(|| tok.strip_prefix("if="))
            .unwrap_or(tok);
        if candidate.starts_with('-') {
            continue;
        }
        if is_path_candidate(candidate) {
            out.extend(collect_candidate_paths(cwd, Path::new(candidate)));
        }
    }
    out
}

fn check_cp_write_destination(args: &[String]) -> Result<&str, String> {
    let mut operands = Vec::new();
    let mut after_double_dash = false;
    for arg in args {
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && arg.starts_with('-') {
            let flags = &arg[1..];
            if flags.is_empty()
                || !flags.bytes().all(|b| {
                    matches!(
                        b,
                        b'a' | b'f' | b'H' | b'i' | b'L' | b'n' | b'P' | b'p' | b'R' | b'r' | b'v'
                    )
                })
            {
                return Err(format!(
                    "unsupported cp flag '{arg}' inside managed search tree"
                ));
            }
            continue;
        }
        if has_glob_meta(arg) {
            return Err(
                "glob metacharacters are not allowed in cp inside managed search tree".into(),
            );
        }
        operands.push(arg.as_str());
    }
    if operands.len() < 2 {
        return Err("cp requires source and destination operands".into());
    }
    operands
        .last()
        .copied()
        .ok_or_else(|| "cp missing destination operand".into())
}

fn is_version_probe_executable_name(base: &str) -> bool {
    VERSION_PROBE_BASE_COMMANDS.contains(&base)
        || base
            .strip_prefix("python3.")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn is_trusted_system_exec_path(cwd: &Path, exec_path: &Path, roots: &[PathBuf]) -> bool {
    if !exec_path.is_absolute()
        || check_effective_executable_file(exec_path) != EffectiveExecAccess::Executable
    {
        return false;
    }
    let Ok(canon_exec) = fs::canonicalize(exec_path) else {
        return false;
    };
    let Ok(meta) = fs::metadata(&canon_exec) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    if meta.permissions().mode() & 0o002 != 0 {
        return false;
    }
    let norm_cwd = resolve_effective_path(cwd, Path::new("."));
    if canon_exec.starts_with(&norm_cwd) || roots.iter().any(|r| canon_exec.starts_with(r)) {
        return false;
    }
    let Some(parent) = canon_exec.parent() else {
        return false;
    };
    if let Ok(pmeta) = fs::metadata(parent) {
        #[cfg(unix)]
        if pmeta.permissions().mode() & 0o002 != 0 {
            return false;
        }
    } else {
        return false;
    }
    true
}

fn is_trusted_probe_executable(
    cwd: &Path,
    raw_exec: &str,
    roots: &[PathBuf],
    prepended_bin_dir: Option<&Path>,
) -> bool {
    let base = extract_basename(raw_exec);
    if !is_version_probe_executable_name(base) && base != "which" {
        return false;
    }
    is_trusted_system_command_exec(cwd, raw_exec, roots, prepended_bin_dir)
}

fn is_safe_version_probe_segment(
    cwd: &Path,
    raw_exec: &str,
    args: &[String],
    roots: &[PathBuf],
    prepended_bin_dir: Option<&Path>,
) -> bool {
    let base = extract_basename(raw_exec);
    if !is_trusted_probe_executable(cwd, raw_exec, roots, prepended_bin_dir) {
        return false;
    }
    if base == "which" {
        let mut saw_name = false;
        for arg in args {
            if arg == "-a" {
                continue;
            }
            if arg.starts_with('-') || arg.contains('/') || has_glob_meta(arg) || arg.is_empty() {
                return false;
            }
            saw_name = true;
        }
        return saw_name;
    }
    matches!(
        args.iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice(),
        ["-V"] | ["--version"] | ["-VV"]
    )
}

fn is_null_sink_target(raw: &str) -> bool {
    raw == "/dev/null"
}

fn is_fd_token(raw: &str) -> bool {
    matches!(raw, "0" | "1" | "2")
}

fn is_token_separator(tok: &ShellToken) -> bool {
    tok.is_operator && is_separator(&tok.text)
}

fn check_managed_shell_command(
    cwd: &Path,
    command: &str,
    state: &RegistrySnapshot,
    trusted_plugin_roots: &[PathBuf],
) -> Result<Option<GateDecision>, String> {
    let (stripped, prepended_bin_dir) =
        strip_leading_path_export_with_dir(command, cwd, &state.roots, trusted_plugin_roots);
    if stripped
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '$' | '`' | '{' | '}' | '~' | '(' | ')'))
    {
        return Ok(Some(GateDecision::Deny {
            rule: "guard-attack-files".into(),
            reason: "shell expansion, grouping, or newline is blocked inside managed search tree"
                .into(),
        }));
    }
    let tokens = split_shell_tokens(stripped)?;
    if tokens.is_empty() {
        return Ok(None);
    }
    if tokens.last().is_some_and(is_token_separator) {
        return Err("trailing shell separator inside managed search tree".into());
    }

    let mut segments: Vec<Vec<ShellToken>> = vec![Vec::new()];
    for tok in tokens {
        if tok.is_operator && matches!(tok.text.as_str(), ";" | "&&" | "||" | "|") {
            segments.push(Vec::new());
            continue;
        }
        if tok.is_operator && matches!(tok.text.as_str(), "&" | "<" | "<<" | "<<-" | "<<<" | "<&") {
            return Ok(Some(GateDecision::Deny {
                rule: "guard-attack-files".into(),
                reason: format!(
                    "shell operator '{}' is blocked inside managed search tree",
                    tok.text
                ),
            }));
        }
        if let Some(last) = segments.last_mut() {
            last.push(tok);
        }
    }

    let is_multi_segment = segments.len() > 1;
    let mut write_targets: Vec<PathBuf> = Vec::new();
    for seg in &segments {
        if seg.is_empty() {
            return Err("empty command segment inside managed search tree".into());
        }
        let mut idx = 0;
        let mut clean_args = Vec::new();
        while idx < seg.len() {
            let tok = &seg[idx];
            if tok.is_operator {
                let op = tok.text.as_str();
                if matches!(op, ">" | ">>" | ">|") {
                    let target = seg
                        .get(idx + 1)
                        .filter(|t| !t.is_operator)
                        .ok_or_else(|| "redirection missing target".to_string())?;
                    if !target.quoted && has_glob_meta(&target.text) {
                        return Ok(Some(GateDecision::Deny {
                            rule: "guard-attack-files".into(),
                            reason: "glob metacharacter blocked in redirection target".into(),
                        }));
                    }
                    if !is_null_sink_target(&target.text) {
                        write_targets.extend(collect_candidate_paths(cwd, Path::new(&target.text)));
                    }
                    idx += 2;
                    continue;
                }
                if op == ">&"
                    && seg
                        .get(idx + 1)
                        .is_some_and(|t| !t.is_operator && (t.text == "-" || is_fd_token(&t.text)))
                {
                    idx += 2;
                    continue;
                }
                if OUTPUT_REDIRECTIONS.contains(&op) {
                    return Ok(Some(GateDecision::Deny {
                        rule: "guard-attack-files".into(),
                        reason: format!("redirection '{op}' is blocked inside managed search tree"),
                    }));
                }
            }
            clean_args.push(tok.text.clone());
            idx += 1;
        }
        let mut cmd_idx = 0;
        while cmd_idx < clean_args.len() && is_env_assignment(&clean_args[cmd_idx]) {
            if is_exec_resolution_env_assignment(&clean_args[cmd_idx]) {
                return Ok(Some(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: format!(
                        "environment override '{}' affecting executable resolution is blocked inside managed search tree",
                        clean_args[cmd_idx]
                    ),
                }));
            }
            cmd_idx += 1;
        }
        if clean_args.get(cmd_idx).map(String::as_str) == Some("env") {
            if !is_trusted_system_command_exec(
                cwd,
                "env",
                &state.roots,
                prepended_bin_dir.as_deref(),
            ) {
                return Ok(Some(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: "untrusted 'env' executable is blocked inside managed search tree"
                        .into(),
                }));
            }
            cmd_idx += 1;
            if clean_args
                .get(cmd_idx)
                .is_some_and(|tok| tok.starts_with('-'))
            {
                return Ok(Some(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: "env option flags are blocked inside managed search tree".into(),
                }));
            }
            while cmd_idx < clean_args.len() && is_env_assignment(&clean_args[cmd_idx]) {
                if is_exec_resolution_env_assignment(&clean_args[cmd_idx]) {
                    return Ok(Some(GateDecision::Deny {
                        rule: "guard-attack-files".into(),
                        reason: format!(
                            "environment override '{}' affecting executable resolution is blocked inside managed search tree",
                            clean_args[cmd_idx]
                        ),
                    }));
                }
                cmd_idx += 1;
            }
        }
        let Some(exec_tok) = clean_args.get(cmd_idx) else {
            return Err("command missing executable inside managed search tree".into());
        };
        let mut raw_exec = exec_tok.as_str();
        let mut args = &clean_args[cmd_idx + 1..];
        let mut is_validated_harness_script = false;
        let exec_base = extract_basename(raw_exec);
        if (exec_base == "python" || exec_base == "python3")
            && let Some(first_arg) = args.first()
            && extract_basename(first_arg) == "attack.py"
        {
            if !is_trusted_system_command_exec(
                cwd,
                raw_exec,
                &state.roots,
                prepended_bin_dir.as_deref(),
            ) {
                return Ok(Some(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: format!(
                        "untrusted python interpreter '{raw_exec}' is blocked inside managed search tree"
                    ),
                }));
            }
            // Separate interpreter check from Python script operand check (resolved relative to cwd, never PATH; P1-L, P1-9).
            if !is_allowed_harness_script(cwd, first_arg, &state.roots, trusted_plugin_roots) {
                return Ok(Some(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: format!(
                        "untrusted or unresolved harness script '{first_arg}' is blocked inside managed search tree"
                    ),
                }));
            }
            raw_exec = first_arg.as_str();
            args = &args[1..];
            is_validated_harness_script = true;
        }
        let base = extract_basename(raw_exec);
        let is_version_probe = !is_validated_harness_script
            && is_safe_version_probe_segment(
                cwd,
                raw_exec,
                args,
                &state.roots,
                prepended_bin_dir.as_deref(),
            );
        let is_read_only = is_version_probe
            || (!is_validated_harness_script
                && MANAGED_READ_ONLY_COMMANDS.contains(&base)
                && is_trusted_system_command_exec(
                    cwd,
                    raw_exec,
                    &state.roots,
                    prepended_bin_dir.as_deref(),
                ));
        let is_harness = is_validated_harness_script
            || is_allowed_harness_exec(
                cwd,
                raw_exec,
                &state.roots,
                prepended_bin_dir.as_deref(),
                trusted_plugin_roots,
            );
        let is_write = !is_validated_harness_script
            && MANAGED_WRITE_COMMANDS.contains(&base)
            && is_trusted_system_command_exec(
                cwd,
                raw_exec,
                &state.roots,
                prepended_bin_dir.as_deref(),
            );
        if !is_read_only && !is_harness && !is_write {
            return Ok(Some(GateDecision::Deny {
                rule: GateRule::attack_failure("policy_denial", "managed_command_not_allowed"),
                reason: format!(
                    "command '{raw_exec}' is not allowlisted inside managed search tree"
                ),
            }));
        }
        if is_multi_segment && (!is_read_only || !write_targets.is_empty()) {
            return Ok(Some(GateDecision::Deny {
                rule: "guard-attack-files".into(),
                reason: "compound shell command containing a write or non-read-only executable is blocked inside managed search tree".into(),
            }));
        }
        if is_read_only {
            let allows_plain_glob =
                write_targets.is_empty() && MANAGED_READ_ONLY_GLOB_COMMANDS.contains(&base);
            if !allows_plain_glob && args.iter().any(|a| has_glob_meta(a)) {
                return Ok(Some(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: format!(
                        "glob metacharacter blocked on '{base}' inside managed search tree"
                    ),
                }));
            }
            if base == "rg"
                && args
                    .iter()
                    .any(|a| a.starts_with("--pre") || a.starts_with("--hostname-bin"))
            {
                return Ok(Some(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: "rg preprocessor flags are blocked inside managed search tree".into(),
                }));
            }
        } else if base == "sed" {
            if !is_safe_managed_sed(args) || args.iter().any(|a| has_glob_meta(a)) {
                return Ok(Some(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: "only read-only `sed -n` line-range print commands are allowed inside managed search tree".into(),
                }));
            }
        } else if base == "cp" {
            let dest = check_cp_write_destination(args)?;
            write_targets.extend(collect_candidate_paths(cwd, Path::new(dest)));
        } else if is_write {
            for arg in args {
                if has_glob_meta(arg) {
                    return Ok(Some(GateDecision::Deny {
                        rule: "guard-attack-files".into(),
                        reason: format!(
                            "glob metacharacter blocked on '{base}' inside managed search tree"
                        ),
                    }));
                }
                let candidate = extract_option_path_operand(arg).unwrap_or(arg);
                if candidate.starts_with('-') {
                    continue;
                }
                if is_path_candidate(candidate) {
                    write_targets.extend(collect_candidate_paths(cwd, Path::new(candidate)));
                }
            }
        }
    }

    for target in &write_targets {
        if let Some(denied) = check_exactory_file_write(target) {
            return Ok(Some(denied));
        }
        if let Some(denied) = check_protected_file_write(target, &state.registries, true) {
            return Ok(Some(denied));
        }
        if let Some(denied) = check_output_views_write(target) {
            return Ok(Some(denied));
        }
    }
    Ok(None)
}

fn is_inline_interpreter_name(base: &str) -> bool {
    SHELL_NAMES.contains(&base)
        || base == "python"
        || base == "python3"
        || base.starts_with("python3.")
        || matches!(base, "node" | "deno" | "bun" | "ruby" | "perl")
}

fn has_protected_text_reference(text: &str, cwd: &Path, roots: &[PathBuf]) -> bool {
    let lower = text.to_ascii_lowercase();
    if PROTECTED_PATH_TEXT_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return true;
    }
    let norm_cwd = resolve_effective_path(cwd, Path::new("."));
    for root in roots {
        let root_lower = root.to_string_lossy().to_ascii_lowercase();
        if lower.contains(&root_lower) {
            return true;
        }
        if let Ok(rel) = root.strip_prefix(&norm_cwd)
            && !rel.as_os_str().is_empty()
        {
            let rel_prefix =
                format!("{}/", rel.to_string_lossy().replace('\\', "/")).to_ascii_lowercase();
            if lower.contains(&rel_prefix) {
                return true;
            }
        }
    }
    false
}

fn has_unquoted_zsh_glob_qualifier(tokens: &[ShellToken]) -> bool {
    let mut depth = 0usize;
    for tok in tokens {
        if tok.is_operator && !tok.quoted {
            if tok.text == "(" {
                depth += 1;
            } else if tok.text == ")" {
                depth = depth.saturating_sub(1);
            }
            continue;
        }
        if depth > 0 && tok.text.contains("e:") {
            return true;
        }
    }
    false
}

fn collect_unmanaged_segment_write_targets(
    cwd: &Path,
    seg: &[ShellToken],
    full_command: &str,
    roots: &[PathBuf],
) -> Result<Vec<PathBuf>, GateDecision> {
    let mut targets = Vec::new();
    let mut clean_args: Vec<&str> = Vec::new();
    let mut idx = 0usize;
    let mut has_heredoc = false;
    while idx < seg.len() {
        let tok = &seg[idx];
        if tok.is_operator {
            let op = tok.text.as_str();
            if matches!(op, "<<" | "<<-" | "<<<") {
                has_heredoc = true;
                idx += 2;
                continue;
            }
            if OUTPUT_REDIRECTIONS.contains(&op) {
                let is_fd_dup = op == ">&"
                    && seg.get(idx + 1).is_some_and(|next| {
                        !next.is_operator
                            && (next.text == "-"
                                || (!next.text.is_empty()
                                    && next.text.bytes().all(|b| b.is_ascii_digit())))
                    });
                if !is_fd_dup
                    && let Some(next) = seg.get(idx + 1)
                    && !next.is_operator
                    && !is_null_sink_target(&next.text)
                    && is_path_candidate(&next.text)
                {
                    targets.extend(collect_candidate_paths(cwd, Path::new(&next.text)));
                    idx += 2;
                    continue;
                }
                idx += 2;
                continue;
            }
            if ALL_REDIRECTIONS.contains(&op) {
                idx += 2;
                continue;
            }
            idx += 1;
            continue;
        }
        clean_args.push(tok.text.as_str());
        idx += 1;
    }

    let mut cmd_idx = 0usize;
    while cmd_idx < clean_args.len()
        && (is_env_assignment(clean_args[cmd_idx])
            || matches!(
                extract_basename(clean_args[cmd_idx]),
                "env" | "command" | "sudo" | "time" | "nohup"
            ))
    {
        cmd_idx += 1;
    }
    let Some(&exec_tok) = clean_args.get(cmd_idx) else {
        return Ok(targets);
    };
    let base = extract_basename(exec_tok);
    let args = &clean_args[cmd_idx + 1..];

    let push_path = |raw: &str, out: &mut Vec<PathBuf>| {
        if !raw.is_empty() && !is_null_sink_target(raw) && is_path_candidate(raw) {
            out.extend(collect_candidate_paths(cwd, Path::new(raw)));
        }
    };

    match base {
        "tee" | "mv" | "rm" | "rmdir" | "truncate" | "touch" | "mkdir" | "chmod" | "chown"
        | "ln" => {
            let mut after_double_dash = false;
            for arg in args {
                if !after_double_dash && *arg == "--" {
                    after_double_dash = true;
                    continue;
                }
                let candidate = extract_option_path_operand(arg).unwrap_or(arg);
                if after_double_dash || !candidate.starts_with('-') {
                    push_path(candidate, &mut targets);
                }
            }
        }
        "cp" => {
            let mut positionals = Vec::new();
            let mut after_double_dash = false;
            let mut expect_target_dir = false;
            for arg in args {
                if expect_target_dir {
                    push_path(arg, &mut targets);
                    expect_target_dir = false;
                    continue;
                }
                if !after_double_dash && *arg == "--" {
                    after_double_dash = true;
                    continue;
                }
                if !after_double_dash && (*arg == "-t" || *arg == "--target-directory") {
                    expect_target_dir = true;
                    continue;
                }
                if !after_double_dash && let Some(dir) = arg.strip_prefix("--target-directory=") {
                    push_path(dir, &mut targets);
                    continue;
                }
                if after_double_dash || !arg.starts_with('-') {
                    positionals.push(*arg);
                }
            }
            if let Some(dest) = positionals.last().filter(|_| positionals.len() >= 2) {
                push_path(dest, &mut targets);
            }
        }
        "dd" => {
            for arg in args {
                if let Some(dest) = arg.strip_prefix("of=") {
                    push_path(dest, &mut targets);
                }
            }
        }
        "sed" => {
            let has_in_place = args
                .iter()
                .any(|arg| arg.starts_with("-i") || arg.starts_with("--in-place"));
            if has_in_place {
                for arg in args {
                    if !arg.starts_with('-') {
                        push_path(arg, &mut targets);
                    }
                }
            }
        }
        "find" => {
            let mut mutates_tree = false;
            let mut arg_idx = 0usize;
            while arg_idx < args.len() {
                let arg = args[arg_idx];
                if matches!(arg, "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir") {
                    mutates_tree = true;
                } else if matches!(arg, "-fls" | "-fprint" | "-fprint0" | "-fprintf")
                    && let Some(out_file) = args.get(arg_idx + 1)
                {
                    push_path(out_file, &mut targets);
                    arg_idx += 2;
                    continue;
                }
                arg_idx += 1;
            }
            if mutates_tree {
                for arg in args {
                    if arg.starts_with('-') || matches!(*arg, "!" | "(" | ")") {
                        break;
                    }
                    push_path(arg, &mut targets);
                }
            }
        }
        other if is_inline_interpreter_name(other) => {
            // Fail closed when an unmanaged interpreter references any protected path or managed root (P0-5).
            let joined = args.join(" ");
            let refs_protected = has_protected_text_reference(&joined, cwd, roots)
                || (has_heredoc && has_protected_text_reference(full_command, cwd, roots));
            if refs_protected {
                return Err(GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: format!(
                        "fail-closed: interpreter '{other}' referencing protected harness paths is blocked; use the exactory CLI"
                    ),
                });
            }
        }
        _ => {}
    }

    Ok(targets)
}

fn check_unmanaged_shell_writes(
    cwd: &Path,
    tokens: &[ShellToken],
    registries: &[PathBuf],
    roots: &[PathBuf],
    full_command: &str,
) -> Option<GateDecision> {
    for seg in tokens.split(is_token_separator) {
        if seg.is_empty() {
            continue;
        }
        let targets = match collect_unmanaged_segment_write_targets(cwd, seg, full_command, roots) {
            Ok(t) => t,
            Err(denied) => return Some(denied),
        };
        for abs in targets {
            if let Some(denied) = check_exactory_file_write(&abs) {
                return Some(denied);
            }
            if let Some(denied) = check_protected_file_write(&abs, registries, true) {
                return Some(denied);
            }
            if let Some(denied) = check_output_views_write(&abs) {
                return Some(denied);
            }
        }
    }
    None
}

fn check_roots_guard_status(
    roots: &[PathBuf],
    identities: &BTreeMap<PathBuf, (String, String)>,
) -> Option<GateDecision> {
    for root in roots {
        let req = SearchCommandRequest {
            command: "guard-status",
            target: None,
            spec: json!({}),
            workspace_root: None,
            expected_revision: None,
            request_id: None,
            is_check: false,
        };
        let status = match execute_search_command(root, &req) {
            Ok(val) => val,
            Err(err) => {
                return Some(GateDecision::Deny {
                    rule: GateRule::attack_failure(
                        "controller_error",
                        "managed_root_verification_failed",
                    ),
                    reason: format!(
                        "cannot verify managed search root {}: {err}. {CANNOT_CHECK_GUIDANCE_MSG}",
                        root.display()
                    ),
                });
            }
        };
        if let Some((expected_obj, expected_digest)) = identities.get(root) {
            let actual_obj = status.get("objective_id").and_then(Value::as_str);
            let actual_digest = status.get("contract_digest").and_then(Value::as_str);
            if actual_obj != Some(expected_obj.as_str())
                || actual_digest != Some(expected_digest.as_str())
            {
                return Some(GateDecision::Deny {
                    rule: GateRule::attack_failure(
                        "controller_error",
                        "managed_root_identity_mismatch",
                    ),
                    reason: format!(
                        "managed search root {} identity does not match .exactory/math-search.json. {CANNOT_CHECK_GUIDANCE_MSG}",
                        root.display()
                    ),
                });
            }
        }
    }
    None
}

fn check_shell_touches_managed(
    cwd: &Path,
    command: &str,
    paths: &[PathBuf],
    state: &RegistrySnapshot,
) -> Vec<PathBuf> {
    let mut relevant = Vec::new();
    let norm_cwd = resolve_effective_path(cwd, Path::new("."));
    let (has_relative_harness, has_dir_mutator) =
        split_shell_words(command).map_or((false, false), |tokens| {
            let rel_harness = tokens.iter().any(|tok| {
                tok.contains('/')
                    && !Path::new(tok).is_absolute()
                    && HARNESS_EXECUTABLES.contains(&extract_basename(tok))
            });
            let dir_mut = tokens
                .iter()
                .any(|tok| matches!(extract_basename(tok), "rm" | "mv" | "rmdir"));
            (rel_harness, dir_mut)
        });
    for root in &state.roots {
        let rel_prefix = root
            .strip_prefix(&norm_cwd)
            .ok()
            .filter(|r| !r.as_os_str().is_empty())
            .map(|r| format!("{}/", r.to_string_lossy().replace('\\', "/")));
        let root_str = root.to_string_lossy();
        let touched = has_relative_harness
            || norm_cwd.starts_with(root)
            || paths
                .iter()
                .any(|p| p.starts_with(root) || (has_dir_mutator && root.starts_with(p)))
            || command.contains(root_str.as_ref())
            || rel_prefix
                .as_deref()
                .is_some_and(|prefix| command.contains(prefix));
        if touched {
            relevant.push(root.clone());
        }
    }
    relevant
}

#[must_use]
pub fn is_read_only_fallback_action(action: &ToolAction) -> bool {
    match action {
        ToolAction::ReadFile { .. } | ToolAction::ListDir { .. } | ToolAction::LoadSkill { .. } => {
            true
        }
        ToolAction::Other { name, .. } => READ_ONLY_TOOL_NAMES.contains(&name.as_str()),
        ToolAction::RunCommand { command } => {
            if command.trim().is_empty()
                || command
                    .chars()
                    .any(|c| matches!(c, '\n' | '\r' | '$' | '`' | '(' | ')' | '{' | '}'))
            {
                return false;
            }
            let Ok(tokens) = split_shell_words(command) else {
                return false;
            };
            if tokens.is_empty() || tokens.last().is_some_and(|t| is_separator(t)) {
                return false;
            }
            let mut expect_cmd = true;
            for tok in &tokens {
                if matches!(tok.as_str(), ";" | "&&" | "||" | "|") {
                    if expect_cmd {
                        return false;
                    }
                    expect_cmd = true;
                    continue;
                }
                if tok == "&" || ALL_REDIRECTIONS.contains(&tok.as_str()) {
                    return false;
                }
                if expect_cmd {
                    if is_env_assignment(tok)
                        || tok.contains('/')
                        || !READ_ONLY_FALLBACK_COMMANDS.contains(&tok.as_str())
                    {
                        return false;
                    }
                    expect_cmd = false;
                } else if has_glob_meta(tok) {
                    return false;
                }
            }
            !expect_cmd
        }
        ToolAction::WriteFile { .. }
        | ToolAction::EditFile { .. }
        | ToolAction::DeleteFile { .. } => false,
    }
}

/// Evaluates the PreToolUse attack-files policy gate.
///
/// Security boundary: this gate enforces direct file-tool protection on `.exactory/`, `.search/`,
/// and managed attack records, and applies structured shell/interpreter policy screening.
/// It is a PreToolUse policy boundary, not an OS-level process confinement sandbox; true filesystem
/// confinement of arbitrary child executables requires OS or read-only staging enforcement.
#[must_use]
pub fn evaluate_attack_files_gate(cwd: &Path, action: &ToolAction) -> GateDecision {
    evaluate_attack_files_gate_with_plugin_root(cwd, action, None)
}

#[must_use]
pub fn evaluate_attack_files_gate_with_plugin_root(
    cwd: &Path,
    action: &ToolAction,
    explicit_plugin_root: Option<&Path>,
) -> GateDecision {
    match action {
        ToolAction::ReadFile { path } | ToolAction::ListDir { path } => {
            for abs in collect_candidate_paths(cwd, path) {
                if is_verifier_state_path(&abs) {
                    return GateDecision::Deny {
                        rule: "guard-verifier-state".into(),
                        reason: format!(
                            "direct access targeting exactory verifier key or ledger is blocked ({})",
                            abs.display()
                        ),
                    };
                }
            }
            GateDecision::Allow
        }
        ToolAction::LoadSkill { .. } => GateDecision::Allow,
        ToolAction::WriteFile { path }
        | ToolAction::EditFile { path }
        | ToolAction::DeleteFile { path } => {
            let include_container_dirs = matches!(action, ToolAction::DeleteFile { .. });
            let candidates = collect_candidate_paths(cwd, path);
            let state = match discover_registries_strict(cwd, &candidates) {
                Ok(s) => s,
                Err(err) => {
                    return GateDecision::Deny {
                        rule: GateRule::registry_failure(),
                        reason: format!(
                            "cannot check target path: {err}. {CANNOT_CHECK_GUIDANCE_MSG}"
                        ),
                    };
                }
            };
            for abs in &candidates {
                if let Some(denied) = check_exactory_file_write(abs) {
                    return denied;
                }
                if let Some(denied) =
                    check_protected_file_write(abs, &state.registries, include_container_dirs)
                {
                    return denied;
                }
                if let Some(denied) = check_output_views_write(abs) {
                    return denied;
                }
            }
            let relevant: Vec<PathBuf> = state
                .roots
                .iter()
                .filter(|root| candidates.iter().any(|c| c.starts_with(root)))
                .cloned()
                .collect();
            if let Some(denied) = check_roots_guard_status(&relevant, &state.identities) {
                return denied;
            }
            GateDecision::Allow
        }
        ToolAction::RunCommand { command } => {
            let base_state = match discover_registries_strict(cwd, &[]) {
                Ok(s) => s,
                Err(err) => {
                    if is_read_only_fallback_action(action) {
                        return GateDecision::Allow;
                    }
                    return GateDecision::Deny {
                        rule: GateRule::registry_failure(),
                        reason: format!("cannot check command: {err}. {CANNOT_CHECK_GUIDANCE_MSG}"),
                    };
                }
            };
            if let Some(decision) = evaluate_archive_inspection(cwd, command) {
                return decision;
            }
            let candidates = extract_shell_path_candidates(cwd, command, &base_state.roots);
            let state = match discover_registries_strict(cwd, &candidates) {
                Ok(s) => s,
                Err(err) => {
                    if is_read_only_fallback_action(action) {
                        return GateDecision::Allow;
                    }
                    return GateDecision::Deny {
                        rule: GateRule::registry_failure(),
                        reason: format!("cannot check command: {err}. {CANNOT_CHECK_GUIDANCE_MSG}"),
                    };
                }
            };
            let relevant = check_shell_touches_managed(cwd, command, &candidates, &state);
            let touches_registry = candidates.iter().any(|p| is_math_search_registry_path(p))
                || command.contains("math-search.json")
                || command.contains("math-search.lock");
            if !relevant.is_empty() || touches_registry {
                let trusted_plugin_roots =
                    resolve_trusted_plugin_roots(cwd, &state.roots, explicit_plugin_root);
                match check_managed_shell_command(cwd, command, &state, &trusted_plugin_roots) {
                    Ok(Some(denied)) => return denied,
                    Ok(None) => {}
                    Err(err) => {
                        return GateDecision::Deny {
                            rule: GateRule::parse_failure(),
                            reason: format!(
                                "cannot check command in managed search tree: {err}. {CANNOT_CHECK_GUIDANCE_MSG}"
                            ),
                        };
                    }
                }
                if let Some(denied) = check_roots_guard_status(&relevant, &state.identities) {
                    return denied;
                }
                return GateDecision::Allow;
            }
            let tokens = match split_shell_tokens(command) {
                Ok(parsed) => parsed,
                Err(err) => {
                    if has_protected_text_reference(command, cwd, &state.roots) {
                        return GateDecision::Deny {
                            rule: GateRule::parse_failure(),
                            reason: format!(
                                "fail-closed: cannot parse shell command referencing protected path ({err})"
                            ),
                        };
                    }
                    return GateDecision::Allow;
                }
            };
            if has_unquoted_zsh_glob_qualifier(&tokens) {
                return GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: "zsh glob qualifier execution is blocked".into(),
                };
            }
            check_unmanaged_shell_writes(cwd, &tokens, &state.registries, &state.roots, command)
                .unwrap_or(GateDecision::Allow)
        }
        ToolAction::Other { name, raw_input } => {
            if READ_ONLY_TOOL_NAMES.contains(&name.as_str()) {
                return GateDecision::Allow;
            }
            let state = match discover_registries_strict(cwd, &[]) {
                Ok(s) => s,
                Err(err) => {
                    return GateDecision::Deny {
                        rule: GateRule::registry_failure(),
                        reason: format!(
                            "cannot check tool '{name}': {err}. {CANNOT_CHECK_GUIDANCE_MSG}"
                        ),
                    };
                }
            };
            if has_protected_text_reference(raw_input, cwd, &state.roots) {
                return GateDecision::Deny {
                    rule: "guard-attack-files".into(),
                    reason: format!(
                        "fail-closed: unsupported tool '{name}' references protected harness paths"
                    ),
                };
            }
            let norm_cwd = resolve_effective_path(cwd, Path::new("."));
            for root in &state.roots {
                let root_str = root.to_string_lossy();
                let rel_prefix = root
                    .strip_prefix(&norm_cwd)
                    .ok()
                    .filter(|r| !r.as_os_str().is_empty())
                    .map(|r| format!("{}/", r.to_string_lossy().replace('\\', "/")));
                if norm_cwd.starts_with(root)
                    || raw_input.contains(root_str.as_ref())
                    || rel_prefix
                        .as_deref()
                        .is_some_and(|prefix| raw_input.contains(prefix))
                {
                    return GateDecision::Deny {
                        rule: "guard-attack-files".into(),
                        reason: format!(
                            "fail-closed: unsupported tool '{name}' inside managed search tree"
                        ),
                    };
                }
            }
            GateDecision::Allow
        }
    }
}

#[must_use]
pub fn evaluate_experiment_exec_gate(cwd: &Path, command: &str) -> GateDecision {
    if command.trim().is_empty() || find_ancestor_study_root(cwd).is_none() {
        return GateDecision::Allow;
    }
    check_experiment_rules(cwd, command)
}

#[must_use]
pub fn evaluate_decision_log_gate(cwd: &Path, command: &str) -> GateDecision {
    let scrubbed = remove_safe_data_heredoc_bodies(command);
    let Ok(tokens) = split_shell_words(&scrubbed) else {
        return GateDecision::Allow;
    };
    check_decision_log_command(cwd, &tokens, 0).unwrap_or(GateDecision::Allow)
}

#[must_use]
pub fn evaluate_unit_flow_gate(cwd: &Path, path: &Path) -> GateDecision {
    for abs in collect_candidate_paths(cwd, path) {
        if let Some(denied) = check_unit_flow_write(&abs) {
            return denied;
        }
    }
    GateDecision::Allow
}

#[must_use]
pub fn evaluate_pre_tool_gate(cwd: &Path, action: &ToolAction) -> GateDecision {
    match action {
        ToolAction::ReadFile { path } | ToolAction::ListDir { path } => {
            for abs in collect_candidate_paths(cwd, path) {
                if is_verifier_state_path(&abs) {
                    return GateDecision::Deny {
                        rule: "guard-verifier-state".into(),
                        reason: format!(
                            "direct access targeting exactory verifier key or ledger is blocked ({})",
                            abs.display()
                        ),
                    };
                }
            }
            GateDecision::Allow
        }
        ToolAction::LoadSkill { .. } => GateDecision::Allow,
        ToolAction::WriteFile { path }
        | ToolAction::EditFile { path }
        | ToolAction::DeleteFile { path } => {
            for abs in collect_candidate_paths(cwd, path) {
                if let Some(denied) = check_exactory_file_write(&abs) {
                    return denied;
                }
            }
            let attack_decision = evaluate_attack_files_gate(cwd, action);
            if !matches!(attack_decision, GateDecision::Allow) {
                return attack_decision;
            }
            if !matches!(action, ToolAction::DeleteFile { .. }) {
                return evaluate_unit_flow_gate(cwd, path);
            }
            GateDecision::Allow
        }
        ToolAction::RunCommand { command } => {
            let exp_decision = check_experiment_rules(cwd, command);
            if !matches!(exp_decision, GateDecision::Allow) {
                return exp_decision;
            }
            let log_decision = evaluate_decision_log_gate(cwd, command);
            if !matches!(log_decision, GateDecision::Allow) {
                return log_decision;
            }
            evaluate_attack_files_gate(cwd, action)
        }
        ToolAction::Other { .. } => evaluate_attack_files_gate(cwd, action),
    }
}

#[must_use]
pub fn evaluate_references_edit_hook(cwd: &Path, path: &Path) -> Vec<String> {
    let abs = resolve_effective_path(cwd, path);
    if !abs.to_string_lossy().ends_with(".bib") {
        return Vec::new();
    }
    if find_ancestor_draft_root(&abs).is_none() {
        return Vec::new();
    }
    let Ok(bytes) = read_regular_file(&abs) else {
        return Vec::new();
    };
    let raw = String::from_utf8_lossy(&bytes);
    let filename = abs
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("references.bib");
    inspect_bibtex_advisories(&raw, filename)
}

#[must_use]
pub fn evaluate_paper_authorship_hook(cwd: &Path, path: &Path, is_write_create: bool) -> bool {
    if !is_write_create {
        return false;
    }
    let abs = resolve_effective_path(cwd, path);
    let Some(draft_root) = find_ancestor_draft_root(&abs) else {
        return false;
    };
    let is_tex = abs
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tex"));
    if !is_tex || !abs.starts_with(draft_root.join("draft")) {
        return false;
    }
    let auth_path = draft_root.join(".exactory").join("authorship.json");
    if let Ok(existing) = read_regular_file(&auth_path)
        && serde_json::from_slice::<Value>(&existing)
            .ok()
            .and_then(|v| v.get("written_by_exactory").and_then(Value::as_bool))
            == Some(true)
    {
        #[cfg(unix)]
        if let Ok(meta) = fs::metadata(&auth_path)
            && meta.permissions().mode() & 0o222 != 0
        {
            let _ = write_atomic_bytes(&auth_path, &existing, false);
        }
        return false;
    }
    write_atomic_bytes(
        &auth_path,
        b"{\n  \"written_by_exactory\": true\n}\n",
        false,
    )
    .is_ok()
}

#[must_use]
pub fn evaluate_post_tool_hooks(cwd: &Path, action: &ToolAction) -> PostToolOutcome {
    let (path, is_write_create) = match action {
        ToolAction::WriteFile { path } => (path, true),
        ToolAction::EditFile { path } => (path, false),
        _ => return PostToolOutcome::default(),
    };
    PostToolOutcome {
        advisories: evaluate_references_edit_hook(cwd, path),
        recorded_authorship: evaluate_paper_authorship_hook(cwd, path, is_write_create),
    }
}

fn contains_persistent_source_locator(raw: &str) -> bool {
    for token in raw.split(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                '{' | '}' | '(' | ')' | '[' | ']' | ',' | ';' | '"' | '\''
            )
    }) {
        let cleaned = token.trim_end_matches('.');
        if cleaned.is_empty() {
            continue;
        }
        if let Some((spec, bare_id)) = parse_prefixed_scholarly_work_id(cleaned)
            && spec.is_persistent_locator
            && !matches!(spec.source_id, "arxiv" | "doi" | "crossref" | "datacite")
            && is_valid_persistent_bare_id(bare_id)
        {
            return true;
        }
        if parse_persistent_source_abs_url(cleaned, false)
            .is_some_and(|(spec, _)| spec.source_id != "arxiv")
        {
            return true;
        }
    }
    false
}

fn has_persistent_bibtex_locator(entry: &BibEntry) -> bool {
    let eprint = entry
        .fields
        .get("eprint")
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    let archive_source = entry
        .fields
        .get("archiveprefix")
        .map(String::as_str)
        .and_then(find_scholarly_source);
    let has_valid_eprint = if eprint.is_empty() {
        false
    } else {
        match archive_source {
            Some(spec) if spec.source_id == "hexagon" => {
                is_valid_persistent_bare_id(&extract_entry_hexagon_id(entry))
            }
            Some(spec) if spec.source_id == "arxiv" => !extract_entry_arxiv_id(entry).is_empty(),
            Some(spec) if spec.is_persistent_locator => is_valid_persistent_bare_id(eprint),
            _ => find_scholarly_source_by_prefix(eprint).is_none(),
        }
    };
    if has_valid_eprint
        || !extract_entry_doi(entry).is_empty()
        || !extract_entry_arxiv_id(entry).is_empty()
    {
        return true;
    }
    BIBTEX_LOCATOR_FIELDS
        .iter()
        .filter_map(|field| entry.fields.get(*field).map(String::as_str))
        .any(contains_persistent_source_locator)
}

fn inspect_bibtex_advisories(raw: &str, filename: &str) -> Vec<String> {
    let entries = parse_bibtex(raw);
    if !raw.trim().is_empty() && entries.is_empty() {
        return vec![format!(
            "{filename} is non-empty but contains zero parseable BibTeX entries"
        )];
    }

    let mut key_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut missing_id_findings = Vec::new();
    for entry in &entries {
        if !entry.key.is_empty() {
            *key_counts.entry(entry.key.as_str()).or_insert(0) += 1;
        }
        if !has_persistent_bibtex_locator(entry) {
            let label = if entry.key.is_empty() {
                "(no key)"
            } else {
                entry.key.as_str()
            };
            missing_id_findings.push(format!(
                "entry '{label}' lacks DOI, eprint, or persistent repository identifier"
            ));
        }
    }

    let mut findings: Vec<String> = key_counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(key, count)| format!("duplicate BibTeX key '{key}' ({count} entries)"))
        .collect();
    findings.extend(missing_id_findings);

    if findings.len() > MAX_VERBATIM_BIB_ADVISORIES_COUNT {
        let extra = findings.len() - TRUNCATED_BIB_ADVISORIES_COUNT;
        findings.truncate(TRUNCATED_BIB_ADVISORIES_COUNT);
        findings.push(format!("and {extra} more"));
    }
    findings
}

#[must_use]
pub fn evaluate_autopilot_stop(
    cwd: &Path,
    max_advances: i64,
    is_stop_hook_active: bool,
    is_assigned_session: bool,
) -> StopDecision {
    if is_assigned_session {
        return StopDecision::Allow;
    }
    let Some(study_root) = find_ancestor_study_root(cwd) else {
        return StopDecision::Allow;
    };
    let counter_path = study_root.join(".exactory").join("autopilot_count");
    let reset_counter = || {
        if counter_path.exists() {
            let _ = write_atomic_bytes(&counter_path, b"0", false);
        }
    };

    let Ok(bytes) = read_regular_file(&study_root.join(".exactory/study.json")) else {
        reset_counter();
        return StopDecision::Allow;
    };
    let Ok(state) = serde_json::from_slice::<Value>(&bytes) else {
        reset_counter();
        return StopDecision::Allow;
    };
    let is_autopilot = state.get("autopilot").is_some_and(is_json_truthy);
    let is_complete = state.get("stage").and_then(Value::as_str) == Some("complete");
    let is_waiting = state.get("waiting").is_some_and(is_json_truthy);
    if !is_autopilot || is_complete || is_waiting {
        reset_counter();
        return StopDecision::Allow;
    }

    let slug = state
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let stage = state
        .get("stage")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let status = state
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");

    let mut current = read_regular_file(&counter_path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);

    if current == PAUSED_AUTOPILOT_COUNT {
        if is_stop_hook_active {
            return StopDecision::Allow;
        }
        current = 0;
    }

    if current >= max_advances {
        if write_atomic_bytes(&counter_path, b"-1", false).is_err() {
            return StopDecision::Allow;
        }
        return StopDecision::Block {
            reason: format!(
                "[ai-science] Reached the {max_advances}-advance safety cap for study '{slug}'. Pausing. Summarize progress for the user and ask whether to continue; they can raise EXACTORY_AUTOPILOT_MAX."
            ),
        };
    }

    let next = current + 1;
    if write_atomic_bytes(&counter_path, next.to_string().as_bytes(), false).is_err() {
        return StopDecision::Allow;
    }
    StopDecision::Block {
        reason: format!(
            "[ai-science advance {next}/{max_advances}] Study '{slug}' is at stage '{stage}' (status={status}): continue the Exactory AI Science loop. Park with `exactory lab state set --waiting <reason>` when input is needed, and set stage to 'complete' when done."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_bibtex_advisories_recognizes_hexagon_persistent_locators() {
        let raw = concat!(
            "@misc{hex_eprint, title={Hexagon A}, archivePrefix={Hexagon}, eprint={2612.01095v1}}\n",
            "@misc{hex_prefix, title={Hexagon B}, note={Available at hexagon:2612.01096v1.}}\n",
            "@misc{hex_url, title={Hexagon C}, url={https://hexagonmath.org/abs/2612.01097v1}}\n",
            "@misc{hex_root_url, title={Hexagon Root}, url={https://hexagonmath.org/2612.01098v1}}\n",
            "@misc{hex_empty_prefix, title={Hexagon D}, archivePrefix={Hexagon}}\n",
            "@misc{hex_empty_eprint, title={Hexagon E}, archivePrefix={Hexagon}, eprint={hexagon:}}\n",
            "@misc{bad_arxiv_url, title={Bad arXiv}, url={https://arxiv.org/abs/not-an-id}}\n",
            "@misc{web_only, title={Web Note}, url={https://example.org/note}}\n",
        );
        let advisories = inspect_bibtex_advisories(raw, "references.bib");
        assert_eq!(advisories.len(), 4, "advisories={advisories:?}");
        assert!(advisories[0].contains("hex_empty_prefix"));
        assert!(!advisories[0].to_ascii_lowercase().contains("arxiv"));
        assert!(advisories[1].contains("hex_empty_eprint"));
        assert!(advisories[2].contains("bad_arxiv_url"));
        assert!(advisories[3].contains("web_only"));
    }
}
