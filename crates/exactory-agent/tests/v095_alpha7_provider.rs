use std::error::Error;

use exactory_agent::AgentResult;
use exactory_agent::provider::{
    ProviderKind, redact_inline_secrets, resolve_requested_provider_for_route,
};

#[test]
fn preserve_multibyte_utf8_inputs_in_redact_inline_secrets() {
    // Include inputs where 2-byte, 3-byte, and 4-byte UTF-8 sequences cross byte index 6.
    let cases = [
        "ERROR: You\u{2019}ve hit your usage limit. Try again later.",
        "You\u{2019}ve hit your usage limit",
        "café résumé",
        "a café résumé",
        "日本語のエラーメッセージ",
        "x 日本語のエラーメッセージ",
        "🚫🚨 limit reached",
    ];
    for input in cases {
        let scrubbed = redact_inline_secrets(input);
        assert_eq!(scrubbed, input, "unexpected change for input: {input}");
    }
}

#[test]
fn redact_bearer_token_while_preserving_multibyte_utf8_text() {
    let raw = "You\u{2019}ve sent Authorization: Bearer sk-secret-token-123456 in 日本語";
    let expected = "You\u{2019}ve sent Authorization: Bearer [REDACTED] in 日本語";
    let scrubbed = redact_inline_secrets(raw);
    assert_eq!(scrubbed, expected);
}

#[test]
fn resolve_matching_requested_providers_for_route_adapters() -> Result<(), Box<dyn Error>> {
    let cases = [
        ("claude_cli_v1", "claude", ProviderKind::ClaudeCli),
        ("claude_cli_v1", "claude-cli", ProviderKind::ClaudeCli),
        ("anthropic_messages", "claude", ProviderKind::Anthropic),
        ("codex_cli_v1", "codex", ProviderKind::CodexCli),
    ];
    for (adapter, raw_provider, expected_kind) in cases {
        let result: AgentResult<ProviderKind> =
            resolve_requested_provider_for_route(adapter, raw_provider);
        let resolved_kind = result?;
        assert_eq!(
            resolved_kind, expected_kind,
            "unexpected provider for ({adapter}, {raw_provider})"
        );
    }
    Ok(())
}

#[test]
fn reject_mismatched_requested_providers_with_raw_input() -> Result<(), Box<dyn Error>> {
    let cases = [
        ("claude_cli_v1", "anthropic", "--provider 'anthropic'"),
        ("claude_cli_v1", "openai", "--provider 'openai'"),
        ("openai_responses", "claude", "--provider 'claude'"),
    ];
    for (adapter, raw_provider, expected_flag) in cases {
        let result: AgentResult<ProviderKind> =
            resolve_requested_provider_for_route(adapter, raw_provider);
        let err = result
            .err()
            .ok_or_else(|| format!("expected mismatch error for ({adapter}, {raw_provider})"))?;
        let err_text = err.to_string();
        assert!(
            err_text.contains("route_provider_mismatch"),
            "missing mismatch code for ({adapter}, {raw_provider}): {err_text}"
        );
        assert!(
            err_text.contains(expected_flag),
            "missing flag {expected_flag} for ({adapter}, {raw_provider}): {err_text}"
        );
    }

    let openai_claude_err = resolve_requested_provider_for_route("openai_responses", "claude")
        .err()
        .ok_or("expected mismatch error for (openai_responses, claude)")?
        .to_string();
    assert!(
        !openai_claude_err.contains("--provider 'anthropic'"),
        "error rewrote raw input 'claude' to 'anthropic': {openai_claude_err}"
    );
    Ok(())
}
