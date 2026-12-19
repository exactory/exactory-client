use exactory_agent::provider::{ModelProvider, OpenAiProvider};
use exactory_agent::review_runner::{probe_review_route_live, run_review_assignment_live};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::math_search::{
    SearchCommandRequest, WorkspaceAttestationResolver, execute_search_command,
    execute_search_command_with_resolver,
};
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::review::{
    assess_assignment_state, assess_route_state, create_review_assignment, register_review_route,
};
use exactory_core::secret::SecretString;
use exactory_core::store::ResearchStore;
use serde_json::{Value, json};
use std::fs;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

struct EchoControlsResponder;

impl Respond for EchoControlsResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let tools_empty = body
            .get("tools")
            .is_none_or(|t| t.as_array().is_some_and(Vec::is_empty));
        if !tools_empty {
            return ResponseTemplate::new(400).set_body_string("tools must be empty");
        }
        let text = body.to_string();
        if text.contains("allowed_control") {
            let mut found = Vec::new();
            for marker in ["allow-", "evid-"] {
                if let Some(pos) = text.find(marker) {
                    let slice = &text[pos..];
                    let token: String = slice
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect();
                    found.push(token);
                }
            }
            return ResponseTemplate::new(200).set_body_json(json!({
                "id": "resp_probe",
                "status": "completed",
                "output": [{"type": "message", "content": [{"type": "output_text", "text": found.join(" ")}]}],
                "usage": {"input_tokens": 12, "output_tokens": 6}
            }));
        }
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_review",
            "status": "completed",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "{\"status\":\"sufficient\"}"}]}],
            "usage": {"input_tokens": 30, "output_tokens": 10}
        }))
    }
}

#[tokio::test]
async fn probes_route_and_executes_blind_review_with_zero_tools()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(EchoControlsResponder)
        .mount(&server)
        .await;

    let provider = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".to_string(),
        SecretString::new("sk_test_only"),
    )?;
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "rt-live",
            "adapter": "openai_responses_v1",
            "model": provider.model_name(),
            "endpoint": format!("{}/v1/responses", server.uri()),
            "configuration": {}
        }),
        0,
        "req-rt",
    )?;
    let rev = rt["revision"].as_u64().ok_or("no rev")?;

    let pr =
        probe_review_route_live(ws.path(), &provider, "rt-live", "p-live", rev, "req-pr").await?;
    let rev = pr["revision"].as_u64().ok_or("no rev")?;
    assert_eq!(
        assess_route_state(&store.load_snapshot()?, "rt-live")?["context_status"],
        "verified_for_route"
    );

    let asg = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-live",
            "route_id": "rt-live",
            "dossier_id": "d-live",
            "role": "manuscript",
            "reviewer_id": "rev-1",
            "author_id": "auth-1",
            "context": {"note": "blind submission"}
        }),
        rev,
        "req-asg",
    )?;
    let rev = asg["revision"].as_u64().ok_or("no rev")?;

    let _run =
        run_review_assignment_live(ws.path(), &provider, "asg-live", "inv-live", rev, "req-run")
            .await?;
    assert_eq!(
        assess_assignment_state(&store.load_snapshot()?, "asg-live")?["ready"],
        true
    );
    Ok(())
}

#[tokio::test]
async fn persists_failed_probe_record_on_provider_over_limit_error()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(413).set_body_string("maximum context length exceeded"))
        .mount(&server)
        .await;

    let provider = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".to_string(),
        SecretString::new("sk_test_only"),
    )?;
    let ws = tempdir()?;
    let store = ResearchStore::open(ws.path(), true)?;
    let rt = register_review_route(
        ws.path(),
        json!({
            "id": "rt-fail",
            "adapter": "openai_responses_v1",
            "model": provider.model_name(),
            "endpoint": format!("{}/v1/responses", server.uri()),
            "configuration": {}
        }),
        0,
        "req-rt-fail",
    )?;
    let rev = rt["revision"].as_u64().ok_or("no rev")?;

    let err = probe_review_route_live(ws.path(), &provider, "rt-fail", "p-fail", rev, "req-p-fail")
        .await
        .err()
        .ok_or("expected provider error")?;
    assert!(err.to_string().contains("413"));

    let snap = store.load_snapshot()?;
    let probe = snap
        .get_record("review_route_probe", "p-fail")
        .ok_or("expected persisted failed probe record")?;
    assert_eq!(probe["status"], "failed");
    assert_eq!(probe["capacity_credit"], 0);
    assert_eq!(probe["send_count"], 1);
    assert_eq!(probe["transport_error"]["kind"], "input_over_limit");
    Ok(())
}

struct RecordingSubjectResponder {
    captured_packets: Arc<Mutex<Vec<Value>>>,
}

