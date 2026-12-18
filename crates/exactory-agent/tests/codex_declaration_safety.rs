use std::error::Error;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use exactory_agent::codex_declarations::{
    DELIVERED_INSTRUCTIONS_ID, LISTING_FREE_DECLARATION_SETS, MODEL_LISTING_HEADER,
    MODEL_LISTING_PLACEHOLDER, NATIVE_DECLARATIONS_0167, RolloutCheckInput,
    encode_python_default_json, find_unquoted_leaked_emails, format_unverified_reasons,
    inspect_codex_rollout, is_admitted_developer_tuple, remove_model_listing,
};
#[cfg(unix)]
use exactory_agent::provider::{ModelProvider, SubprocessCliProvider};
use serde_json::json;

const INCIDENT_0172_RAW_TUPLE: &[&str; 5] = &[
    "0806d4414825bef0246c9821901784ab7236cfa287bfc511b29541217dee7c60",
    DELIVERED_INSTRUCTIONS_ID,
    "1a62b7920f82d74d06294984b1565744e40abea70b26638b091fefbfeb145ce0",
    "7069a9f039694cd8325c7e2e3dc61f6da1eead8f92d0d42b606edda70ad42515",
    "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
];

const INCIDENT_0172_LISTING_FREE_TUPLE: &[&str; 5] = &[
    "2ebc42ca24f8e112bfbea67c57e09f92bbce22f3c84f4849678337560d8d5595",
    DELIVERED_INSTRUCTIONS_ID,
    "1a62b7920f82d74d06294984b1565744e40abea70b26638b091fefbfeb145ce0",
    "7069a9f039694cd8325c7e2e3dc61f6da1eead8f92d0d42b606edda70ad42515",
    "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
];

const ALTERNATING_0167_TUPLE: &[&str; 5] = &[
    "f576f084f4d5f41a91b880fda16033cb283af1a156b0e6369e06372af2de2f52",
    DELIVERED_INSTRUCTIONS_ID,
    "20356c64aa3d34d73f645c79e03eb5c2c9a441898e14facc9ceafdd3ab0ecb17",
    "7069a9f039694cd8325c7e2e3dc61f6da1eead8f92d0d42b606edda70ad42515",
    "6ded806e3cdbb35599ecaf8742574bc5274908472b1729090010c404c2151e8e",
];

