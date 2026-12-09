use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::check::{extract_entry_arxiv_id, extract_entry_doi, parse_bibtex};
use crate::fs_atomic::{compute_sha256_hex, read_regular_file, write_atomic_bytes};

const PAUSED_AUTOPILOT_COUNT: i64 = -1;
const MAX_BIB_ADVISORIES_COUNT: usize = 3;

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
    Deny { rule: String, reason: String },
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
        r"(?i)/etc/shadow|/etc/sudoers|~/\.ssh/|/\.ssh/id_|~/\.aws/credentials|\.aws/credentials",
        "credential or secret file access",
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

fn get_deny_regexes() -> &'static Vec<(Result<Regex, String>, &'static str)> {
    static COMPILED: OnceLock<Vec<(Result<Regex, String>, &'static str)>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        DENY_COMMAND_PATTERNS
            .iter()
            .map(|(pat, reason)| (Regex::new(pat).map_err(|e| e.to_string()), *reason))
            .collect()
    })
}

fn normalize_lexical_path(cwd: &Path, target: &Path) -> PathBuf {
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        cwd.join(target)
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

fn find_ancestor_study_root(start: &Path) -> Option<PathBuf> {
    start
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

fn find_ancestor_attack_workspace(target: &Path) -> Option<PathBuf> {
    let start = if target.is_dir() {
        target
    } else {
        target.parent()?
    };
    for anc in start.ancestors() {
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

fn find_managed_search_root(start: &Path) -> Option<PathBuf> {
    for anc in start.ancestors() {
        if anc.join(".search").join("tree.json").exists() {
            return Some(anc.to_path_buf());
        }
    }
    None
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

fn is_protected_attack_relpath(rel_posix: &str) -> bool {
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
    if parts.len() == 3
        && parts[0] == "deterministic"
        && !parts[1].is_empty()
        && matches!(
            parts[2],
            "result.json" | "inspection.log" | "axioms-check.lean"
        )
    {
        return true;
    }
    if parts.len() == 3
        && parts[0] == "units"
        && !parts[1].is_empty()
        && parts[1].chars().all(|c| c.is_ascii_digit())
        && parts[2] == "check-unit.json"
    {
        return true;
    }
    false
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
    let text = abs_path.to_string_lossy().replace('\\', "/");
    text.ends_with("/.exactory/math-search.json") || text.ends_with("/.exactory/math-search.lock")
}

fn check_protected_file_write(abs_path: &Path) -> Option<GateDecision> {
    if is_math_search_registry_path(abs_path) {
        return Some(GateDecision::Deny {
            rule: "guard-attack-files".into(),
            reason: format!(
                "protected math-search registry path: {}",
                abs_path.display()
            ),
        });
    }
    if let Some(tree_root) = find_managed_search_root(abs_path)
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
    if let Some(attack_ws) = find_ancestor_attack_workspace(abs_path)
        && let Ok(rel) = abs_path.strip_prefix(&attack_ws)
    {
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        if is_protected_attack_relpath(&rel_posix) {
            return Some(GateDecision::Deny {
                rule: "guard-attack-files".into(),
                reason: format!("protected native attack record: {rel_posix}"),
            });
        }
    }
    None
}

fn check_unit_flow_write(abs_path: &Path) -> Option<GateDecision> {
    let attack_ws = find_ancestor_attack_workspace(abs_path)?;
    let rel = abs_path.strip_prefix(&attack_ws).ok()?;
    let rel_posix = rel.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = rel_posix.split('/').collect();
    if parts.len() != 3
        || parts[0] != "units"
        || parts[1].is_empty()
        || !parts[1].chars().all(|c| c.is_ascii_digit())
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
    if filename == "draft.md" || filename == "evaluation.md" {
        let unit_dir = attack_ws.join("units").join(parts[1]);
        let check_path = unit_dir.join("check-unit.json");
        let unit_path = unit_dir.join("unit.json");
        let Ok(check_bytes) = read_regular_file(&check_path) else {
            return Some(GateDecision::Deny {
                rule: "enforce-unit-flow".into(),
                reason: format!(
                    "missing units/{}/check-unit.json; run check-unit before writing {filename}",
                    parts[1]
                ),
            });
        };
        let Ok(unit_bytes) = read_regular_file(&unit_path) else {
            return Some(GateDecision::Deny {
                rule: "enforce-unit-flow".into(),
                reason: format!("missing units/{}/unit.json", parts[1]),
            });
        };
        let expected = compute_sha256_hex(&unit_bytes);
        let recorded = serde_json::from_slice::<Value>(&check_bytes)
            .ok()
            .and_then(|v| {
                v.get("unit_sha256")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        if recorded.as_deref() != Some(expected.as_str()) {
            return Some(GateDecision::Deny {
                rule: "enforce-unit-flow".into(),
                reason: format!(
                    "units/{}/check-unit.json unit_sha256 does not match current unit.json",
                    parts[1]
                ),
            });
        }
    }
    None
}

fn check_exactory_file_write(abs_path: &Path) -> Option<GateDecision> {
    let text = abs_path.to_string_lossy().replace('\\', "/");
    if text.contains("/.exactory/") {
        return Some(GateDecision::Deny {
            rule: "guard-workspace-state".into(),
            reason: format!(
                "direct writes inside .exactory/ are blocked; use exactory CLI commands instead ({})",
                abs_path.display()
            ),
        });
    }
    None
}

fn remove_safe_data_heredoc_bodies(command: &str) -> String {
    if command.contains("((") || command.contains("${") || command.contains("$[") {
        return command.to_string();
    }
    static HEREDOC_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    let Ok(re) = HEREDOC_RE
        .get_or_init(|| {
            Regex::new(r#"<<(-?)\s*(?:'([\w-]+)'|"([\w-]+)"|\\([\w-]+)|([\w-]+))"#)
                .map_err(|e| e.to_string())
        })
        .as_ref()
    else {
        return command.to_string();
    };
    static EXEC_BODY_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    let Ok(exec_re) = EXEC_BODY_RE
        .get_or_init(|| {
            Regex::new(
                r"(?i)\b(?:sh|ash|bash|rbash|dash|zsh|ksh|mksh|csh|tcsh|fish|ssh|eval|source|trap|xargs|make|at|batch)\b|\$SHELL|\$BASH|\$0|`|\$\(|<\(|>\(|=\(",
            )
            .map_err(|e| e.to_string())
        })
        .as_ref()
    else {
        return command.to_string();
    };

    let lines: Vec<&str> = command.split('\n').collect();
    let mut header_lines = Vec::new();
    let mut idx = 0;

    while idx < lines.len() {
        let line = lines[idx];
        let specs: Vec<(bool, bool, String)> = re
            .captures_iter(line)
            .filter_map(|cap| {
                let strip_tabs = cap.get(1).is_some_and(|m| m.as_str() == "-");
                if let Some(m) = cap.get(2).or_else(|| cap.get(3)).or_else(|| cap.get(4)) {
                    Some((strip_tabs, true, m.as_str().to_string()))
                } else {
                    cap.get(5)
                        .map(|m| (strip_tabs, false, m.as_str().to_string()))
                }
            })
            .collect();
        header_lines.push(line);
        idx += 1;

        for (strip_tabs, is_quoted, delim) in specs {
            let mut found = false;
            while idx < lines.len() {
                let body_line = lines[idx];
                idx += 1;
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
    }

    let joined_headers = header_lines.join("\n");
    if exec_re.is_match(&joined_headers) {
        return command.to_string();
    }
    joined_headers
}

fn split_shell_words(input: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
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
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '\\' => {
                let next = chars.next().ok_or("trailing backslash in shell command")?;
                current.push(next);
                in_word = true;
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            '|' | ';' | '&' | '>' | '<' => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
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
                    )
                {
                    op.push(next);
                    chars.next();
                    if (op == "&>" || op == ">&") && chars.peek() == Some(&'>') {
                        op.push('>');
                        chars.next();
                    }
                }
                words.push(op);
            }
            other => {
                current.push(other);
                in_word = true;
            }
        }
    }

    if in_single || in_double {
        return Err("unclosed quote in shell command".into());
    }
    if in_word {
        words.push(current);
    }
    Ok(words)
}

fn has_workspace_state_shell_write(tokens: &[String]) -> bool {
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let is_redir = matches!(
            tok,
            ">" | ">>" | "&>" | ">&" | "&>>" | ">>&" | ">|" | ">!" | "<>"
        );
        if is_redir {
            if let Some(target) = tokens.get(i + 1)
                && target.to_ascii_lowercase().contains(".exactory/")
            {
                return true;
            }
            i += 2;
            continue;
        }
        if tok == "tee" {
            let mut j = i + 1;
            while j < tokens.len() {
                let arg = tokens[j].as_str();
                if matches!(arg, "|" | "||" | "&&" | ";" | "&") {
                    break;
                }
                if !arg.starts_with('-') && arg.to_ascii_lowercase().contains(".exactory/") {
                    return true;
                }
                j += 1;
            }
        }
        i += 1;
    }
    false
}

fn check_decision_log_command(cwd: &Path, tokens: &[String]) -> Option<GateDecision> {
    let is_lab_state_set = tokens
        .windows(3)
        .any(|w| w[0].ends_with("exactory-lab") && w[1] == "state" && w[2] == "set")
        || tokens.windows(4).any(|w| {
            w[0].ends_with("exactory") && w[1] == "lab" && w[2] == "state" && w[3] == "set"
        });
    if !is_lab_state_set {
        return None;
    }

    let mut target_status: Option<&str> = None;
    let mut target_stage: Option<&str> = None;
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some(val) = tok.strip_prefix("--status=") {
            target_status = Some(val);
        } else if tok == "--status"
            && let Some(val) = tokens.get(idx + 1)
        {
            target_status = Some(val.as_str());
        } else if let Some(val) = tok.strip_prefix("--stage=") {
            target_stage = Some(val);
        } else if tok == "--stage"
            && let Some(val) = tokens.get(idx + 1)
        {
            target_stage = Some(val.as_str());
        }
    }

    if target_status != Some("done") && target_stage != Some("complete") {
        return None;
    }

    let study_root = find_ancestor_study_root(cwd)?;
    let stage_to_check = match target_stage {
        Some(s) if s != "complete" => s.to_string(),
        _ => {
            let bytes = read_regular_file(&study_root.join(".exactory/study.json")).ok()?;
            let val: Value = serde_json::from_slice(&bytes).ok()?;
            val.get("stage")?.as_str()?.to_string()
        }
    };

    let log_path = study_root.join(".exactory/decisions.jsonl");
    let count = fs::read_to_string(&log_path).ok().map_or(0, |raw| {
        raw.lines()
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

fn check_shell_command_gate(cwd: &Path, command: &str) -> GateDecision {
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

    if has_workspace_state_shell_write(&tokens) {
        return GateDecision::Deny {
            rule: "guard-experiment-exec".into(),
            reason: "[guard-experiment-exec] Blocked: shell write targeting .exactory/".into(),
        };
    }

    if let Some(denied) = check_decision_log_command(cwd, &tokens) {
        return denied;
    }

    let has_write_op = tokens.iter().any(|tok| {
        matches!(
            tok.as_str(),
            ">" | ">>"
                | ">|"
                | ">!"
                | "&>"
                | ">&"
                | "&>>"
                | ">>&"
                | "<>"
                | "tee"
                | "cp"
                | "mv"
                | "rm"
                | "truncate"
                | "dd"
        )
    }) || (tokens.iter().any(|t| t == "sed")
        && tokens.iter().any(|t| t.starts_with("-i")));

    if has_write_op {
        for tok in &tokens {
            if tok.starts_with('-') || matches!(tok.as_str(), "|" | "||" | "&&" | ";" | "&") {
                continue;
            }
            let candidate_str = tok.strip_prefix("of=").unwrap_or(tok);
            let abs = normalize_lexical_path(cwd, Path::new(candidate_str));
            if let Some(denied) = check_protected_file_write(&abs) {
                return denied;
            }
            if let Some(denied) = check_output_views_write(&abs) {
                return denied;
            }
        }
    }

    GateDecision::Allow
}

#[must_use]
pub fn evaluate_pre_tool_gate(cwd: &Path, action: &ToolAction) -> GateDecision {
    match action {
        ToolAction::ReadFile { .. } | ToolAction::ListDir { .. } | ToolAction::LoadSkill { .. } => {
            GateDecision::Allow
        }
        ToolAction::WriteFile { path }
        | ToolAction::EditFile { path }
        | ToolAction::DeleteFile { path } => {
            let abs = normalize_lexical_path(cwd, path);
            if let Some(denied) = check_exactory_file_write(&abs) {
                return denied;
            }
            if let Some(denied) = check_protected_file_write(&abs) {
                return denied;
            }
            if let Some(denied) = check_output_views_write(&abs) {
                return denied;
            }
            if !matches!(action, ToolAction::DeleteFile { .. })
                && let Some(denied) = check_unit_flow_write(&abs)
            {
                return denied;
            }
            GateDecision::Allow
        }
        ToolAction::RunCommand { command } => check_shell_command_gate(cwd, command),
        ToolAction::Other { name, raw_input } => {
            if let Some(tree_root) = find_managed_search_root(cwd) {
                let root_str = tree_root.to_string_lossy();
                if cwd.starts_with(&tree_root) || raw_input.contains(root_str.as_ref()) {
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
pub fn evaluate_post_tool_hooks(cwd: &Path, action: &ToolAction) -> PostToolOutcome {
    let mut outcome = PostToolOutcome::default();
    let (path, is_write_create) = match action {
        ToolAction::WriteFile { path } => (path, true),
        ToolAction::EditFile { path } => (path, false),
        _ => return outcome,
    };
    let abs = normalize_lexical_path(cwd, path);
    let Some(draft_root) = find_ancestor_draft_root(&abs) else {
        return outcome;
    };

    let ext = abs
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    if ext.as_deref() == Some("bib")
        && let Ok(bytes) = read_regular_file(&abs)
        && let Ok(raw) = String::from_utf8(bytes)
    {
        outcome.advisories = inspect_bibtex_advisories(&raw);
    }

    if is_write_create && ext.as_deref() == Some("tex") && abs.starts_with(draft_root.join("draft"))
    {
        let auth_path = draft_root.join(".exactory").join("authorship.json");
        if write_atomic_bytes(&auth_path, b"{\"written_by_exactory\": true}\n", false).is_ok() {
            outcome.recorded_authorship = true;
        }
    }

    outcome
}

fn inspect_bibtex_advisories(raw: &str) -> Vec<String> {
    let mut findings = Vec::new();
    let entries = parse_bibtex(raw);
    if !raw.trim().is_empty() && entries.is_empty() {
        findings
            .push("references.bib is non-empty but contains zero parseable BibTeX entries".into());
        return findings;
    }

    let mut seen = HashSet::new();
    for entry in &entries {
        if !entry.key.is_empty() && !seen.insert(entry.key.clone()) {
            findings.push(format!("duplicate BibTeX key '{}'", entry.key));
        }
        let doi = extract_entry_doi(entry);
        let arxiv = extract_entry_arxiv_id(entry);
        let has_eprint = entry
            .fields
            .get("eprint")
            .is_some_and(|v| !v.trim().is_empty());
        if doi.is_empty() && arxiv.is_empty() && !has_eprint {
            findings.push(format!(
                "entry '{}' lacks DOI, eprint, or arXiv identifier",
                entry.key
            ));
        }
    }

    if findings.len() > MAX_BIB_ADVISORIES_COUNT {
        let extra = findings.len() - MAX_BIB_ADVISORIES_COUNT;
        findings.truncate(MAX_BIB_ADVISORIES_COUNT);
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
    let is_autopilot = state.get("autopilot").and_then(Value::as_bool) == Some(true);
    let is_complete = state.get("stage").and_then(Value::as_str) == Some("complete");
    let is_waiting = state.get("waiting").is_some_and(|v| match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        _ => true,
    });
    if !is_autopilot || is_complete || is_waiting {
        reset_counter();
        return StopDecision::Allow;
    }

    let current = read_regular_file(&counter_path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);

    if current == PAUSED_AUTOPILOT_COUNT {
        if is_stop_hook_active {
            return StopDecision::Allow;
        }
        let _ = write_atomic_bytes(&counter_path, b"0", false);
        return StopDecision::Block {
            reason: format!("[ai-science advance 1/{max_advances}] Continue study execution."),
        };
    }

    if current >= max_advances {
        let _ = write_atomic_bytes(&counter_path, b"-1", false);
        return StopDecision::Block {
            reason: format!(
                "[ai-science] Reached the {max_advances}-advance safety cap. Summarize current progress once and stop."
            ),
        };
    }

    let next = current + 1;
    let _ = write_atomic_bytes(&counter_path, next.to_string().as_bytes(), false);
    StopDecision::Block {
        reason: format!("[ai-science advance {next}/{max_advances}] Continue study execution."),
    }
}