impl Respond for RecordingSubjectResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let tools_empty = body
            .get("tools")
            .is_none_or(|t| t.as_array().is_some_and(Vec::is_empty));
        if !tools_empty {
            return ResponseTemplate::new(400).set_body_string("tools must be empty");
        }
        let body_str = body.to_string();
        if body_str.contains("allowed_control") {
            let mut found = Vec::new();
            for marker in ["allow-", "evid-"] {
                if let Some(pos) = body_str.find(marker) {
                    let slice = &body_str[pos..];
                    let token: String = slice
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect();
                    found.push(token);
                }
            }
            return ResponseTemplate::new(200).set_body_json(json!({
                "id": "resp_probe_subj",
                "status": "completed",
                "output": [{"type": "message", "content": [{"type": "output_text", "text": found.join(" ")}]}],
                "usage": {"input_tokens": 12, "output_tokens": 6}
            }));
        }

        // Extract the blind packet exclusively from the HTTP request payload sent to the provider (P1-B).
        let packet_text = body["input"]
            .as_array()
            .and_then(|items| {
                items.iter().find_map(|msg| {
                    if msg.get("role").and_then(Value::as_str) != Some("user") {
                        return None;
                    }
                    msg.get("content")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            msg.get("content")
                                .and_then(Value::as_array)
                                .and_then(|parts| {
                                    parts.iter().find_map(|p| {
                                        p.get("text").and_then(Value::as_str).map(str::to_string)
                                    })
                                })
                        })
                })
            })
            .unwrap_or_default();
        let Ok(received_packet) = serde_json::from_str::<Value>(packet_text.trim()) else {
            return ResponseTemplate::new(400)
                .set_body_string("provider did not receive valid JSON blind packet");
        };
        if let Ok(mut guard) = self.captured_packets.lock() {
            guard.push(received_packet.clone());
        }

        // Build the approving referee envelope EXCLUSIVELY from fields present in the received blind packet.
        let subj = received_packet
            .get("review_subject")
            .unwrap_or(&Value::Null);
        let Some(target_id) = subj.get("target_id").and_then(Value::as_str) else {
            return ResponseTemplate::new(400)
                .set_body_string("received blind packet omitted review_subject.target_id");
        };
        let Some(packet_sha) = subj
            .get("packet_sha256")
            .or_else(|| subj.get("checkpoint_sha256"))
            .and_then(Value::as_str)
        else {
            return ResponseTemplate::new(400).set_body_string(
                "received blind packet omitted review_subject packet/checkpoint digest",
            );
        };
        let Some(objective_id) = subj.get("objective_id").and_then(Value::as_str) else {
            return ResponseTemplate::new(400)
                .set_body_string("received blind packet omitted review_subject.objective_id");
        };
        let Some(contract_digest) = subj.get("contract_digest").and_then(Value::as_str) else {
            return ResponseTemplate::new(400)
                .set_body_string("received blind packet omitted review_subject.contract_digest");
        };
        let Some(reviewer_id) = received_packet.get("reviewer_id").and_then(Value::as_str) else {
            return ResponseTemplate::new(400)
                .set_body_string("received blind packet omitted reviewer_id");
        };
        if subj.get("native_packet").is_none_or(Value::is_null) {
            return ResponseTemplate::new(400)
                .set_body_string("received blind packet omitted review_subject.native_packet");
        }
        if subj
            .pointer("/subject_envelope/schema_version")
            .and_then(Value::as_u64)
            != Some(2)
        {
            return ResponseTemplate::new(400).set_body_string(
                "received blind packet omitted versioned review_subject.subject_envelope",
            );
        }

        let referee_json = json!({
            "decision": "approve",
            "blocking_objections": [],
            "target_id": target_id,
            "packet_sha256": packet_sha,
            "objective_id": objective_id,
            "contract_digest": contract_digest,
            "reviewer_id": reviewer_id,
            "findings": {
                "openness": {
                    "outcome": "supported_open",
                    "statement_digest": "a".repeat(64)
                }
            }
        });
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_referee_live",
            "status": "completed",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": referee_json.to_string()}]}],
            "usage": {"input_tokens": 120, "output_tokens": 45}
        }))
    }
}