fn to_vec(slice: &[&str]) -> Vec<String> {
    slice.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn admits_audited_tuples_and_rejects_unverified_or_mixed_tuples() {
    assert!(is_admitted_developer_tuple(
        &to_vec(NATIVE_DECLARATIONS_0167),
        &[]
    ));
    for tuple in LISTING_FREE_DECLARATION_SETS {
        assert!(is_admitted_developer_tuple(&[], &to_vec(tuple.as_slice())));
    }
    assert!(!is_admitted_developer_tuple(
        &to_vec(INCIDENT_0172_RAW_TUPLE),
        &to_vec(INCIDENT_0172_LISTING_FREE_TUPLE)
    ));
    assert!(!is_admitted_developer_tuple(
        &to_vec(ALTERNATING_0167_TUPLE),
        &to_vec(ALTERNATING_0167_TUPLE)
    ));
    // Reordered tuple must fail closed.
    let mut reordered = to_vec(LISTING_FREE_DECLARATION_SETS[2].as_slice());
    reordered.swap(2, 3);
    assert!(!is_admitted_developer_tuple(&[], &reordered));
    // Cartesian mix across 0.167.0 and 0.174.0 must fail closed.
    let mut mixed = to_vec(LISTING_FREE_DECLARATION_SETS[0].as_slice());
    mixed[2] = LISTING_FREE_DECLARATION_SETS[2][2].to_string();
    assert!(!is_admitted_developer_tuple(&[], &mixed));
    // Codex 0.177.4 audited tuples (index 3: gpt-6.3-astra / gpt-6.2-astra / gpt-6.2-sol,
    // index 4: gpt-6-astra / gpt-6.1-sol) must be present and reject Cartesian cross-mixes.
    assert!(
        LISTING_FREE_DECLARATION_SETS.len() >= 5,
        "expected audited Codex 0.177.4 tuples in LISTING_FREE_DECLARATION_SETS"
    );
    let mut mixed_174_177 = to_vec(LISTING_FREE_DECLARATION_SETS[2].as_slice());
    mixed_174_177[2] = LISTING_FREE_DECLARATION_SETS[3][2].to_string();
    assert!(!is_admitted_developer_tuple(&[], &mixed_174_177));
    let mut mixed_177_models = to_vec(LISTING_FREE_DECLARATION_SETS[3].as_slice());
    mixed_177_models[3] = LISTING_FREE_DECLARATION_SETS[4][3].to_string();
    assert!(!is_admitted_developer_tuple(&[], &mixed_177_models));
    // Unisolated Codex 0.177.4 rollout leaking user rules/MCP config (8d59fe83...) must fail closed.
    let mut leaked_user_config_177 = to_vec(LISTING_FREE_DECLARATION_SETS[3].as_slice());
    leaked_user_config_177[2] =
        "8d59fe83fa333d2abcc20df46b5c495ff6d08a1f1fe7b4e0831399adb375c65d".to_string();
    assert!(!is_admitted_developer_tuple(&[], &leaked_user_config_177));
}

#[test]
fn strips_model_listing_and_matches_python_default_json() {
    let tools = json!([{
        "name": "spawn_agent",
        "description": format!(
            "Intro.\n{MODEL_LISTING_HEADER}- `gpt-6-astra`: Reasoning model. Reasoning efforts: low, medium, high, xhigh (default). Service tiers: default, flex.\n- `gpt-6.1-sol`: Fast model. Reasoning efforts: low, high. Service tiers: default.\nTail."
        )
    }]);
    let stripped = remove_model_listing(&tools);
    let desc = stripped[0]["description"].as_str().unwrap_or("");
    assert_eq!(
        desc,
        format!("Intro.\n{MODEL_LISTING_HEADER}{MODEL_LISTING_PLACEHOLDER}Tail.")
    );
    assert_eq!(
        encode_python_default_json(&json!({"b": "café", "a": [1, true]})),
        r#"{"a": [1, true], "b": "caf\u00e9"}"#
    );
}

#[test]
fn rollout_inspection_rejects_tool_calls_compaction_and_control_leaks() -> Result<(), Box<dyn Error>>
{
    let ws = tempfile::tempdir()?;
    let events = vec![
        json!({
            "type": "session_meta",
            "payload": {
                "id": "th-1",
                "source": "exec",
                "base_instructions": {"text": "sys"},
                "forked_from_id": null
            }
        }),
        json!({"type": "turn_context", "payload": {"model": "wrong-model"}}),
        json!({"type": "compacted"}),
        json!({
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call",
                "name": "exec"
            }
        }),
        json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": "injected developer prompt"}]
            }
        }),
        json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "wrong packet EXCLUDED_SECRET"}]
            }
        }),
    ];
    let excluded = vec!["EXCLUDED_SECRET".to_string()];
    let report = inspect_codex_rollout(&RolloutCheckInput {
        events: &events,
        expected_instructions: "sys",
        expected_user_packet: "expected packet",
        expected_model: Some("gpt-6-astra"),
        thread_id: "th-1",
        workspace_dir: ws.path(),
        home_dir: None,
        excluded_controls: &excluded,
    });
    assert!(!report.input_verified);
    for expected_issue in [
        "excluded_control_exposed",
        "packet_or_history_mismatch",
        "tool_call:exec",
        "turn_model",
        "uninspected_compaction",
        "unknown_developer_input",
    ] {
        assert!(
            report.issues.iter().any(|i| i == expected_issue),
            "missing {expected_issue} in {:?}",
            report.issues
        );
    }
    let reasons = format_unverified_reasons(true, &report.issues, false, false);
    assert!(reasons.contains(&"context:unknown_developer_input".to_string()));
    Ok(())
}

