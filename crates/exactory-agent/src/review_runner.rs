use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use exactory_core::assets::build_review_role_prompt_for_protocol;
use exactory_core::fs_atomic::compute_sha256_hex;
pub use exactory_core::review::ACCOUNT_CONTEXT_NOTICE;
use exactory_core::review::{
    ContextEvidence, EXCLUDED_SOURCES, find_review_adapter_spec, format_exclusion_matrix_json,
    load_assignment_packet, record_review_run, record_route_probe,
};
use exactory_core::store::{ResearchStore, StoreSnapshot};
use serde_json::{Map, Value, json};

use crate::codex_declarations::{find_unquoted_leaked_emails, format_unverified_reasons};
use crate::provider::{ModelProvider, append_unique_issue, redact_inline_secrets};
use crate::{AgentError, AgentResult};

fn is_terminal_stop_reason(stop_reason: &str) -> bool {
    matches!(stop_reason, "completed" | "end_turn" | "stop")
}

fn parse_optional_role_field<'a>(
    container: &'a Value,
    source_label: &str,
    assignment_id: &str,
) -> AgentResult<Option<&'a str>> {
    match container.get("role") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Err(AgentError::InvalidResponse(format!(
                    "invalid_review_role: {source_label} for assignment '{assignment_id}' has an empty role"
                )))
            } else {
                Ok(Some(trimmed))
            }
        }
        Some(_) => Err(AgentError::InvalidResponse(format!(
            "invalid_review_role: {source_label} for assignment '{assignment_id}' must have a string role"
        ))),
    }
}

fn resolve_assignment_role<'a>(
    assignment_id: &str,
    packet: &'a Value,
    assignment: Option<&'a Value>,
) -> AgentResult<&'a str> {
    let packet_role = parse_optional_role_field(packet, "packet", assignment_id)?;
    let assignment_role = match assignment {
        Some(rec) => parse_optional_role_field(rec, "assignment record", assignment_id)?,
        None => None,
    };
    match (packet_role, assignment_role) {
        (Some(p_role), Some(a_role)) if p_role != a_role => {
            Err(AgentError::InvalidResponse(format!(
                "review_role_mismatch: assignment '{assignment_id}' has role '{a_role}', which differs from packet role '{p_role}'"
            )))
        }
        (Some(p_role), _) => Ok(p_role),
        (None, Some(a_role)) => Ok(a_role),
        (None, None) => Err(AgentError::InvalidResponse(format!(
            "review assignment '{assignment_id}' is missing a role"
        ))),
    }
}

fn build_route_exclusion_matrix(snap: &StoreSnapshot, route_id: &str) -> Option<Value> {
    let adapter = snap
        .get_record("review_route", route_id)?
        .get("adapter")?
        .as_str()?;
    find_review_adapter_spec(adapter.trim()).map(format_exclusion_matrix_json)
}

fn build_probe_nonce(prefix: &str, seed: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let digest =
        compute_sha256_hex(format!("{prefix}:{seed}:{}:{nanos}", std::process::id()).as_bytes());
    format!("{prefix}-{}", &digest[..16])
}

