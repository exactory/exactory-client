use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::math_search::{
    SearchCommandRequest, StepVerifyKind, TaskAction, add_journal_move, check_attack_unit,
    classify_lean_axioms, compute_attack_budget, compute_attack_status, compute_claim_identity,
    execute_search_command, finish_attack, init_attack, is_native_attempt_resolved,
    manage_attack_task, plan_attack, rank_attack, stall_attack, verify_attack_step_in_verifier_dir,
};
use exactory_core::problem::{
    init_problem_workspace, record_problem_attempt, record_problem_statement,
};
use exactory_core::review::{
    EXCLUDED_SOURCES, create_review_assignment, record_review_run, record_route_probe,
    register_review_route,
};
use exactory_core::store::ResearchStore;
use serde_json::{Value, json};
use tempfile::tempdir;

fn make_claim(statement: &str, scope: Value, policy: &str) -> Value {
    json!({
        "statement": statement,
        "quantifiers": ["forall n >= 5"],
        "assumption_ids": ["A1"],
        "proof_policy": policy,
        "scope": scope
    })
}

fn make_proposal(
    method: &str,
    category: &str,
    claim: Value,
    slug: &str,
    native_parent: Option<&str>,
) -> Value {
    json!({
        "schema_version": 3,
        "method": method,
        "category": category,
        "relationship": category,
        "role": "research",
        "slug": slug,
        "native_parent": native_parent,
        "claim": claim,
        "task": {"kind": "proof"},
        "studies": {
            "problem": exactory_core::fs_atomic::compute_sha256_hex(b"Problem statement and assumptions"),
            "novelty": exactory_core::fs_atomic::compute_sha256_hex(b"Novelty compared with prior results"),
            "strategies": [{"method": method, "digest": exactory_core::fs_atomic::compute_sha256_hex(b"Strategy and proof obligations")}]
        },
        "limits": {"max_moves": 12, "max_runs": 10, "timeout_seconds": 120, "workers": 1},
        "account": {"mode": "new", "historical_usage": "known"}
    })
}

fn make_review(
    target_id: &str,
    kind: &str,
    reviewer: &str,
    openness_outcome: Option<&str>,
) -> Value {
    let mut findings = json!({
        "statement": "ok",
        "assumptions": "ok",
        "scope": "ok",
        "dependencies": "ok",
        "policy": "ok"
    });
    if let Some(out) = openness_outcome {
        findings["openness"] = json!({"outcome": out, "statement_digest": "d".repeat(64)});
    }
    json!({
        "target_id": target_id,
        "kind": kind,
        "decision": "approve",
        "blocking_objections": [],
        "reviewer": {
            "id": reviewer,
            "attestation_id": format!("review-assignment:asg-{reviewer}")
        },
        "findings": findings
    })
}