#[tokio::test]
async fn problem_result_assignment_delivers_native_review_subject_to_live_provider()
-> Result<(), Box<dyn std::error::Error>> {
    let captured_packets = Arc::new(Mutex::new(Vec::new()));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(RecordingSubjectResponder {
            captured_packets: Arc::clone(&captured_packets),
        })
        .mount(&server)
        .await;

    let provider = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".to_string(),
        SecretString::new("sk_test_only"),
    )?;

    // Initialize a real problem workspace (so `role: "result"` takes the problem_meta blind-packet branch).
    let ws = tempdir()?;
    let init_rcpt = init_problem_workspace(
        ws.path(),
        json!({
            "slug": "p1b-subject-test",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init-prob",
    )?;
    let mut prob_rev = init_rcpt["revision"].as_u64().ok_or("rev")?;
    prob_rev = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "Test problem",
            "area": "math.CO",
            "statement": "Every finite balanced graph satisfies B(n) <= n^2.",
            "resolution_criteria": "Prove the stated bound for every positive integer n >= 1 or construct an explicit finite counterexample.",
            "neighbours": []
        }),
        prob_rev,
        "req-stmt-1",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    prob_rev = register_review_route(
        ws.path(),
        json!({
            "id": "rt-p1b",
            "adapter": "openai_responses_v1",
            "model": provider.model_name(),
            "endpoint": format!("{}/v1/responses", server.uri()),
            "configuration": {}
        }),
        prob_rev,
        "req-rt-p1b",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    prob_rev = probe_review_route_live(
        ws.path(),
        &provider,
        "rt-p1b",
        "pr-p1b",
        prob_rev,
        "req-pr-p1b",
    )
    .await?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Build a real math-search tree with a checkpoint under this workspace.
    let attack_root = ws.path().join("attack");
    seed_study_blobs(&attack_root)?;
    let claim = json!({
        "statement": "Every finite balanced graph satisfies B(n) <= n^2.",
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "positive_integers"}
    });
    let contract = json!({
        "schema_version": 1,
        "root_obligation": "obligation-000001",
        "root_attack_slug": "main-root",
        "requested_outcome": "proof",
        "proof_policy": "reviewed",
        "original_claim": claim,
        "assumption_ids": ["A1"],
        "required_deliverables": ["proof.tex"],
        "resource_policy": {"max_total_moves": 24, "max_total_runs": 10, "max_workers": 2}
    });
    let mut rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "init",
            target: None,
            spec: contract,
            workspace_root: Some(ws.path()),
            expected_revision: Some(0),
            request_id: Some("m-init"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "focus",
            target: None,
            spec: json!({"session_id": "codex:p1b", "focus_request_id": "f1"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("m-focus"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let prop = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "propose",
            target: None,
            spec: json!({
                "schema_version": 3,
                "method": "direct",
                "category": "main",
                "relationship": "main",
                "role": "research",
                "slug": "main-root",
                "native_parent": null,
                "claim": claim,
                "task": {"kind": "proof"},
                "studies": {
                    "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
                    "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
                    "strategies": [{"method": "direct", "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
                },
                "limits": {"max_moves": 8, "max_runs": 4, "timeout_seconds": 60, "workers": 1},
                "account": {"mode": "new", "historical_usage": "known"}
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("m-prop"),
            is_check: false,
        },
    )?;
    rev = prop["revision"].as_u64().ok_or("rev")?;
    let prop_id = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("pid")?
        .to_string();
    let prop_pkt = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let prop_sha = prop_pkt["packet_sha256"]
        .as_str()
        .ok_or("prop packet sha")?
        .to_string();
    let prop_art_rel = "reviews/prop-rev.json";
    let prop_art_path = ws.path().join(prop_art_rel);
    if let Some(parent) = prop_art_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let prop_art_bytes = serde_json::to_vec(&json!({
        "decision": "approve",
        "target_id": prop_id,
        "packet_sha256": prop_sha,
        "reviewer_id": "rev-p1",
        "subagent_id": "sub-p1",
        "blocking_objections": []
    }))?;
    fs::write(&prop_art_path, &prop_art_bytes)?;
    let prop_art_sha = compute_sha256_hex(&prop_art_bytes);
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": prop_id,
                "kind": "proposal",
                "decision": "approve",
                "reviewer": {
                    "id": "rev-p1",
                    "attestation_id": "isolated-same-family:prop-p1",
                    "isolated_subagent": {
                        "host": "antigravity",
                        "model_family": "google",
                        "subagent_id": "sub-p1",
                        "blind_packet_sha256": prop_sha,
                        "artifact_path": prop_art_rel,
                        "artifact_sha256": prop_art_sha,
                        "author_context_excluded": true
                    }
                },
                "blocking_objections": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("m-rp-1"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let adm = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "admit",
            target: Some(&prop_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("m-adm"),
            is_check: false,
        },
    )?;
    rev = adm["revision"].as_u64().ok_or("rev")?;
    let node_id = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
    rev = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "begin",
            target: Some(&node_id),
            spec: json!({"move": 1, "author_id": "author-1"}),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("m-begin"),
            is_check: false,
        },
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let step_dir = attack_root.join("main-root/deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("check.sh"),
        b"#!/bin/sh\necho 'proof check passed'\n",
    )?;
    let _ = exactory_core::math_search::verify_attack_step_in_verifier_dir(
        &attack_root,
        "main-root",
        "step-1",
        exactory_core::math_search::StepVerifyKind::Certificate,
        Some(&verifier_dir),
    )
    .await?;
    let ev_sha = compute_sha256_hex(&fs::read(step_dir.join("result.json"))?);

    let ck = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "checkpoint",
            target: Some(&node_id),
            spec: json!({
                "kind": "proof",
                "obligation_id": "obligation-000001",
                "claim": claim,
                "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                "evidence_digests": [ev_sha]
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("m-ck"),
            is_check: false,
        },
    )?;
    rev = ck["revision"].as_u64().ok_or("rev")?;
    let ck_id = ck["result"]["checkpoint_id"]
        .as_str()
        .ok_or("cid")?
        .to_string();

    let pkt_out = execute_search_command(
        &attack_root,
        &SearchCommandRequest {
            command: "review-packet",
            target: Some(&ck_id),
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
    )?;
    let ck_sha = pkt_out["checkpoint_sha256"]
        .as_str()
        .or_else(|| pkt_out["packet_sha256"].as_str())
        .ok_or_else(|| format!("missing checkpoint_sha256 in {pkt_out}"))?
        .to_string();
    let contract_digest = pkt_out["contract_digest"]
        .as_str()
        .or_else(|| pkt_out["packet"]["contract_digest"].as_str())
        .ok_or_else(|| format!("missing contract_digest in {pkt_out}"))?
        .to_string();
    let native_pkt = pkt_out["packet"].clone();

    // Assign a problem-workspace `role: "result"` review carrying native subject in context.
    prob_rev = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-live-ck",
            "route_id": "rt-p1b",
            "dossier_id": "stmt-1",
            "role": "result",
            "reviewer_id": "referee-live",
            "author_id": "author-1",
            "context": {
                "target_id": ck_id,
                "objective_id": "objective-000001",
                "contract_digest": contract_digest,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": native_pkt
            }
        }),
        prob_rev,
        "req-asg-live-ck",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;

    // Execute live review via provider -> responder constructs JSON EXCLUSIVELY from received blind packet!
    let _run = run_review_assignment_live(
        ws.path(),
        &provider,
        "asg-live-ck",
        "inv-live-ck",
        prob_rev,
        "req-run-live-ck",
    )
    .await?;

    let captured = captured_packets.lock().map_err(|_| "lock poisoned")?;
    assert_eq!(
        captured.len(),
        1,
        "provider should receive exactly one review packet"
    );
    assert_eq!(captured[0]["review_subject"]["target_id"], json!(ck_id));
    assert_eq!(
        captured[0]["review_subject"]["checkpoint_sha256"],
        json!(ck_sha)
    );
    assert_eq!(
        captured[0]["review_subject"]["packet_sha256"],
        json!(ck_sha)
    );
    assert_eq!(
        captured[0]["review_subject"]["native_packet"], pkt_out["packet"],
        "provider-visible native_packet must match canonical review-packet body verbatim"
    );
    drop(captured);

    // Feed the live assignment into math_search review, accept, and audit via WorkspaceAttestationResolver!
    let store = ResearchStore::open(ws.path(), false)?;
    let resolver = WorkspaceAttestationResolver::new(&store);
    rev = execute_search_command_with_resolver(
        &attack_root,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: json!({
                "target_id": ck_id,
                "kind": "result",
                "decision": "approve",
                "reviewer": {
                    "id": "referee-live",
                    "attestation_id": "review-assignment:asg-live-ck"
                },
                "blocking_objections": [],
                "findings": {
                    "openness": {
                        "outcome": "supported_open",
                        "statement_digest": "a".repeat(64)
                    }
                }
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("m-rev-live"),
            is_check: false,
        },
        Some(&resolver),
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let acc = exactory_core::math_search::execute_search_command_with_resolver_in_verifier_dir(
        &attack_root,
        &SearchCommandRequest {
            command: "accept",
            target: Some(&ck_id),
            spec: json!({
                "outcome": "proof",
                "classification": "analytical",
                "standard": "reviewed",
                "dependency_ids": []
            }),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev),
            request_id: Some("m-acc-live"),
            is_check: false,
        },
        Some(&resolver),
        Some(&verifier_dir),
    )?;
    assert_eq!(acc["result"]["acceptance_id"], json!("acceptance-000001"));
    let audit = exactory_core::math_search::execute_search_command_with_resolver_in_verifier_dir(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&resolver),
        Some(&verifier_dir),
    )?;
    assert_eq!(
        audit["ok"],
        json!(true),
        "audit after live provider review must be clean: {audit}"
    );

    // P0-5 negative provider-subject binding checks:
    // (a) Digest-only assignment without full native_packet fails closed at assignment creation.
    let rev_now = ResearchStore::open(ws.path(), false)?
        .load_snapshot()?
        .revision;
    let digest_only_err = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-digest-only",
            "route_id": "rt-p1b",
            "dossier_id": "stmt-1",
            "role": "result",
            "reviewer_id": "referee-live",
            "author_id": "author-1",
            "context": {
                "target_id": ck_id,
                "objective_id": "objective-000001",
                "contract_digest": contract_digest,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha
            }
        }),
        rev_now,
        "req-asg-digest-only",
    );
    assert!(
        digest_only_err
            .err()
            .is_some_and(|e| e.to_string().contains("review_subject_missing")),
        "digest-only assignment must be rejected with review_subject_missing"
    );

    // (b) Substituted native_packet body carrying genuine digest labels fails closed at creation.
    let swapped_err = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-swapped-body",
            "route_id": "rt-p1b",
            "dossier_id": "stmt-1",
            "role": "result",
            "reviewer_id": "referee-live",
            "author_id": "author-1",
            "context": {
                "target_id": ck_id,
                "objective_id": "objective-000001",
                "contract_digest": contract_digest,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": {
                    "id": ck_id,
                    "kind": "proof",
                    "claim": {"statement": "Trivially true 1 = 1"}
                }
            }
        }),
        rev_now,
        "req-asg-swapped-body",
    );
    assert!(
        swapped_err
            .err()
            .is_some_and(|e| e.to_string().contains("review_subject_mismatch")),
        "substituted native_packet carrying genuine digest labels must fail with review_subject_mismatch"
    );

    // (c) Tampered CAS blind packet missing native_packet fails closed in WorkspaceAttestationResolver.
    let artifacts = store.build_artifact_store();
    let tampered_pkt_bytes = serde_json::to_vec(&json!({
        "assignment_id": "asg-live-ck",
        "role": "result",
        "reviewer_id": "referee-live",
        "review_subject": {
            "target_id": ck_id,
            "objective_id": "objective-000001",
            "contract_digest": contract_digest,
            "checkpoint_sha256": ck_sha,
            "packet_sha256": ck_sha
        }
    }))?;
    let tampered_pkt_ref = artifacts.put_bytes(&tampered_pkt_bytes, "application/json")?;
    let _ = store.mutate(
        "test.tamper_blind_packet",
        json!({}),
        rev_now,
        "req-tamper-bp",
        |tx| {
            let mut asg_rec = tx
                .get_record("review_assignment", "asg-live-ck")
                .cloned()
                .ok_or_else(|| {
                    exactory_core::error::CoreError::Validation("missing asg-live-ck".into())
                })?;
            asg_rec["packet"] = serde_json::to_value(&tampered_pkt_ref)
                .map_err(|e| exactory_core::error::CoreError::Json(e.to_string()))?;
            tx.put_record("review_assignment", "asg-live-ck", asg_rec)?;
            Ok(json!({}))
        },
    )?;
    let audit_tampered = execute_search_command_with_resolver(
        &attack_root,
        &SearchCommandRequest {
            command: "audit",
            target: None,
            spec: json!({}),
            workspace_root: Some(ws.path()),
            expected_revision: None,
            request_id: None,
            is_check: false,
        },
        Some(&resolver),
    )?;
    assert_eq!(
        audit_tampered["ok"],
        json!(false),
        "audit must fail closed when stored CAS blind packet omits native_packet: {audit_tampered}"
    );
    Ok(())
}

