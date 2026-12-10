use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use exactory_core::assets::find_embedded_skill;
use exactory_core::fs_atomic::{read_regular_file, write_atomic_bytes};
use exactory_core::gates::{
    GateDecision, ToolAction, evaluate_post_tool_hooks, evaluate_pre_tool_gate,
};
use exactory_core::settings::ApprovalMode;
use serde_json::json;
use tokio::process::Command;

use crate::provider::{ToolCall, ToolSpec};

const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 60;
const MAX_COMMAND_TIMEOUT_SECS: u64 = 300;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct ToolExecutionResult {
    pub output: String,
    pub is_error: bool,
    pub denied_by_gate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalReply {
    AllowOnce,
    AllowSessionAuto,
    Deny,
}

pub type ApprovalCallback = Arc<dyn Fn(&ToolCall) -> ApprovalReply + Send + Sync>;

#[must_use]
pub fn is_mutating_tool(name: &str) -> bool {
    matches!(name, "write_file" | "edit_file" | "run_command")
}

#[derive(Clone)]
pub struct WorkspaceToolbox {
    pub cwd: PathBuf,
    pub max_output_bytes: usize,
    pub approval_mode: ApprovalMode,
    approver: Option<ApprovalCallback>,
}

impl WorkspaceToolbox {
    #[must_use]
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            approval_mode: ApprovalMode::Auto,
            approver: None,
        }
    }

    #[must_use]
    pub fn with_approval_mode(mut self, mode: ApprovalMode) -> Self {
        self.approval_mode = mode;
        self
    }

    #[must_use]
    pub fn with_approver(mut self, approver: ApprovalCallback) -> Self {
        self.approver = Some(approver);
        self
    }

    #[must_use]
    pub fn list_tool_specs(&self) -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "read_file".into(),
                description: "Read a UTF-8 file relative to the workspace directory.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "start_line": {"type": "integer"},
                        "end_line": {"type": "integer"}
                    },
                    "required": ["path"]
                }),
            },
            ToolSpec {
                name: "write_file".into(),
                description: "Create or overwrite a file atomically, subject to fail-closed Exactory gates.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"}
                    },
                    "required": ["path", "content"]
                }),
            },
            ToolSpec {
                name: "edit_file".into(),
                description: "Replace exact text inside an existing file, subject to fail-closed Exactory gates.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "target": {"type": "string"},
                        "replacement": {"type": "string"}
                    },
                    "required": ["path", "target", "replacement"]
                }),
            },
            ToolSpec {
                name: "list_dir".into(),
                description: "List files and directories under a path.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"}
                    },
                    "required": ["path"]
                }),
            },
            ToolSpec {
                name: "run_command".into(),
                description: "Run a shell command in the workspace after passing Exactory fail-closed gates.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "command": {"type": "string"},
                        "timeout_secs": {"type": "integer"}
                    },
                    "required": ["command"]
                }),
            },
            ToolSpec {
                name: "load_skill".into(),
                description: "Load the complete embedded Exactory skill instructions by name.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"}
                    },
                    "required": ["name"]
                }),
            },
        ]
    }

    pub async fn execute_tool(&mut self, call: &ToolCall) -> ToolExecutionResult {
        let action = build_tool_action(call);
        if let GateDecision::Deny { rule, reason } = evaluate_pre_tool_gate(&self.cwd, &action) {
            return ToolExecutionResult {
                output: format!("[gate denied: {rule}] {reason}"),
                is_error: true,
                denied_by_gate: true,
            };
        }

        if is_mutating_tool(&call.name) {
            match self.approval_mode {
                ApprovalMode::ReadOnly => {
                    return ToolExecutionResult {
                        output: format!(
                            "[approval denied: read-only mode] '{}' cannot edit files or run shell commands. Switch to /mode ask or /mode auto (or pass --approval auto).",
                            call.name
                        ),
                        is_error: true,
                        denied_by_gate: false,
                    };
                }
                ApprovalMode::Ask => match self.approver.as_ref().map(|cb| cb(call)) {
                    Some(ApprovalReply::AllowOnce) => {}
                    Some(ApprovalReply::AllowSessionAuto) => {
                        self.approval_mode = ApprovalMode::Auto;
                    }
                    Some(ApprovalReply::Deny) => {
                        return ToolExecutionResult {
                            output: format!("[approval denied by user] skipped '{}'.", call.name),
                            is_error: true,
                            denied_by_gate: false,
                        };
                    }
                    None => {
                        return ToolExecutionResult {
                            output: format!(
                                "[approval required] '{}' requires interactive approval or --approval auto.",
                                call.name
                            ),
                            is_error: true,
                            denied_by_gate: false,
                        };
                    }
                },
                ApprovalMode::Auto => {}
            }
        }

        let mut result = match call.name.as_str() {
            "read_file" => self.execute_read_file(call),
            "write_file" => self.execute_write_file(call),
            "edit_file" => self.execute_edit_file(call),
            "list_dir" => self.execute_list_dir(call),
            "run_command" => self.execute_run_command(call).await,
            "load_skill" => execute_load_skill(call),
            other => ToolExecutionResult {
                output: format!("unknown tool '{other}'"),
                is_error: true,
                denied_by_gate: false,
            },
        };

        if !result.is_error {
            let post = evaluate_post_tool_hooks(&self.cwd, &action);
            for adv in post.advisories {
                result.output.push_str(&format!("\n[advisory] {adv}"));
            }
            if post.recorded_authorship {
                result
                    .output
                    .push_str("\n[authorship] recorded .exactory/authorship.json");
            }
        }
        result.output = truncate_bytes(&result.output, self.max_output_bytes);
        result
    }

    fn resolve_path(&self, raw: &str) -> PathBuf {
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.cwd.join(p)
        }
    }

    fn execute_read_file(&self, call: &ToolCall) -> ToolExecutionResult {
        let Some(path_str) = call.arguments.get("path").and_then(|v| v.as_str()) else {
            return error_result("missing required string field 'path'");
        };
        let target = self.resolve_path(path_str);
        let bytes = match read_regular_file(&target) {
            Ok(b) => b,
            Err(e) => return error_result(&format!("failed to read '{path_str}': {e}")),
        };
        let text = String::from_utf8_lossy(&bytes);
        let start = call
            .arguments
            .get("start_line")
            .and_then(|v| v.as_u64())
            .map(|n| n.saturating_sub(1) as usize)
            .unwrap_or(0);
        let end = call
            .arguments
            .get("end_line")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let lines: Vec<&str> = text.lines().collect();
        let slice_end = end.unwrap_or(lines.len()).min(lines.len());
        let slice_start = start.min(slice_end);
        let body = lines[slice_start..slice_end]
            .iter()
            .enumerate()
            .map(|(idx, line)| format!("{}: {line}", slice_start + idx + 1))
            .collect::<Vec<_>>()
            .join("\n");
        ToolExecutionResult {
            output: body,
            is_error: false,
            denied_by_gate: false,
        }
    }

    fn execute_write_file(&self, call: &ToolCall) -> ToolExecutionResult {
        let (Some(path_str), Some(content)) = (
            call.arguments.get("path").and_then(|v| v.as_str()),
            call.arguments.get("content").and_then(|v| v.as_str()),
        ) else {
            return error_result("missing required string fields 'path' and 'content'");
        };
        let target = self.resolve_path(path_str);
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = fs::create_dir_all(parent)
        {
            return error_result(&format!("failed creating parent dir: {e}"));
        }
        match write_atomic_bytes(&target, content.as_bytes(), true) {
            Ok(()) => ToolExecutionResult {
                output: format!("wrote {} bytes to {path_str}", content.len()),
                is_error: false,
                denied_by_gate: false,
            },
            Err(e) => error_result(&format!("failed to write '{path_str}': {e}")),
        }
    }

    fn execute_edit_file(&self, call: &ToolCall) -> ToolExecutionResult {
        let (Some(path_str), Some(target_str), Some(replacement)) = (
            call.arguments.get("path").and_then(|v| v.as_str()),
            call.arguments.get("target").and_then(|v| v.as_str()),
            call.arguments.get("replacement").and_then(|v| v.as_str()),
        ) else {
            return error_result("missing required fields 'path', 'target', and 'replacement'");
        };
        let target = self.resolve_path(path_str);
        let bytes = match read_regular_file(&target) {
            Ok(b) => b,
            Err(e) => return error_result(&format!("failed reading '{path_str}': {e}")),
        };
        let current = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => return error_result(&format!("'{path_str}' is not valid UTF-8: {e}")),
        };
        let count = current.matches(target_str).count();
        if count == 0 {
            return error_result("target string was not found in file");
        }
        let updated = current.replace(target_str, replacement);
        match write_atomic_bytes(&target, updated.as_bytes(), true) {
            Ok(()) => ToolExecutionResult {
                output: format!("replaced {count} occurrence(s) in {path_str}"),
                is_error: false,
                denied_by_gate: false,
            },
            Err(e) => error_result(&format!("failed saving '{path_str}': {e}")),
        }
    }

    fn execute_list_dir(&self, call: &ToolCall) -> ToolExecutionResult {
        let path_str = call
            .arguments
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(".");
        let target = self.resolve_path(path_str);
        let entries = match fs::read_dir(&target) {
            Ok(e) => e,
            Err(e) => return error_result(&format!("cannot list '{path_str}': {e}")),
        };
        let mut lines = Vec::new();
        for entry in entries.flatten() {
            let kind = if entry.path().is_dir() { "dir" } else { "file" };
            lines.push(format!("[{kind}] {}", entry.file_name().to_string_lossy()));
        }
        lines.sort();
        ToolExecutionResult {
            output: lines.join("\n"),
            is_error: false,
            denied_by_gate: false,
        }
    }

    async fn execute_run_command(&self, call: &ToolCall) -> ToolExecutionResult {
        let Some(command) = call.arguments.get("command").and_then(|v| v.as_str()) else {
            return error_result("missing required string field 'command'");
        };
        let timeout_secs = call
            .arguments
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_COMMAND_TIMEOUT_SECS)
            .clamp(1, MAX_COMMAND_TIMEOUT_SECS);

        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command).current_dir(&self.cwd);

        let res = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await;
        match res {
            Ok(Ok(out)) => {
                let code = out.status.code().unwrap_or(-1);
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                let combined = if stderr.trim().is_empty() {
                    format!("exit_code={code}\n{stdout}")
                } else {
                    format!("exit_code={code}\nstdout:\n{stdout}\nstderr:\n{stderr}")
                };
                ToolExecutionResult {
                    output: combined,
                    is_error: !out.status.success(),
                    denied_by_gate: false,
                }
            }
            Ok(Err(e)) => error_result(&format!("command execution error: {e}")),
            Err(_) => error_result(&format!("command timed out after {timeout_secs}s")),
        }
    }
}

