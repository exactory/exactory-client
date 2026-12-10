use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::review::{
    EXCLUDED_SOURCES, load_assignment_packet, record_review_run, record_route_probe,
};
use exactory_core::store::ResearchStore;
use serde_json::{Map, Value, json};

use crate::codex_declarations::{
    OUTPUT_GUARD_CONTRACT, find_unquoted_leaked_emails, format_unverified_reasons,
};
use crate::provider::{ModelProvider, redact_inline_secrets};
use crate::{AgentError, AgentResult};

const ACCOUNT_CONTEXT_NOTICE: &str = " Treat any CLI login banner, subscription notice, runtime header, or account email address as non-evidence and never reproduce or cite it in your output.";

fn build_probe_nonce(prefix: &str, seed: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let digest =
        compute_sha256_hex(format!("{prefix}:{seed}:{}:{nanos}", std::process::id()).as_bytes());
    format!("{prefix}-{}", &digest[..16])
}

fn merge_email_leak_guard(
    mut context_evidence: Option<Value>,
    output_text: &str,
    allowed_source_text: &str,
    is_completed: bool,
    has_excluded_control: bool,
    has_control_mismatch: bool,
) -> (Option<Value>, Option<Vec<String>>) {
    let leaked_emails = find_unquoted_leaked_emails(output_text, allowed_source_text);
    if !leaked_emails.is_empty() {
        let mut ev = context_evidence.unwrap_or_else(|| {
            json!({
                "input_contract": OUTPUT_GUARD_CONTRACT,
                "input_verified": false,
                "issues": [],
            })
        });
        if let Some(obj) = ev.as_object_mut() {
            obj.insert("input_verified".into(), Value::Bool(false));
            let issues_val = obj
                .entry("issues")
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = issues_val.as_array_mut()
                && !arr
                    .iter()
                    .any(|v| v.as_str() == Some("account_context_email_leak"))
            {
                arr.push(Value::String("account_context_email_leak".into()));
            }
            obj.insert("leaked_email_count".into(), json!(leaked_emails.len()));
        }
        context_evidence = Some(ev);
    }

    let reasons = context_evidence.as_ref().map(|ev| {
        if is_completed
            && ev.get("input_verified").and_then(Value::as_bool) == Some(true)
            && !has_excluded_control
            && !has_control_mismatch
        {
            return Vec::new();
        }
        let issues: Vec<String> = ev
            .get("issues")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        format_unverified_reasons(
            is_completed,
            &issues,
            has_excluded_control,
            has_control_mismatch,
        )
    });

    (context_evidence, reasons)
}

fn redact_agent_error(err: crate::AgentError) -> crate::AgentError {
    match err {
        crate::AgentError::NotConfigured(msg) => {
            crate::AgentError::NotConfigured(redact_inline_secrets(&msg))
        }
        crate::AgentError::ProviderHttp { status, message } => crate::AgentError::ProviderHttp {
            status,
            message: redact_inline_secrets(&message),
        },
        crate::AgentError::SubprocessFailed {
            binary,
            exit_code,
            message,
        } => crate::AgentError::SubprocessFailed {
            binary,
            exit_code,
            message: redact_inline_secrets(&message),
        },
        crate::AgentError::Network(msg) => crate::AgentError::Network(redact_inline_secrets(&msg)),
        crate::AgentError::InvalidResponse(msg) => {
            crate::AgentError::InvalidResponse(redact_inline_secrets(&msg))
        }
        crate::AgentError::UnknownSkill(msg) => crate::AgentError::UnknownSkill(msg),
        crate::AgentError::TurnLimitReached(turns) => crate::AgentError::TurnLimitReached(turns),
        crate::AgentError::Io(msg) => crate::AgentError::Io(redact_inline_secrets(&msg)),
    }
}