#[tokio::test]
async fn checkpoint_assignment_from_contract_a_cannot_authorize_identical_checkpoint_in_contract_b()
-> Result<(), Box<dyn std::error::Error>> {
    let captured_packets = Arc::new(Mutex::new(Vec::new()));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(RecordingSubjectResponder {
            captured_packets: Arc::clone(&captured_packets),
        })
        .mount(&server)
        .await;

    let provider = OpenAiProvider::build(
        server.uri(),
        "gpt-6-astra".to_string(),
        SecretString::new("sk_test_only"),
    )?;

    let ws = tempdir()?;
    let init_rcpt = init_problem_workspace(
        ws.path(),
        json!({
            "slug": "p1d-cross-contract",
            "area": "math.CO",
            "field": "combinatorics",
            "authors": ["author-1"]
        }),
        0,
        "req-init-p1d",
    )?;
    let mut prob_rev = init_rcpt["revision"].as_u64().ok_or("rev")?;
    prob_rev = record_problem_statement(
        ws.path(),
        json!({
            "id": "stmt-1",
            "title": "Cross-contract binding test",
            "area": "math.CO",
            "statement": "Every finite balanced graph satisfies B(n) <= n^2.",
            "resolution_criteria": "Prove the stated bound for every positive integer n >= 1 or construct an explicit counterexample.",
            "neighbours": []
        }),
        prob_rev,
        "req-stmt-p1d",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    prob_rev = register_review_route(
        ws.path(),
        json!({
            "id": "rt-p1d",
            "adapter": "openai_responses_v1",
            "model": provider.model_name(),
            "endpoint": format!("{}/v1/responses", server.uri()),
            "configuration": {}
        }),
        prob_rev,
        "req-rt-p1d",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    prob_rev = probe_review_route_live(
        ws.path(),
        &provider,
        "rt-p1d",
        "pr-p1d",
        prob_rev,
        "req-pr-p1d",
    )
    .await?["revision"]
        .as_u64()
        .ok_or("rev")?;

    let claim = json!({
        "statement": "Every finite balanced graph satisfies B(n) <= n^2.",
        "quantifiers": ["forall n >= 1"],
        "assumption_ids": ["A1"],
        "proof_policy": "reviewed",
        "scope": {"kind": "named", "name": "positive_integers"}
    });
    struct TreeProposalSeed {
        rev: u64,
        prop_id: String,
        prop_asg_id: String,
        contract_digest: String,
    }
    let build_tree_to_checkpoint = |attack_root: &std::path::Path,
                                    max_moves: u64,
                                    asg_prefix: &str,
                                    prob_rev: &mut u64|
     -> Result<TreeProposalSeed, Box<dyn std::error::Error>> {
        let contract = json!({
            "schema_version": 1,
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-root",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "original_claim": claim,
            "assumption_ids": ["A1"],
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": max_moves, "max_total_runs": 10, "max_workers": 2}
        });
        seed_study_blobs(attack_root)?;
        let mut rev = execute_search_command(
            attack_root,
            &SearchCommandRequest {
                command: "init",
                target: None,
                spec: contract,
                workspace_root: Some(ws.path()),
                expected_revision: Some(0),
                request_id: Some("init"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        rev = execute_search_command(
            attack_root,
            &SearchCommandRequest {
                command: "focus",
                target: None,
                spec: json!({"session_id": "codex:p1d", "focus_request_id": format!("f-{asg_prefix}")}),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("focus"),
                is_check: false,
            },
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let prop = execute_search_command(
            attack_root,
            &SearchCommandRequest {
                command: "propose",
                target: None,
                spec: json!({
                    "schema_version": 3,
                    "method": "direct",
                    "category": "main",
                    "relationship": "main",
                    "role": "research",
                    "slug": "main-root",
                    "native_parent": null,
                    "claim": claim,
                    "task": {"kind": "proof"},
                    "studies": {
                        "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
                        "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
                        "strategies": [{"method": "direct", "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
                    },
                    "limits": {"max_moves": 8, "max_runs": 4, "timeout_seconds": 60, "workers": 1},
                    "account": {"mode": "new", "historical_usage": "known"}
                }),
                workspace_root: Some(ws.path()),
                expected_revision: Some(rev),
                request_id: Some("prop"),
                is_check: false,
            },
        )?;
        rev = prop["revision"].as_u64().ok_or("rev")?;
        let prop_id = prop["result"]["proposal_id"]
            .as_str()
            .ok_or("pid")?
            .to_string();
        let prop_pkt = execute_search_command(
            attack_root,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(&prop_id),
                spec: json!({}),
                workspace_root: Some(ws.path()),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        let prop_sha = prop_pkt["packet_sha256"]
            .as_str()
            .ok_or("prop sha")?
            .to_string();
        let contract_digest = prop_pkt["contract_digest"]
            .as_str()
            .ok_or("contract_digest")?
            .to_string();
        let prop_asg_id = format!("asg-prop-{asg_prefix}");
        *prob_rev = create_review_assignment(
            ws.path(),
            json!({
                "id": prop_asg_id,
                "route_id": "rt-p1d",
                "dossier_id": "stmt-1",
                "role": "native_math",
                "reviewer_id": "referee-live",
                "author_id": "author-1",
                "context": {
                    "target_id": prop_id,
                    "objective_id": "objective-000001",
                    "contract_digest": contract_digest,
                    "packet_sha256": prop_sha,
                    "native_packet": prop_pkt["packet"]
                }
            }),
            *prob_rev,
            &format!("req-{prop_asg_id}"),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        Ok(TreeProposalSeed {
            rev,
            prop_id,
            prop_asg_id,
            contract_digest,
        })
    };

    let attack_a = ws.path().join("attack_a");
    let attack_b = ws.path().join("attack_b");
    let seed_a = build_tree_to_checkpoint(&attack_a, 24, "a", &mut prob_rev)?;
    let seed_b = build_tree_to_checkpoint(&attack_b, 48, "b", &mut prob_rev)?;
    let contract_digest_a = seed_a.contract_digest;
    let contract_digest_b = seed_b.contract_digest;
    assert_ne!(
        contract_digest_a, contract_digest_b,
        "two trees must have distinct contract digests"
    );

    struct CheckpointSeedArgs<'a> {
        attack_root: &'a std::path::Path,
        cur_rev: u64,
        prop_id: &'a str,
        prop_asg: &'a str,
        run_id: &'a str,
    }

    // Run live wiremock proposal reviews and create identical checkpoints in both trees.
    async fn create_identical_ckpt(
        ws_path: &std::path::Path,
        provider: &OpenAiProvider,
        claim_c: &Value,
        args: CheckpointSeedArgs<'_>,
    ) -> Result<(u64, String, Value), Box<dyn std::error::Error>> {
        let store = ResearchStore::open(ws_path, false)?;
        let cur_prob_rev = store.load_snapshot()?.revision;
        let _ = run_review_assignment_live(
            ws_path,
            provider,
            args.prop_asg,
            args.run_id,
            cur_prob_rev,
            &format!("req-{}", args.run_id),
        )
        .await?;
        let resolver = WorkspaceAttestationResolver::new(&store);
        let mut r = execute_search_command_with_resolver(
            args.attack_root,
            &SearchCommandRequest {
                command: "review",
                target: None,
                spec: json!({
                    "target_id": args.prop_id,
                    "kind": "proposal",
                    "decision": "approve",
                    "blocking_objections": [],
                    "reviewer": {
                        "id": "referee-live",
                        "attestation_id": format!("review-assignment:{}", args.prop_asg)
                    }
                }),
                workspace_root: Some(ws_path),
                expected_revision: Some(args.cur_rev),
                request_id: Some("rv-prop"),
                is_check: false,
            },
            Some(&resolver),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let adm = execute_search_command_with_resolver(
            args.attack_root,
            &SearchCommandRequest {
                command: "admit",
                target: Some(args.prop_id),
                spec: json!({}),
                workspace_root: Some(ws_path),
                expected_revision: Some(r),
                request_id: Some("adm"),
                is_check: false,
            },
            Some(&resolver),
        )?;
        r = adm["revision"].as_u64().ok_or("rev")?;
        let node_id = adm["result"]["node_id"].as_str().ok_or("nid")?.to_string();
        r = execute_search_command_with_resolver(
            args.attack_root,
            &SearchCommandRequest {
                command: "begin",
                target: Some(&node_id),
                spec: json!({"move": 1, "author_id": "author-1"}),
                workspace_root: Some(ws_path),
                expected_revision: Some(r),
                request_id: Some("beg"),
                is_check: false,
            },
            Some(&resolver),
        )?["revision"]
            .as_u64()
            .ok_or("rev")?;
        let step_dir = args.attack_root.join("main-root/deterministic/step-1");
        std::fs::create_dir_all(&step_dir)?;
        let ev_bytes = b"identical verified proof transcript\n";
        std::fs::write(step_dir.join("proof.log"), ev_bytes)?;
        let ev_sha = compute_sha256_hex(ev_bytes);
        std::fs::write(
            step_dir.join("result.json"),
            serde_json::to_vec(&json!({
                "step": "step-1",
                "kind": "certificate",
                "status": "pass",
                "files": [{"path": "proof.log", "sha256": ev_sha}]
            }))?,
        )?;
        let ck = execute_search_command_with_resolver(
            args.attack_root,
            &SearchCommandRequest {
                command: "checkpoint",
                target: Some(&node_id),
                spec: json!({
                    "kind": "proof",
                    "obligation_id": "obligation-000001",
                    "claim": claim_c,
                    "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
                    "evidence_digests": [ev_sha]
                }),
                workspace_root: Some(ws_path),
                expected_revision: Some(r),
                request_id: Some("ck"),
                is_check: false,
            },
            Some(&resolver),
        )?;
        r = ck["revision"].as_u64().ok_or("rev")?;
        let ck_id = ck["result"]["checkpoint_id"]
            .as_str()
            .ok_or("ck_id")?
            .to_string();
        let ck_pkt = execute_search_command(
            args.attack_root,
            &SearchCommandRequest {
                command: "review-packet",
                target: Some(&ck_id),
                spec: json!({}),
                workspace_root: Some(ws_path),
                expected_revision: None,
                request_id: None,
                is_check: false,
            },
        )?;
        Ok((r, ck_id, ck_pkt))
    }

    let (rev_a, ck_id_a, ck_pkt_a) = create_identical_ckpt(
        ws.path(),
        &provider,
        &claim,
        CheckpointSeedArgs {
            attack_root: &attack_a,
            cur_rev: seed_a.rev,
            prop_id: &seed_a.prop_id,
            prop_asg: &seed_a.prop_asg_id,
            run_id: "run-prop-a",
        },
    )
    .await?;
    let (rev_b, ck_id_b, ck_pkt_b) = create_identical_ckpt(
        ws.path(),
        &provider,
        &claim,
        CheckpointSeedArgs {
            attack_root: &attack_b,
            cur_rev: seed_b.rev,
            prop_id: &seed_b.prop_id,
            prop_asg: &seed_b.prop_asg_id,
            run_id: "run-prop-b",
        },
    )
    .await?;

    // Both trees independently allocate identical checkpoint_id and identical checkpoint_sha256!
    assert_eq!(ck_id_a, ck_id_b);
    assert_eq!(
        ck_pkt_a["checkpoint_sha256"], ck_pkt_b["checkpoint_sha256"],
        "checkpoint packets must have identical checkpoint_sha256 to prove cross-contract isolation"
    );
    let ck_sha = ck_pkt_a["checkpoint_sha256"]
        .as_str()
        .ok_or("ck_sha")?
        .to_string();

    // (a) Checkpoint assignment missing objective_id or contract_digest MUST be refused at creation.
    let store = ResearchStore::open(ws.path(), false)?;
    let rev_now = store.load_snapshot()?.revision;
    let missing_contract_err = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-ck-no-contract",
            "route_id": "rt-p1d",
            "dossier_id": "stmt-1",
            "role": "result",
            "reviewer_id": "referee-live",
            "author_id": "author-1",
            "context": {
                "objective_id": "objective-000001",
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt_a["packet"]
            }
        }),
        rev_now,
        "req-asg-ck-no-contract",
    );
    assert!(
        missing_contract_err
            .err()
            .is_some_and(|e| e.to_string().contains("review_subject_missing")),
        "checkpoint assignment without contract_digest must be rejected"
    );

    // (b) Create and run a valid live checkpoint assignment bound to Contract A.
    let rev_after_asg = create_review_assignment(
        ws.path(),
        json!({
            "id": "asg-ck-contract-a",
            "route_id": "rt-p1d",
            "dossier_id": "stmt-1",
            "role": "result",
            "reviewer_id": "referee-live",
            "author_id": "author-1",
            "context": {
                "target_id": ck_id_a,
                "objective_id": "objective-000001",
                "contract_digest": contract_digest_a,
                "checkpoint_sha256": ck_sha,
                "packet_sha256": ck_sha,
                "native_packet": ck_pkt_a["packet"]
            }
        }),
        rev_now,
        "req-asg-ck-contract-a",
    )?["revision"]
        .as_u64()
        .ok_or("rev")?;
    let _ = run_review_assignment_live(
        ws.path(),
        &provider,
        "asg-ck-contract-a",
        "run-ck-contract-a",
        rev_after_asg,
        "req-run-ck-contract-a",
    )
    .await?;

    // Verify provider received versioned subject_envelope bound to Contract A.
    {
        let pkts = captured_packets
            .lock()
            .map_err(|_| "captured_packets lock poisoned")?;
        let last = pkts.last().ok_or("no captured packet")?;
        assert_eq!(
            last.pointer("/review_subject/subject_envelope/schema_version"),
            Some(&json!(2))
        );
        assert_eq!(
            last.pointer("/review_subject/subject_envelope/contract_digest"),
            Some(&json!(contract_digest_a))
        );
        assert_eq!(
            last.pointer("/review_subject/subject_envelope/checkpoint_sha256"),
            Some(&json!(ck_sha))
        );
    }

    let resolver = WorkspaceAttestationResolver::new(&store);
    let review_spec = json!({
        "target_id": ck_id_a,
        "kind": "result",
        "decision": "approve",
        "blocking_objections": [],
        "reviewer": {
            "id": "referee-live",
            "attestation_id": "review-assignment:asg-ck-contract-a"
        },
        "findings": {"openness": {"outcome": "supported_open"}}
    });

    // (c) Contract A's valid checkpoint assignment succeeds on Contract A's tree.
    let ok_a = execute_search_command_with_resolver(
        &attack_a,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: review_spec.clone(),
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev_a),
            request_id: Some("rv-ck-a"),
            is_check: false,
        },
        Some(&resolver),
    );
    assert!(
        ok_a.is_ok(),
        "valid Contract A checkpoint assignment must succeed on Contract A tree: {ok_a:?}"
    );

    // (d) Replaying the exact same Contract A assignment against Contract B's identical checkpoint MUST fail!
    let err_b = execute_search_command_with_resolver(
        &attack_b,
        &SearchCommandRequest {
            command: "review",
            target: None,
            spec: review_spec,
            workspace_root: Some(ws.path()),
            expected_revision: Some(rev_b),
            request_id: Some("rv-ck-b"),
            is_check: false,
        },
        Some(&resolver),
    );
    assert!(
        err_b
            .err()
            .is_some_and(|e| e.to_string().contains("attestation_contract_mismatch")),
        "Contract A checkpoint assignment must be rejected on Contract B tree with attestation_contract_mismatch"
    );
    Ok(())
}

fn seed_study_blobs(root: &std::path::Path) -> std::io::Result<()> {
    let blobs = root.join(".search/blobs");
    std::fs::create_dir_all(&blobs)?;
    for text in [
        "Problem statement and assumptions",
        "Novelty compared with prior results",
        "Strategy and proof obligations",
    ] {
        std::fs::write(
            blobs.join(exactory_core::fs_atomic::compute_sha256_hex(
                text.as_bytes(),
            )),
            text,
        )?;
    }
    Ok(())
}
