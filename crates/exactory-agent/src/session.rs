use exactory_core::CLI_VERSION_STR;
use exactory_core::assets::{
    compute_constitution_sha256, find_embedded_skill, list_embedded_skills,
};

use crate::provider::{ChatMessage, ModelProvider, TokenUsage};
use crate::tools::WorkspaceToolbox;
use crate::{AgentError, AgentResult};

#[derive(Debug, Clone)]
pub struct TurnSummary {
    pub reply_text: String,
    pub tool_calls_executed: usize,
    pub denied_tool_calls: usize,
    pub turns_used: usize,
    pub total_usage: TokenUsage,
}

pub struct AgentSession {
    pub provider: Box<dyn ModelProvider>,
    pub toolbox: WorkspaceToolbox,
    pub base_system_prompt: String,
    pub active_skill: Option<String>,
    pub history: Vec<ChatMessage>,
    pub max_turns: usize,
    pub total_usage: TokenUsage,
}

impl AgentSession {
    #[must_use]
    pub fn new(
        provider: Box<dyn ModelProvider>,
        toolbox: WorkspaceToolbox,
        max_turns: usize,
    ) -> Self {
        let skill_names: Vec<&str> = list_embedded_skills().iter().map(|s| s.name).collect();
        let constitution_sha = compute_constitution_sha256();
        let base_system_prompt = format!(
            "You are exactory v{CLI_VERSION_STR}, a standalone scientific research and paper verification CLI.\n\
             Research Constitution SHA-256: {constitution_sha}\n\
             Workspace directory: {}\n\
             Embedded workflows (load full instructions with load_skill): {}\n\
             All file writes and shell commands pass through in-process fail-closed Exactory safety gates. \
             Never bypass blocked gates or fabricate citations, measurements, or outputs.",
            toolbox.cwd.display(),
            skill_names.join(", ")
        );
        Self {
            provider,
            toolbox,
            base_system_prompt,
            active_skill: None,
            history: Vec::new(),
            max_turns: max_turns.max(1),
            total_usage: TokenUsage::default(),
        }
    }

    pub fn activate_skill(&mut self, name: &str) -> AgentResult<usize> {
        let skill =
            find_embedded_skill(name).ok_or_else(|| AgentError::UnknownSkill(name.to_string()))?;
        self.active_skill = Some(skill.name.to_string());
        Ok(skill.content.len())
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    fn build_effective_system_prompt(&self) -> String {
        if let Some(ref name) = self.active_skill
            && let Some(skill) = find_embedded_skill(name)
        {
            return format!(
                "{}\n\n# Active Skill: {}\n\n{}",
                self.base_system_prompt, skill.name, skill.content
            );
        }
        self.base_system_prompt.clone()
    }

    pub async fn run_user_turn(&mut self, prompt: &str) -> AgentResult<TurnSummary> {
        self.history.push(ChatMessage::User(prompt.to_string()));
        let system_prompt = self.build_effective_system_prompt();
        let tool_specs = self.toolbox.list_tool_specs();
        let mut tool_calls_executed = 0usize;
        let mut denied_tool_calls = 0usize;

        for turn_idx in 0..self.max_turns {
            let turn = self
                .provider
                .generate_turn(&system_prompt, &self.history, &tool_specs)
                .await?;
            if let Some(usage) = turn.usage {
                self.total_usage.input_tokens = self
                    .total_usage
                    .input_tokens
                    .saturating_add(usage.input_tokens);
                self.total_usage.output_tokens = self
                    .total_usage
                    .output_tokens
                    .saturating_add(usage.output_tokens);
            }

            self.history.push(ChatMessage::Assistant {
                text: turn.text.clone(),
                tool_calls: turn.tool_calls.clone(),
            });

            if turn.tool_calls.is_empty() {
                return Ok(TurnSummary {
                    reply_text: turn.text,
                    tool_calls_executed,
                    denied_tool_calls,
                    turns_used: turn_idx + 1,
                    total_usage: self.total_usage,
                });
            }

            for call in &turn.tool_calls {
                let exec = self.toolbox.execute_tool(call).await;
                tool_calls_executed += 1;
                if exec.denied_by_gate {
                    denied_tool_calls += 1;
                }
                self.history.push(ChatMessage::ToolResult {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    output: exec.output,
                    is_error: exec.is_error,
                });
            }
        }

        Err(AgentError::TurnLimitReached(self.max_turns))
    }
}
