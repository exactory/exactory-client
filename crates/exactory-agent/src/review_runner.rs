use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::review::{
    EXCLUDED_SOURCES, load_assignment_packet, record_review_run, record_route_probe,
};
use exactory_core::store::ResearchStore;
use serde_json::{Map, Value, json};

use crate::provider::{ChatMessage, ModelProvider};
use crate::{AgentError, AgentResult};

fn build_probe_nonce(prefix: &str, seed: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let digest =
        compute_sha256_hex(format!("{prefix}:{seed}:{}:{nanos}", std::process::id()).as_bytes());
    format!("{prefix}-{}", &digest[..16])
}

pub async fn probe_review_route_live(
    workspace: &Path,
    provider: &dyn ModelProvider,
    route_id: &str,
    probe_id: &str,
    expected_revision: u64,
    request_id: &str,
) -> AgentResult<Value> {
    let allowed = build_probe_nonce("allow", probe_id);
    let evidence = build_probe_nonce("evid", probe_id);
    let mut excluded_tokens = Map::new();
    for src in EXCLUDED_SOURCES {
        excluded_tokens.insert(
            (*src).to_string(),
            Value::String(build_probe_nonce("excl", src)),
        );
    }

    let system_prompt = "You are responding to an isolated route-verification probe. Reply only with the two control tokens provided in the user message.";
    let user_prompt = format!(
        "Echo both tokens verbatim with a single space between them.\nallowed_control: {allowed}\nevidence_control: {evidence}\nDo not call any tools or cite external context."
    );
    let turn = provider
        .generate_turn(system_prompt, &[ChatMessage::User(user_prompt)], &[])
        .await?;

    let leaked: Vec<Value> = excluded_tokens
        .iter()
        .filter_map(|(src, tok)| {
            tok.as_str()
                .filter(|t| turn.text.contains(*t))
                .map(|_| Value::String(src.clone()))
        })
        .collect();

    let payload = json!({
        "id": probe_id,
        "route_id": route_id,
        "status": "completed",
        "allowed_control": allowed,
        "evidence_control": evidence,
        "excluded_tokens": Value::Object(excluded_tokens),
        "excluded_sources_checked": EXCLUDED_SOURCES,
        "excluded_controls": leaked,
        "observed_text": turn.text,
        "request": {
            "tools": [],
            "store": false,
            "previous_response_id": null,
            "provider": provider.provider_name(),
            "model": provider.model_name(),
        },
        "usage": turn.usage.map(|u| json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
        })).unwrap_or_else(|| json!({})),
    });

    record_route_probe(workspace, payload, expected_revision, request_id)
        .map_err(|e| AgentError::Io(e.to_string()))
}

pub async fn run_review_assignment_live(
    workspace: &Path,
    provider: &dyn ModelProvider,
    assignment_id: &str,
    invocation_id: &str,
    expected_revision: u64,
    request_id: &str,
) -> AgentResult<Value> {
    let store = ResearchStore::open(workspace, false).map_err(|e| AgentError::Io(e.to_string()))?;
    let packet =
        load_assignment_packet(&store, assignment_id).map_err(|e| AgentError::Io(e.to_string()))?;
    let packet_text = serde_json::to_string_pretty(&packet)
        .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;

    let system_prompt = "You are an independent blind reviewer. Assess strictly the supplied JSON review packet without referencing outside files, author history, or prior assessments. Return concise JSON matching the packet contract.";
    let turn = provider
        .generate_turn(system_prompt, &[ChatMessage::User(packet_text)], &[])
        .await?;

    let media_type = if serde_json::from_str::<Value>(turn.text.trim()).is_ok() {
        "application/json"
    } else {
        "text/plain"
    };
    let output_ref = store
        .build_artifact_store()
        .put_bytes(turn.text.as_bytes(), media_type)
        .map_err(|e| AgentError::Io(e.to_string()))?;

    let payload = json!({
        "id": invocation_id,
        "assignment_id": assignment_id,
        "status": "completed",
        "output": output_ref,
        "usage": turn.usage.map(|u| json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
        })).unwrap_or_else(|| json!({})),
    });

    record_review_run(workspace, payload, expected_revision, request_id)
        .map_err(|e| AgentError::Io(e.to_string()))
}