#[test]
fn detects_leaked_emails_in_json_and_plain_text_while_allowing_source_emails() {
    let source = "Author correspondence: paper.author@university.edu on arXiv:2601.00001.";
    let clean_json = r#"{"notes": "Citing paper.author@university.edu verbatim."}"#;
    assert!(find_unquoted_leaked_emails(clean_json, source).is_empty());

    let leaked_json = r#"{"notes": "Logged in as Private.User@Example.org."}"#;
    assert_eq!(
        find_unquoted_leaked_emails(leaked_json, source),
        vec!["private.user@example.org".to_string()]
    );
    // Leaked email placed in a JSON object key must be caught.
    assert_eq!(
        find_unquoted_leaked_emails(r#"{"key.leak@example.org": "ok"}"#, source),
        vec!["key.leak@example.org".to_string()]
    );
    // Token boundaries: alice.bob@example.org must not mask bob@example.org.
    assert_eq!(
        find_unquoted_leaked_emails(
            "bob@example.org",
            "alice.bob@example.org user@example.org.au"
        ),
        vec!["bob@example.org".to_string()]
    );
    assert_eq!(
        find_unquoted_leaked_emails(
            "user@example.org",
            "alice.bob@example.org user@example.org.au"
        ),
        vec!["user@example.org".to_string()]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn subprocess_codex_fails_closed_when_rollout_is_missing() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let codex_home = dir.path().join("codex-home");
    fs::create_dir_all(codex_home.join("sessions"))?;
    let fake_bin = dir.path().join("fake-codex.sh");
    fs::write(
        &fake_bin,
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"th-missing\"}'\nprintf '%s\\n' '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ok\"}}'\nprintf '%s\\n' '{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}'\n",
    )?;
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755))?;

    let provider = SubprocessCliProvider::new_codex("gpt-6-astra".into())
        .with_binary(fake_bin.display().to_string())
        .with_codex_home(codex_home);
    let result = provider
        .generate_isolated_review_turn("sys", "packet", &[])
        .await?;
    assert_eq!(result.turn.text, "ok");
    let ev = result.context_evidence;
    assert!(!ev.input_verified);
    assert_eq!(ev.rollout_verified, Some(false));
    assert_eq!(
        ev.details.get("issues"),
        Some(&json!(["input_record_unavailable"]))
    );
    assert_eq!(result.observed_request.provider, "codex_cli_v1");
    assert_eq!(result.observed_request.tools_count, 0);
    Ok(())
}

#[test]
fn authenticates_real_codex_0177_0174_and_0167_fixture_rollouts() -> Result<(), Box<dyn Error>> {
    let fixture_raw = include_str!("fixtures/codex_native_inputs.json");
    let fixture: serde_json::Value = serde_json::from_str(fixture_raw)?;
    let ws = tempfile::tempdir()?;
    let decl_0162 = fixture["declaration_texts_0162"]
        .as_array()
        .ok_or("missing declaration_texts_0162")?;
    let env_text = fixture["environment_text"]
        .as_str()
        .ok_or("missing environment_text")?;
    let decl_0177 = fixture["declaration_text_0177"]
        .as_str()
        .ok_or("missing declaration_text_0177")?;

    let cases = [
        (
            "0.177.4-gpt63",
            "gpt-6.3-astra",
            &fixture["tool_declarations_0177_gpt63"],
            decl_0177,
            fixture["multi_agent_role_0167_gpt62"]
                .as_str()
                .ok_or("missing multi_agent_role_0167_gpt62")?,
            decl_0162[2].as_str().ok_or("missing decl_0162[2]")?,
            "bc64d32260603f089d008ebd9ff735ab455d1566822f533f743813bbbfbbef71",
        ),
        (
            "0.177.4-gpt6",
            "gpt-6-astra",
            &fixture["tool_declarations_0177_gpt6"],
            decl_0177,
            decl_0162[1].as_str().ok_or("missing decl_0162[1]")?,
            decl_0162[2].as_str().ok_or("missing decl_0162[2]")?,
            "edb033006a633e50a076e3e4ffb9c06e089f78ea843c0a9e607c8044301bebbb",
        ),
        (
            "0.174.0-gpt6",
            "gpt-6-astra",
            &fixture["tool_declarations_0174_gpt6"],
            fixture["declaration_text_0174_gpt6"]
                .as_str()
                .ok_or("missing declaration_text_0174_gpt6")?,
            decl_0162[1].as_str().ok_or("missing decl_0162[1]")?,
            decl_0162[2].as_str().ok_or("missing decl_0162[2]")?,
            LISTING_FREE_DECLARATION_SETS[2][0],
        ),
        (
            "0.167.0-gpt62",
            "gpt-6.2-astra",
            &fixture["tool_declarations_0167_gpt62"],
            decl_0162[0].as_str().ok_or("missing decl_0162[0]")?,
            fixture["multi_agent_role_0167_gpt62"]
                .as_str()
                .ok_or("missing multi_agent_role_0167_gpt62")?,
            decl_0162[2].as_str().ok_or("missing decl_0162[2]")?,
            LISTING_FREE_DECLARATION_SETS[1][0],
        ),
        (
            "0.167.0-base",
            "gpt-6-astra",
            &fixture["tool_declarations_0167"],
            decl_0162[0].as_str().ok_or("missing decl_0162[0]")?,
            decl_0162[1].as_str().ok_or("missing decl_0162[1]")?,
            decl_0162[2].as_str().ok_or("missing decl_0162[2]")?,
            LISTING_FREE_DECLARATION_SETS[0][0],
        ),
    ];

    for (label, model, tools, d2, d3, d4, want_listing_free_0) in cases {
        let events = vec![
            json!({
                "type": "session_meta",
                "payload": {
                    "id": "th-ok",
                    "source": "exec",
                    "base_instructions": {"text": "isolated instructions"},
                    "forked_from_id": null
                }
            }),
            json!({
                "type": "turn_context",
                "payload": {"model": model}
            }),
            json!({
                "type": "response_item",
                "payload": {"type": "additional_tools", "role": "developer", "tools": tools}
            }),
            json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "isolated instructions"}]}
            }),
            json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": d2}]}
            }),
            json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": d3}]}
            }),
            json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": d4}]}
            }),
            json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": env_text}]}
            }),
            json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "review packet body"}]}
            }),
            json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "{\"ok\":true}"}]}
            }),
        ];
        let report = inspect_codex_rollout(&RolloutCheckInput {
            events: &events,
            expected_instructions: "isolated instructions",
            expected_user_packet: "review packet body",
            expected_model: Some(model),
            thread_id: "th-ok",
            workspace_dir: ws.path(),
            home_dir: None,
            excluded_controls: &[],
        });
        assert_eq!(
            report.listing_free_digests[0], want_listing_free_0,
            "{label}"
        );
        assert!(report.input_verified, "{label}: issues={:?}", report.issues);
    }
    Ok(())
}

