use std::sync::Mutex;

use async_trait::async_trait;
use exactory_agent::provider::{
    AnthropicProvider, ChatMessage, DEFAULT_ANTHROPIC_VERSION, ModelProvider, OpenAiProvider,
    ProviderTurn, TokenUsage, ToolCall, ToolSpec,
};
use exactory_agent::session::AgentSession;
use exactory_agent::tools::WorkspaceToolbox;
use exactory_agent::{AgentError, AgentResult};
use exactory_core::draft::init_draft_workspace;
use exactory_core::secret::SecretString;
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct ScriptedProvider {
    turns: Mutex<Vec<ProviderTurn>>,
}

#[async_trait]
impl ModelProvider for ScriptedProvider {
    fn provider_name(&self) -> &str {
        "scripted"
    }

    fn model_name(&self) -> &str {
        "scripted-1"
    }

    async fn generate_turn(
        &self,
        _system_prompt: &str,
        _messages: &[ChatMessage],
        _tools: &[ToolSpec],
    ) -> AgentResult<ProviderTurn> {
        let mut guard = self
            .turns
            .lock()
            .map_err(|_| AgentError::InvalidResponse("lock poisoned".into()))?;
        if guard.is_empty() {
            return Err(AgentError::InvalidResponse("no scripted turn left".into()));
        }
        Ok(guard.remove(0))
    }
}

#[tokio::test]
async fn calls_openai_responses_and_anthropic_messages_wiremock()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(header("authorization", "Bearer sk_test_openai"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_1",
            "status": "completed",
            "output": [
                {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "read_file",
                    "arguments": "{\"path\":\"README.md\"}"
                }
            ],
            "usage": {"input_tokens": 12, "output_tokens": 8}
        })))
        .mount(&server)
        .await;

    let openai = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".into(),
        SecretString::new("sk_test_openai"),
    )?;
    let oai_turn = openai
        .generate_turn("sys", &[ChatMessage::User("hi".into())], &[])
        .await?;
    assert_eq!(oai_turn.tool_calls.len(), 1);
    assert_eq!(oai_turn.tool_calls[0].id, "call_1");
    assert_eq!(oai_turn.tool_calls[0].name, "read_file");
    assert_eq!(oai_turn.tool_calls[0].arguments["path"], "README.md");

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", "sk_ant_test"))
        .and(header("anthropic-version", DEFAULT_ANTHROPIC_VERSION))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "role": "assistant",
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": "Inspecting file."},
                {"type": "tool_use", "id": "toolu_1", "name": "list_dir", "input": {"path": "."}}
            ],
            "usage": {"input_tokens": 20, "output_tokens": 10}
        })))
        .mount(&server)
        .await;

    let anth = AnthropicProvider::build(
        server.uri(),
        "claude-opus-5-5".into(),
        DEFAULT_ANTHROPIC_VERSION.into(),
        SecretString::new("sk_ant_test"),
    )?;
    let anth_turn = anth
        .generate_turn("sys", &[ChatMessage::User("ls".into())], &[])
        .await?;
    assert_eq!(anth_turn.text, "Inspecting file.");
    assert_eq!(anth_turn.tool_calls.len(), 1);
    assert_eq!(anth_turn.tool_calls[0].id, "toolu_1");
    Ok(())
}

#[tokio::test]
async fn runs_gated_session_blocking_dangerous_tools_and_recording_authorship()
-> Result<(), Box<dyn std::error::Error>> {
    let ws = tempdir()?;
    init_draft_workspace(ws.path(), "Agent Paper", "cs.LG", "arxiv")?;

    let provider = ScriptedProvider {
        turns: Mutex::new(vec![
            ProviderTurn {
                text: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: "c1".into(),
                        name: "run_command".into(),
                        arguments: json!({"command": "rm -rf /tmp/nonexistent"}),
                    },
                    ToolCall {
                        id: "c2".into(),
                        name: "write_file".into(),
                        arguments: json!({"path": "draft/paper.tex", "content": "\\documentclass{article}\n"}),
                    },
                    ToolCall {
                        id: "c3".into(),
                        name: "write_file".into(),
                        arguments: json!({"path": "draft/references.bib", "content": "@misc{no_id, title={T}}\n"}),
                    },
                ],
                usage: Some(TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                }),
                stop_reason: "tool_use".into(),
            },
            ProviderTurn {
                text: "Done safely.".into(),
                tool_calls: Vec::new(),
                usage: Some(TokenUsage {
                    input_tokens: 15,
                    output_tokens: 6,
                }),
                stop_reason: "end_turn".into(),
            },
        ]),
    };

    let toolbox = WorkspaceToolbox::new(ws.path().to_path_buf());
    let mut session = AgentSession::new(Box::new(provider), toolbox, 6);
    assert!(session.activate_skill("verify")? > 10_000);
    let summary = session.run_user_turn("write draft").await?;
    assert_eq!(summary.reply_text, "Done safely.");
    assert_eq!(summary.tool_calls_executed, 3);
    assert_eq!(summary.denied_tool_calls, 1);
    assert_eq!(summary.total_usage.input_tokens, 25);
    assert!(ws.path().join(".exactory/authorship.json").is_file());
    Ok(())
}