fn merge_email_leak_guard(
    mut context_evidence: ContextEvidence,
    output_text: &str,
    allowed_source_text: &str,
    is_turn_completed: bool,
    has_excluded_control: bool,
    has_control_mismatch: bool,
) -> (ContextEvidence, Vec<String>) {
    let leaked_emails = find_unquoted_leaked_emails(output_text, allowed_source_text);
    context_evidence.email_leak_clean = Some(leaked_emails.is_empty());
    if !leaked_emails.is_empty() {
        context_evidence.input_verified = false;
        append_unique_issue(&mut context_evidence.details, "account_context_email_leak");
        context_evidence
            .details
            .insert("leaked_email_count".into(), json!(leaked_emails.len()));
    }
    if has_excluded_control {
        context_evidence.canary_clean = Some(false);
        context_evidence.input_verified = false;
        append_unique_issue(&mut context_evidence.details, "excluded_source_leak");
    }
    if !context_evidence.input_verified && context_evidence.details.contains_key("input_verified") {
        context_evidence
            .details
            .insert("input_verified".into(), Value::Bool(false));
    }

    let reasons = if is_turn_completed
        && context_evidence.input_verified
        && !has_excluded_control
        && !has_control_mismatch
    {
        Vec::new()
    } else {
        let issues: Vec<String> = context_evidence
            .details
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
            is_turn_completed,
            &issues,
            has_excluded_control,
            has_control_mismatch,
        )
    };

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

    let exclusion_matrix = ResearchStore::open(workspace, false)
        .ok()
        .and_then(|store| store.load_snapshot().ok())
        .and_then(|snap| build_route_exclusion_matrix(&snap, route_id));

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
            let mut failed_payload = json!({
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
                    "provider": provider.provider_name(),
                    "model": provider.model_name(),
                    "tools_count": 0,
                },
                "usage": {},
            });
            if let (Some(obj), Some(matrix)) = (failed_payload.as_object_mut(), exclusion_matrix) {
                obj.insert("exclusion_matrix".into(), matrix);
            }
            let _ = record_route_probe(workspace, failed_payload, expected_revision, request_id);
            return Err(redact_agent_error(err));
        }
    };
    let turn = review_turn.turn;
    let observed_request = serde_json::to_value(&review_turn.observed_request)
        .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;

    let leaked: Vec<Value> = excluded_tokens
        .iter()
        .filter_map(|(src, tok)| {
            tok.as_str()
                .filter(|t| turn.text.contains(*t))
                .map(|_| Value::String(src.clone()))
        })
        .collect();
    let is_turn_completed = is_terminal_stop_reason(&turn.stop_reason);
    let has_control_mismatch = !turn.text.contains(&allowed) || !turn.text.contains(&evidence);
    let (context_evidence, unverified_reasons) = merge_email_leak_guard(
        review_turn.context_evidence,
        &turn.text,
        &user_prompt,
        is_turn_completed,
        !leaked.is_empty(),
        has_control_mismatch,
    );
    let is_completed = is_turn_completed
        && context_evidence.input_verified
        && leaked.is_empty()
        && !has_control_mismatch;
    let context_evidence_value = serde_json::to_value(&context_evidence)
        .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;

    let mut payload = json!({
        "id": probe_id,
        "route_id": route_id,
        "status": if is_completed { "completed" } else { "incomplete" },
        "allowed_control": allowed,
        "evidence_control": evidence,
        "excluded_tokens": Value::Object(excluded_tokens),
        "excluded_sources_checked": EXCLUDED_SOURCES,
        "excluded_controls": leaked.clone(),
        "leaked_excluded_tokens": leaked,
        "observed_text": turn.text,
        "observed_request": observed_request.clone(),
        "request": observed_request,
        "context_evidence": context_evidence_value,
        "unverified_reasons": unverified_reasons,
        "usage": turn.usage.map(|u| json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
        })).unwrap_or_else(|| json!({})),
    });
    if let (Some(obj), Some(matrix)) = (payload.as_object_mut(), exclusion_matrix) {
        obj.insert("exclusion_matrix".into(), matrix);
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
    let snap = store
        .load_snapshot()
        .map_err(|e| AgentError::Io(e.to_string()))?;
    let assignment = snap.get_record("review_assignment", assignment_id);
    let packet =
        load_assignment_packet(&store, assignment_id).map_err(|e| AgentError::Io(e.to_string()))?;
    let role = resolve_assignment_role(assignment_id, &packet, assignment)?;
    let exclusion_matrix = assignment
        .and_then(|rec| rec.get("route_id"))
        .and_then(Value::as_str)
        .and_then(|route_id| build_route_exclusion_matrix(&snap, route_id));
    let review_protocol = snap
        .get_record("problem_meta", "workspace")
        .and_then(|meta| meta.get("review_protocol"))
        .and_then(Value::as_str)
        .or_else(|| packet.get("review_protocol").and_then(Value::as_str));
    let rendered_prompt = build_review_role_prompt_for_protocol(role, review_protocol)
        .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;
    let packet_text = serde_json::to_string_pretty(&packet)
        .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;

    let review_turn = provider
        .generate_isolated_review_turn(&rendered_prompt.text, &packet_text, &[])
        .await
        .map_err(redact_agent_error)?;
    let turn = review_turn.turn;
    let observed_request = serde_json::to_value(&review_turn.observed_request)
        .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;

    let is_turn_completed = is_terminal_stop_reason(&turn.stop_reason);
    let (context_evidence, unverified_reasons) = merge_email_leak_guard(
        review_turn.context_evidence,
        &turn.text,
        &packet_text,
        is_turn_completed,
        false,
        false,
    );
    let is_completed = is_turn_completed && context_evidence.input_verified;
    let context_evidence_value = serde_json::to_value(&context_evidence)
        .map_err(|e| AgentError::InvalidResponse(e.to_string()))?;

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
        "observed_request": observed_request,
        "context_evidence": context_evidence_value,
        "unverified_reasons": unverified_reasons,
        "prompt_template_id": rendered_prompt.template_id,
        "prompt_template_sha256": rendered_prompt.sha256,
        "usage": turn.usage.map(|u| json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
        })).unwrap_or_else(|| json!({})),
    });
    if let (Some(obj), Some(matrix)) = (payload.as_object_mut(), exclusion_matrix) {
        obj.insert("exclusion_matrix".into(), matrix);
    }

    record_review_run(workspace, payload, expected_revision, request_id)
        .map_err(|e| AgentError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
    use exactory_core::review::IsolationAssuranceTier;

    use super::*;

    fn build_sample_context_evidence() -> ContextEvidence {
        ContextEvidence {
            input_verified: true,
            isolation_assurance_tier: IsolationAssuranceTier::HarnessConstructedHttpWire,
            serialized_request_sha256: Some("abc".into()),
            rollout_verified: None,
            fresh_temp_dir: None,
            canary_clean: None,
            email_leak_clean: None,
            details: Map::new(),
        }
    }

    #[test]
    fn merge_email_leak_guard_populates_email_leak_clean() {
        let (clean_ev, clean_reasons) = merge_email_leak_guard(
            build_sample_context_evidence(),
            "all clear",
            "packet text",
            true,
            false,
            false,
        );
        assert!(clean_ev.input_verified);
        assert_eq!(clean_ev.email_leak_clean, Some(true));
        assert!(clean_reasons.is_empty());

        let (leak_ev, leak_reasons) = merge_email_leak_guard(
            build_sample_context_evidence(),
            "contact private.account@example.org",
            "packet text",
            true,
            false,
            false,
        );
        assert!(!leak_ev.input_verified);
        assert_eq!(leak_ev.email_leak_clean, Some(false));
        assert_eq!(leak_ev.details.get("leaked_email_count"), Some(&json!(1)));
        assert_eq!(
            leak_ev.details.get("issues"),
            Some(&json!(["account_context_email_leak"]))
        );
        assert!(leak_reasons.contains(&"context:account_context_email_leak".to_string()));
    }

    #[test]
    fn resolve_assignment_role_prefers_packet_and_rejects_mismatch() -> Result<(), &'static str> {
        let packet = json!({ "role": "manuscript" });
        let matching = json!({ "role": "manuscript" });
        let conflicting = json!({ "role": "result" });
        let empty = json!({});

        assert_eq!(
            resolve_assignment_role("asg-1", &packet, Some(&matching)).map_err(|_| "match")?,
            "manuscript"
        );
        assert_eq!(
            resolve_assignment_role("asg-1", &packet, None).map_err(|_| "packet only")?,
            "manuscript"
        );
        assert_eq!(
            resolve_assignment_role("asg-1", &empty, Some(&conflicting)).map_err(|_| "fallback")?,
            "result"
        );
        let mismatch = resolve_assignment_role("asg-1", &packet, Some(&conflicting))
            .err()
            .ok_or("expected role mismatch error")?;
        assert!(mismatch.to_string().contains("review_role_mismatch"));

        let missing = resolve_assignment_role("asg-1", &empty, Some(&empty))
            .err()
            .ok_or("expected missing role error")?;
        assert!(missing.to_string().contains("missing a role"));

        let null_role = json!({ "role": null });
        assert_eq!(
            resolve_assignment_role("asg-1", &null_role, Some(&conflicting))
                .map_err(|_| "null packet fallback")?,
            "result"
        );
        for malformed in [
            json!({ "role": "" }),
            json!({ "role": "   " }),
            json!({ "role": 42 }),
        ] {
            let pkt_err = resolve_assignment_role("asg-1", &malformed, Some(&matching))
                .err()
                .ok_or("expected malformed packet role error")?;
            assert!(pkt_err.to_string().contains("invalid_review_role"));

            let asg_err = resolve_assignment_role("asg-1", &packet, Some(&malformed))
                .err()
                .ok_or("expected malformed assignment role error")?;
            assert!(asg_err.to_string().contains("invalid_review_role"));
        }
        Ok(())
    }
}