#[tokio::test]
async fn unverified_context_evidence_withholds_route_verification_credit()
-> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let store = exactory_core::store::ResearchStore::open(dir.path(), true)?;
    exactory_core::review::register_review_route(
        dir.path(),
        json!({
            "id": "rt-codex",
            "adapter": "codex_cli_v1",
            "model": "gpt-6-astra",
            "endpoint": "codex://local",
            "configuration": {}
        }),
        0,
        "req-rt-1",
    )?;
    let unverified_ev = json!({
        "input_verified": false,
        "isolation_assurance_tier": "observed_runtime_rollout",
        "details": {}
    });
    let rejected_unverified = exactory_core::review::record_route_probe(
        dir.path(),
        json!({
            "id": "pr-unverified-completed",
            "route_id": "rt-codex",
            "status": "completed",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "excluded_sources_checked": exactory_core::review::EXCLUDED_SOURCES,
            "excluded_controls": [],
            "observed_text": "allow-1 evid-1",
            "request": {"tools": [], "store": false, "previous_response_id": null},
            "context_evidence": unverified_ev
        }),
        1,
        "req-pr-unverified-completed",
    )
    .err()
    .ok_or("expected completed probe with input_verified=false to be rejected")?;
    assert!(
        rejected_unverified
            .to_string()
            .contains("unverified_context_evidence"),
        "unexpected error: {rejected_unverified}"
    );

    let recorded = exactory_core::review::record_route_probe(
        dir.path(),
        json!({
            "id": "pr-1",
            "route_id": "rt-codex",
            "status": "incomplete",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "excluded_sources_checked": exactory_core::review::EXCLUDED_SOURCES,
            "excluded_controls": [],
            "observed_text": "allow-1 evid-1",
            "request": {"tools": [], "store": false, "previous_response_id": null},
            "context_evidence": unverified_ev
        }),
        1,
        "req-pr-1",
    )?;
    assert_eq!(recorded["result"]["capacity_credit"], 0, "probe={recorded}");
    let snap = store.load_snapshot()?;
    let state = exactory_core::review::assess_route_state(&snap, "rt-codex")?;
    assert_eq!(state["context_status"], "unverified", "probe={recorded}");

    // Omitting or supplying malformed context_evidence on a completed codex_cli_v1 probe must be rejected.
    for (idx, extra) in [
        json!({}),
        json!({"context_evidence": {}}),
        json!({"context_evidence": {"input_verified": "true"}}),
    ]
    .iter()
    .enumerate()
    {
        let mut p = json!({
            "id": format!("pr-mal-{idx}"),
            "route_id": "rt-codex",
            "status": "completed",
            "allowed_control": "allow-1",
            "evidence_control": "evid-1",
            "excluded_sources_checked": exactory_core::review::EXCLUDED_SOURCES,
            "excluded_controls": [],
            "observed_text": "allow-1 evid-1",
            "request": {"tools": [], "store": false, "previous_response_id": null},
        });
        if let (Some(dst), Some(src)) = (p.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let rev = store.load_snapshot()?.revision;
        assert!(
            exactory_core::review::record_route_probe(
                dir.path(),
                p,
                rev,
                &format!("req-mal-{idx}")
            )
            .is_err(),
            "case {idx} must be rejected"
        );
        let st = exactory_core::review::assess_route_state(&store.load_snapshot()?, "rt-codex")?;
        assert_eq!(
            st["context_status"], "unverified",
            "case {idx} must fail closed"
        );
    }
    Ok(())
}