#[tokio::test]
async fn exercises_native_attack_harness_nesting_journal_certificate_and_units()
-> Result<(), Box<dyn std::error::Error>> {
    // Lean axiom classifier exact boundaries.
    assert_eq!(
        classify_lean_axioms(&[
            "propext".into(),
            "Classical.choice".into(),
            "Quot.sound".into()
        ]),
        "pass"
    );
    assert_eq!(
        classify_lean_axioms(&["Lean.ofReduceBool".into()]),
        "evidence"
    );
    assert_eq!(
        classify_lean_axioms(&["Foo._native.native_decide.ax_1".into()]),
        "evidence"
    );
    assert_eq!(classify_lean_axioms(&["sorryAx".into()]), "fail");
    assert_eq!(classify_lean_axioms(&["MyCustomAxiom".into()]), "fail");

    // Claim identity normalizes assumption order and open integer intervals.
    let c_open = make_claim(
        "P(n)",
        json!({"kind": "integer_interval", "lower": 4, "upper": 10, "lower_inclusive": false, "upper_inclusive": false}),
        "reviewed",
    );
    let c_closed = make_claim(
        "P(n)",
        json!({"kind": "integer_interval", "lower": 5, "upper": 9, "lower_inclusive": true, "upper_inclusive": true}),
        "reviewed",
    );
    assert_eq!(
        compute_claim_identity(&c_open)?,
        compute_claim_identity(&c_closed)?
    );

    let tmp = tempdir()?;
    let root = tmp.path().join("attack");
    init_attack(&root, "root-prob", None)?;
    init_attack(&root, "child-case", Some("root-prob"))?;
    // Multi-level native nesting (grandchild) is supported up to MAX_NATIVE_NESTING_DEPTH.
    init_attack(&root, "grand-child", Some("child-case"))?;

    // Parent cannot finish while child or grandchild lacks units/FINISHED.json.
    let root_dir = root.join("root-prob");
    std::fs::write(root_dir.join("study/problem.md"), "problem study notes")?;
    std::fs::write(root_dir.join("novelty.md"), "novelty notes")?;
    assert!(
        finish_attack(&root, "root-prob")
            .err()
            .is_some_and(|e| e.to_string().contains("unfinished_children"))
    );

    // Finish grandchild and child in stage 3 (solved-in-literature).
    let grand_dir = root.join("grand-child");
    std::fs::write(grand_dir.join("study/problem.md"), "grandchild study")?;
    std::fs::write(grand_dir.join("novelty.md"), "grandchild novelty")?;
    finish_attack(&root, "grand-child")?;
    let child_dir = root.join("child-case");
    std::fs::write(child_dir.join("study/problem.md"), "child study")?;
    std::fs::write(child_dir.join("novelty.md"), "child novelty")?;
    finish_attack(&root, "child-case")?;

    // Set up problem, preconditions, plan (drops "no", puts "yes" before "unknown"), rank, study.
    std::fs::write(
        root_dir.join("problem.json"),
        serde_json::to_vec(&json!({
            "claim": "Every graph in G has property P.",
            "quadruple": {"statement": "Every graph in G has property P.", "stage": "attack", "direction": "true", "mode": "existence"},
            "shape": {"size": "finite"},
            "known": []
        }))?,
    )?;
    std::fs::write(
        root_dir.join("preconditions.json"),
        serde_json::to_vec(&json!({
            "strategies": [
                {"name": "zeta-unknown", "verdict": "unknown", "entries": ["e1"]},
                {"name": "alpha-yes", "verdict": "yes", "entries": ["e1"], "costs": ["bound_quality"]},
                {"name": "skip-no", "verdict": "no", "entries": ["e1"]}
            ]
        }))?,
    )?;
    let planned = plan_attack(&root, "root-prob")?;
    assert_eq!(planned["openings"][0]["name"], "alpha-yes");
    assert_eq!(planned["openings"][1]["name"], "zeta-unknown");
    assert_eq!(planned["openings"].as_array().map(Vec::len), Some(2));

    std::fs::write(
        root_dir.join("ranking.json"),
        serde_json::to_vec(&json!({
            "order": [
                {"strategy": "alpha-yes", "cites": ["shape.size"]},
                {"strategy": "zeta-unknown", "cites": ["shape.size"]}
            ]
        }))?,
    )?;
    rank_attack(&root, "root-prob")?;
    std::fs::write(root_dir.join("study/alpha-yes.md"), "strategy study")?;

    // Certificate deterministic step verification.
    let step_dir = root_dir.join("deterministic/step-1");
    std::fs::create_dir_all(&step_dir)?;
    std::fs::write(step_dir.join("check.sh"), "#!/bin/sh\necho verified\n")?;
    let verifier_td = tempdir()?;
    let verifier_dir = verifier_td.path().join("verifier");
    let ver = verify_attack_step_in_verifier_dir(
        &root,
        "root-prob",
        "step-1",
        StepVerifyKind::Certificate,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(ver["status"], "pass");

    // Append valid 14-key journal move with closes=true.
    let move_doc = json!({
        "move": 1,
        "pass": 1,
        "walk": "alpha-yes",
        "step_cites": [],
        "costs_paid": ["bound_quality"],
        "strategy": "alpha-yes",
        "entry": "e1",
        "trigger_features": ["shape.size"],
        "action": "apply entropy estimate",
        "steps": ["step-1"],
        "output": "closed bound",
        "failure_signal_fired": false,
        "problem_changed": false,
        "closes": true
    });
    add_journal_move(&root, "root-prob", move_doc)?;
    let bud = compute_attack_budget(&root, "root-prob")?;
    assert_eq!(bud["moves_used"], 1);
    assert_eq!(bud["cashout_due"], true);

    // Tasks add + done + list.
    manage_attack_task(&root, "root-prob", TaskAction::Add("write unit 1".into()))?;
    manage_attack_task(&root, "root-prob", TaskAction::Done(1))?;
    let tasks = manage_attack_task(&root, "root-prob", TaskAction::List)?;
    assert_eq!(tasks["tasks"][0]["done"], true);

    // Stall -> INVENTORY.md, unit.json -> check-unit.json (matching sha256) -> finish.
    stall_attack(&root, "root-prob")?;
    let u1 = root_dir.join("units/1");
    std::fs::create_dir_all(&u1)?;
    let u1_bytes = serde_json::to_vec(&json!({
        "statement": "Every graph in G has property P.",
        "form": "full-proof",
        "evidence": ["step-1"],
        "novelty": "new proof",
        "moves": [1],
        "costs": ["bound_quality"]
    }))?;
    std::fs::write(u1.join("unit.json"), &u1_bytes)?;
    let cu = check_attack_unit(&root, "root-prob", 1)?;
    assert_eq!(cu["unit_sha256"], compute_sha256_hex(&u1_bytes));
    std::fs::write(u1.join("draft.md"), "Complete proof text.")?;
    std::fs::write(u1.join("evaluation.md"), "Checked every step.")?;
    finish_attack(&root, "root-prob")?;
    assert_eq!(
        compute_attack_status(&root, "root-prob")?["stage"],
        "finished (cashed-out)"
    );
    Ok(())
}

#[test]
fn exercises_managed_search_controller_invalidation_closure_and_solver_attempt_bridge()
-> Result<(), Box<dyn std::error::Error>> {
    let prob_ws = tempdir()?;
    let workspace_root = prob_ws.path();
    let attack_root = workspace_root.join("attack");
    seed_study_blobs(&attack_root)?;
    let stmt = "Every 5-regular girth-seven bipartite graph satisfies spectral bound S(G) >= 2 for all finite orders.";
    let root_claim = make_claim(
        stmt,
        json!({"kind": "named", "name": "girth-seven-bound"}),
        "reviewed",
    );

    // Initialize the parent problem workspace and seed verified result review attestations.
    let p_init = init_problem_workspace(
        prob_ws.path(),
        json!({"slug": "g7", "area": "math.CO", "field": "graph theory", "authors": ["author-1"]}),
        0,
        "pi-1",
    )?;
    let mut prev = p_init["revision"].as_u64().ok_or("no prev")?;
    let p_stmt = record_problem_statement(
        prob_ws.path(),
        json!({
            "id": "stmt-1",
            "title": "Girth-Seven Bipartite Spectral Bound",
            "area": "math.CO",
            "statement": stmt,
            "assumption_ids": ["A1"],
            "resolution_criteria": "Provide a complete proof of S(G) >= 2 for all finite 5-regular girth-seven bipartite graphs or exhibit a counterexample.",
            "neighbours": []
        }),
        prev,
        "ps-1",
    )?;
    prev = p_stmt["revision"].as_u64().ok_or("no prev")?;
    let verified_context = json!({
        "input_verified": true,
        "isolation_assurance_tier": "harness_constructed_http_wire",
        "details": {}
    });
    let p_route = register_review_route(
        prob_ws.path(),
        json!({
            "id": "r-main",
            "adapter": "openai_responses_v1",
            "model": "gpt-6-astra",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        prev,
        "pr-route-1",
    )?;
    prev = p_route["revision"].as_u64().ok_or("no prev")?;
    let p_probe = record_route_probe(
        prob_ws.path(),
        json!({
            "id": "probe-1",
            "route_id": "r-main",
            "status": "completed",
            "allowed_control": "a",
            "evidence_control": "e",
            "observed_text": "a e",
            "excluded_sources_checked": EXCLUDED_SOURCES,
            "excluded_controls": [],
            "request": {
                "tools": [],
                "store": false,
                "retention_control": "sent_store_false"
            },
            "context_evidence": verified_context
        }),
        prev,
        "pr-probe-1",
    )?;
    prev = p_probe["revision"].as_u64().ok_or("no prev")?;
    let seed_attested_assignment = |reviewer: &str,
                                    role: &str,
                                    context: Value,
                                    output_json: Value,
                                    prev_rev: u64|
     -> Result<u64, Box<dyn std::error::Error>> {
        let out_bytes = serde_json::to_vec(&output_json)?;
        let review_out_ref = ResearchStore::open(prob_ws.path(), false)?
            .build_artifact_store()
            .put_bytes(&out_bytes, "application/json")?;
        let asg_id = format!("asg-{reviewer}");
        let inv_id = format!("inv-{reviewer}");
        let asg_rcpt = create_review_assignment(
            prob_ws.path(),
            json!({
                "id": asg_id,
                "route_id": "r-main",
                "dossier_id": "stmt-1",
                "role": role,
                "reviewer_id": reviewer,
                "author_id": "author-1",
                "context": context
            }),
            prev_rev,
            &format!("req-{asg_id}"),
        )?;
        let next_rev = asg_rcpt["revision"].as_u64().ok_or("no prev")?;
        let run_rcpt = record_review_run(
            prob_ws.path(),
            json!({
                "id": inv_id,
                "assignment_id": asg_id,
                "status": "completed",
                "output": review_out_ref,
                "usage": {},
                "context_evidence": verified_context
            }),
            next_rev,
            &format!("req-{inv_id}"),
        )?;
        assert_eq!(run_rcpt["result"]["route_id"], "r-main");
        Ok(run_rcpt["revision"].as_u64().ok_or("no prev")?)
    };

    let run_cmd = |cmd: &str,
                   target: Option<&str>,
                   spec: Value,
                   exp: Option<u64>,
                   req: Option<&str>,
                   is_check: bool| {
        execute_search_command(
            &attack_root,
            &SearchCommandRequest {
                command: cmd,
                target,
                spec,
                workspace_root: Some(prob_ws.path()),
                expected_revision: exp,
                request_id: req,
                is_check,
            },
        )
    };

    // Init managed objective.
    let init_res = run_cmd(
        "init",
        None,
        json!({
            "schema_version": 1,
            "original_claim": root_claim,
            "assumption_ids": ["A1"],
            "root_obligation": "obligation-000001",
            "root_attack_slug": "main-attack",
            "requested_outcome": "proof",
            "proof_policy": "reviewed",
            "required_deliverables": ["proof.tex"],
            "resource_policy": {"max_total_moves": 48, "max_total_runs": 48, "max_workers": 2}
        }),
        Some(0),
        Some("req-init"),
        false,
    )?;
    let mut rev = init_res["revision"].as_u64().ok_or("no rev")?;
    assert!(attack_root.join(".search/tree.json").is_file());
    assert!(workspace_root.join(".exactory/math-search.json").is_file());

    // Managed mode blocks unmanaged `init --from`.
    assert!(
        init_attack(&attack_root, "rogue-child", Some("main-attack"))
            .err()
            .is_some_and(|e| e.to_string().contains("admission_required"))
    );

    // --check refused on `propose`, allowed on `pause` (dry-run does not advance revision).
    assert!(
        run_cmd(
            "propose",
            None,
            make_proposal("spectral", "main", root_claim.clone(), "node-a", None),
            Some(rev),
            Some("req-chk-no"),
            true,
        )
        .err()
        .is_some_and(|e| e.to_string().contains("check_unsupported"))
    );
    let dry = run_cmd(
        "pause",
        None,
        json!({"reason": "dry"}),
        Some(rev),
        Some("req-chk-ok"),
        true,
    )?;
    assert_eq!(dry["check"], "accepted");
    assert_eq!(dry["recorded"], false);

    // Focus session on this objective.
    let foc = run_cmd(
        "focus",
        None,
        json!({"session_id": "codex:sess-1", "focus_request_id": "foc-1"}),
        Some(rev),
        Some("req-foc"),
        false,
    )?;
    rev = foc["revision"].as_u64().ok_or("no rev")?;

    // Propose main node, verify standalone needs 2 reviews while main succeeds with 1.
    let prop = run_cmd(
        "propose",
        None,
        make_proposal("spectral", "main", root_claim.clone(), "node-a", None),
        Some(rev),
        Some("req-p1"),
        false,
    )?;
    let prop_id = prop["result"]["proposal_id"]
        .as_str()
        .ok_or("no prop_id")?
        .to_string();
    rev = prop["revision"].as_u64().ok_or("no rev")?;
    assert!(
        run_cmd(
            "admit",
            Some(&prop_id),
            json!({}),
            Some(rev),
            Some("req-adm-early"),
            false
        )
        .is_err()
    );

    let prop_packet = run_cmd(
        "review-packet",
        Some(&prop_id),
        json!({}),
        None,
        None,
        false,
    )?;
    let prop_sha = prop_packet["packet_sha256"]
        .as_str()
        .ok_or("no prop packet_sha256")?
        .to_string();
    prev = seed_attested_assignment(
        "rev-1",
        "native_math",
        json!({"target_id": prop_id, "packet_sha256": prop_sha, "native_packet": prop_packet["packet"]}),
        json!({
            "decision": "approve",
            "target_id": prop_id,
            "packet_sha256": prop_sha,
            "blocking_objections": []
        }),
        prev,
    )?;
    let r1 = run_cmd(
        "review",
        None,
        make_review(&prop_id, "proposal", "rev-1", None),
        Some(rev),
        Some("req-r1"),
        false,
    )?;
    rev = r1["revision"].as_u64().ok_or("no rev")?;
    let adm = run_cmd(
        "admit",
        Some(&prop_id),
        json!({}),
        Some(rev),
        Some("req-adm-1"),
        false,
    )?;
    let node_id = adm["result"]["node_id"]
        .as_str()
        .ok_or("no node_id")?
        .to_string();
    rev = adm["revision"].as_u64().ok_or("no rev")?;

    // Begin move, record checkpoint, review result (`supported_open`), accept.
    let beg = run_cmd(
        "begin",
        Some(&node_id),
        json!({"move": 1, "author_id": "author-1"}),
        Some(rev),
        Some("req-beg-1"),
        false,
    )?;
    rev = beg["revision"].as_u64().ok_or("no rev")?;
    let step_dir = attack_root.join("node-a/deterministic/step-01");
    std::fs::create_dir_all(&step_dir)?;
    let log_bytes = b"certificate check passed\n";
    std::fs::write(step_dir.join("inspection.log"), log_bytes)?;
    let result_bytes = serde_json::to_vec(&json!({
        "step": "step-01",
        "kind": "certificate",
        "status": "pass",
        "exit_code": 0,
        "log_sha256": compute_sha256_hex(log_bytes)
    }))?;
    std::fs::write(step_dir.join("result.json"), &result_bytes)?;
    let result_digest = compute_sha256_hex(&result_bytes);
    let ckpt = run_cmd(
        "checkpoint",
        Some(&node_id),
        json!({
            "kind": "proof",
            "obligation_id": "obligation-000001",
            "claim": root_claim,
            "origin": {"kind": "external_result", "source_id": "deterministic-step-1"},
            "evidence_digests": [result_digest]
        }),
        Some(rev),
        Some("req-ck-1"),
        false,
    )?;
    let ckpt_id = ckpt["result"]["checkpoint_id"]
        .as_str()
        .ok_or("no ckpt_id")?
        .to_string();
    rev = ckpt["revision"].as_u64().ok_or("no rev")?;
    let ckpt_packet = run_cmd(
        "review-packet",
        Some(&ckpt_id),
        json!({}),
        None,
        None,
        false,
    )?;
    let ckpt_sha = ckpt_packet["checkpoint_sha256"]
        .as_str()
        .ok_or("no checkpoint_sha256")?
        .to_string();
    let ckpt_objective_id = ckpt_packet["objective_id"]
        .as_str()
        .ok_or("no objective_id")?
        .to_string();
    let ckpt_contract_digest = ckpt_packet["contract_digest"]
        .as_str()
        .ok_or("no contract_digest")?
        .to_string();
    prev = seed_attested_assignment(
        "rev-2",
        "result",
        json!({
            "objective_id": ckpt_objective_id,
            "contract_digest": ckpt_contract_digest,
            "checkpoint_sha256": ckpt_sha,
            "packet_sha256": ckpt_sha,
            "native_packet": ckpt_packet["packet"]
        }),
        json!({
            "decision": "approve",
            "objective_id": ckpt_objective_id,
            "contract_digest": ckpt_contract_digest,
            "target_id": ckpt_id,
            "packet_sha256": ckpt_sha,
            "checkpoint_sha256": ckpt_sha,
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        prev,
    )?;
    let rr = run_cmd(
        "review",
        None,
        make_review(&ckpt_id, "result", "rev-2", Some("supported_open")),
        Some(rev),
        Some("req-rr-1"),
        false,
    )?;
    rev = rr["revision"].as_u64().ok_or("no rev")?;
    let acc = run_cmd(
        "accept",
        Some(&ckpt_id),
        json!({
            "outcome": "proof",
            "classification": "analytical",
            "standard": "reviewed",
            "dependency_ids": []
        }),
        Some(rev),
        Some("req-acc-1"),
        false,
    )?;
    let acc_id = acc["result"]["acceptance_id"]
        .as_str()
        .ok_or("no acc_id")?
        .to_string();
    assert_eq!(acc["result"]["claims_openness"], true);
    rev = acc["revision"].as_u64().ok_or("no rev")?;

    // Complete objective -> proved / resolved.
    let obj_packet = run_cmd(
        "review-packet",
        Some("objective-000001"),
        json!({}),
        None,
        None,
        false,
    )?;
    let obj_sha = obj_packet["packet_sha256"]
        .as_str()
        .ok_or("no obj packet_sha256")?
        .to_string();
    prev = seed_attested_assignment(
        "rev-3",
        "result",
        json!({"objective_id": "objective-000001", "packet_sha256": obj_sha, "native_packet": obj_packet["packet"]}),
        json!({
            "decision": "approve",
            "target_id": "objective-000001",
            "packet_sha256": obj_sha,
            "blocking_objections": [],
            "findings": {"openness": {"outcome": "supported_open"}}
        }),
        prev,
    )?;
    let cr = run_cmd(
        "review",
        None,
        make_review(
            "objective-000001",
            "result",
            "rev-3",
            Some("supported_open"),
        ),
        Some(rev),
        Some("req-cr-1"),
        false,
    )?;
    rev = cr["revision"].as_u64().ok_or("no rev")?;
    let done = run_cmd(
        "complete",
        None,
        json!({"acceptance_ids": [&acc_id], "deliverables": ["proof.tex"]}),
        Some(rev),
        Some("req-done"),
        false,
    )?;
    assert_eq!(done["result"]["proof_status"], "proved");
    assert_eq!(done["result"]["execution_status"], "resolved");
    rev = done["revision"].as_u64().ok_or("no rev")?;

    // Render SEARCH_TREE.md and .search/output-views.json.
    let rend = run_cmd(
        "render",
        None,
        json!({}),
        Some(rev),
        Some("req-rend"),
        false,
    )?;
    rev = rend["revision"].as_u64().ok_or("no rev")?;
    assert!(attack_root.join("SEARCH_TREE.md").is_file());
    assert!(attack_root.join(".search/output-views.json").is_file());

    // Deliver native attempt and closure to the parent v2 problem workspace, then test problem_attempt bridge.
    let del1 = run_cmd(
        "deliver-attempt",
        None,
        json!({"workspace": prob_ws.path().display().to_string()}),
        Some(rev),
        Some("req-del-1"),
        false,
    )?;
    let dig1 = del1["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("no dig1")?
        .to_string();
    assert!(is_native_attempt_resolved(&del1["result"]["summary"]));
    rev = del1["revision"].as_u64().ok_or("no rev")?;

    let cls = run_cmd(
        "deliver-closure",
        None,
        json!({"workspace": prob_ws.path().display().to_string()}),
        Some(rev),
        Some("req-cls-1"),
        false,
    )?;
    assert_eq!(
        cls["result"]["native_closure_digest"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    rev = cls["revision"].as_u64().ok_or("no rev")?;

    // Claiming resolved=false against a proved native attempt fails with problem_attempt_outcome_mismatch.
    let prev_now = exactory_core::store::ResearchStore::open(prob_ws.path(), false)?
        .load_snapshot()?
        .revision;
    assert!(prev_now > prev);
    assert!(
        record_problem_attempt(
            prob_ws.path(),
            json!({
                "id": "pa-bad",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig1, "applicability": "direct"},
                "literature": null,
                "outcomes": {"resolved": false, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            prev_now,
            "pa-bad",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("problem_attempt_outcome_mismatch"))
    );

    // Invalidate acceptance -> proof_status becomes invalidated; deliver updated snapshot -> dig1 superseded!
    let inv = run_cmd(
        "invalidate",
        None,
        json!({"acceptance_id": acc_id, "reason": "gap in lemma 2"}),
        Some(rev),
        Some("req-inv-1"),
        false,
    )?;
    assert_eq!(inv["result"]["proof_status"], "invalidated");
    rev = inv["revision"].as_u64().ok_or("no rev")?;

    let del2 = run_cmd(
        "deliver-attempt",
        None,
        json!({"workspace": prob_ws.path().display().to_string()}),
        Some(rev),
        Some("req-del-2"),
        false,
    )?;
    let dig2 = del2["result"]["native_attempt_digest"]
        .as_str()
        .ok_or("no dig2")?
        .to_string();
    assert!(!is_native_attempt_resolved(&del2["result"]["summary"]));

    let prev_now2 = exactory_core::store::ResearchStore::open(prob_ws.path(), false)?
        .load_snapshot()?
        .revision;
    assert!(
        record_problem_attempt(
            prob_ws.path(),
            json!({
                "id": "pa-old",
                "statement_id": "stmt-1",
                "kind": "solver",
                "solver": {"native_attempt_digest": dig1, "applicability": "direct"},
                "literature": null,
                "outcomes": {"resolved": true, "footholds": [], "unresolved": [], "obstructions": []},
                "proportion": {"extension_reason": null}
            }),
            prev_now2,
            "pa-old",
        )
        .err()
        .is_some_and(|e| e.to_string().contains("problem_attempt_superseded"))
    );
    let ok_att = record_problem_attempt(
        prob_ws.path(),
        json!({
            "id": "pa-ok",
            "statement_id": "stmt-1",
            "kind": "solver",
            "solver": {"native_attempt_digest": dig2, "applicability": "direct"},
            "literature": null,
            "outcomes": {"resolved": false, "footholds": [], "unresolved": [{"description": "repair lemma 2"}], "obstructions": []},
            "proportion": {"extension_reason": null}
        }),
        prev_now2,
        "pa-ok",
    )?;
    assert_eq!(ok_att["result"]["id"], "pa-ok");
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