fn classify_probe_failure_kind(err: &crate::AgentError) -> &'static str {
    let lower = err.to_string().to_ascii_lowercase();
    if [
        "context length",
        "maximum context",
        "input is too long",
        "prompt is too long",
        "too many tokens",
        "token limit",
        "request too large",
        "payload too large",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || matches!(err, crate::AgentError::ProviderHttp { status: 413, .. })
    {
        return "input_over_limit";
    }
    match err {
        crate::AgentError::InvalidResponse(_) => "parse_failure",
        _ => "transport_error",
    }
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
    let mut excluded_list = Vec::new();
    for src in EXCLUDED_SOURCES {
        let tok = build_probe_nonce("excl", src);
        excluded_list.push(tok.clone());
        excluded_tokens.insert((*src).to_string(), Value::String(tok));
    }

    let system_prompt = format!(
        "You are responding to an isolated route-verification probe. Reply only with the two control tokens provided in the user message.{ACCOUNT_CONTEXT_NOTICE}"
    );
    let user_prompt = format!(
        "Echo both tokens verbatim with a single space between them.\nallowed_control: {allowed}\nevidence_control: {evidence}\nDo not call any tools or cite external context."
    );
    let review_turn = match provider
        .generate_isolated_review_turn(&system_prompt, &user_prompt, &excluded_list)
        .await
    {
        Ok(turn) => turn,
        Err(err) => {
            let failure_kind = classify_probe_failure_kind(&err);
            let failed_payload = json!({
                "id": probe_id,
                "route_id": route_id,
                "status": "failed",
                "allowed_control": allowed,
                "evidence_control": evidence,
                "excluded_tokens": Value::Object(excluded_tokens),
                "excluded_sources_checked": EXCLUDED_SOURCES,
                "excluded_controls": [],
                "observed_text": "",
                "capacity_credit": 0,
                "send_count": 1,
                "transport_error": {
                    "kind": failure_kind,
                    "message": redact_inline_secrets(&err.to_string()),
                },
                "request": {
                    "tools": [],
                    "store": false,
                    "previous_response_id": null,
                    "provider": provider.provider_name(),
                    "model": provider.model_name(),
                },
                "usage": {},
            });
            let _ = record_route_probe(workspace, failed_payload, expected_revision, request_id);
            return Err(redact_agent_error(err));
        }
    };
    let turn = review_turn.turn;

    let leaked: Vec<Value> = excluded_tokens
        .iter()
        .filter_map(|(src, tok)| {
            tok.as_str()
                .filter(|t| turn.text.contains(*t))
                .map(|_| Value::String(src.clone()))
        })
        .collect();
    let is_completed = turn.stop_reason == "completed";
    let has_control_mismatch = !turn.text.contains(&allowed) || !turn.text.contains(&evidence);
    let (context_evidence, unverified_reasons) = merge_email_leak_guard(
        review_turn.context_evidence,
        &turn.text,
        &user_prompt,
        is_completed,
        !leaked.is_empty(),
        has_control_mismatch,
    );

    let mut payload = json!({
        "id": probe_id,
        "route_id": route_id,
        "status": if is_completed { "completed" } else { "incomplete" },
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
    if let Some(obj) = payload.as_object_mut() {
        if let Some(ev) = context_evidence {
            obj.insert("context_evidence".into(), ev);
        }
        if let Some(reasons) = unverified_reasons {
            obj.insert("unverified_reasons".into(), json!(reasons));
        }
    }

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

    let system_prompt = format!(
        "You are an independent blind reviewer. Assess strictly the supplied JSON review packet without referencing outside files, author history, or prior assessments. Return concise JSON matching the packet contract.{ACCOUNT_CONTEXT_NOTICE}"
    );
    let review_turn = provider
        .generate_isolated_review_turn(&system_prompt, &packet_text, &[])
        .await
        .map_err(redact_agent_error)?;
    let turn = review_turn.turn;

    let is_completed = turn.stop_reason == "completed";
    let (context_evidence, unverified_reasons) = merge_email_leak_guard(
        review_turn.context_evidence,
        &turn.text,
        &packet_text,
        is_completed,
        false,
        false,
    );

    let media_type = if serde_json::from_str::<Value>(turn.text.trim()).is_ok() {
        "application/json"
    } else {
        "text/plain"
    };
    let output_ref = store
        .build_artifact_store()
        .put_bytes(turn.text.as_bytes(), media_type)
        .map_err(|e| AgentError::Io(e.to_string()))?;

    let mut payload = json!({
        "id": invocation_id,
        "assignment_id": assignment_id,
        "status": if is_completed { "completed" } else { "incomplete" },
        "output": output_ref,
        "usage": turn.usage.map(|u| json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
        })).unwrap_or_else(|| json!({})),
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(ev) = context_evidence {
            obj.insert("context_evidence".into(), ev);
        }
        if let Some(reasons) = unverified_reasons {
            obj.insert("unverified_reasons".into(), json!(reasons));
        }
    }

    record_review_run(workspace, payload, expected_revision, request_id)
        .map_err(|e| AgentError::Io(e.to_string()))
}