fn execute_load_skill(call: &ToolCall) -> ToolExecutionResult {
    let Some(name) = call.arguments.get("name").and_then(|v| v.as_str()) else {
        return error_result("missing required string field 'name'");
    };
    match find_embedded_skill(name) {
        Some(skill) => ToolExecutionResult {
            output: skill.content.to_string(),
            is_error: false,
            denied_by_gate: false,
        },
        None => error_result(&format!("unknown skill '{name}'")),
    }
}

fn build_tool_action(call: &ToolCall) -> ToolAction {
    let get_path = || {
        call.arguments
            .get("path")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .unwrap_or_default()
    };
    match call.name.as_str() {
        "read_file" => ToolAction::ReadFile { path: get_path() },
        "write_file" => ToolAction::WriteFile { path: get_path() },
        "edit_file" => ToolAction::EditFile { path: get_path() },
        "list_dir" => ToolAction::ListDir { path: get_path() },
        "run_command" => ToolAction::RunCommand {
            command: call
                .arguments
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        },
        "load_skill" => ToolAction::LoadSkill {
            name: call
                .arguments
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        },
        other => ToolAction::Other {
            name: other.to_string(),
            raw_input: call.arguments.to_string(),
        },
    }
}

fn error_result(msg: &str) -> ToolExecutionResult {
    ToolExecutionResult {
        output: msg.to_string(),
        is_error: true,
        denied_by_gate: false,
    }
}

fn truncate_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...[truncated]", &raw[..end])
}
