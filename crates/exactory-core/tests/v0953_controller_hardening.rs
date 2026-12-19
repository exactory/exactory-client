//! Public controller commands with real workspace artifacts and replay.
use exactory_core::fs_atomic::compute_sha256_hex as sha;
use exactory_core::math_search::{
    SearchCommandRequest, add_journal_move_with_problem_before,
    compute_checkpoint_canonical_digest, execute_search_command, plan_attack,
    validate_search_arguments,
};
use exactory_core::store::compute_canonical_digest as digest;
use serde_json::{Value, json};
use std::{error::Error, fs, path::PathBuf};
use tempfile::{TempDir, tempdir};

type Test<T = ()> = Result<T, Box<dyn Error>>;
const NODE: &str = "node-000001";
const ROOT: &str = "obligation-000001";
const CP: &str = "checkpoint-000001";
const ACCOUNT: &str = "account-000001";

struct Search {
    ws: TempDir,
    root: PathBuf,
    claim: Value,
}
fn control(id: &str) -> Value {
    json!({"objective_id":"objective-000001","session_id":"codex:session","message_id":id,"instruction":"Apply the requested transition.","provenance":{"source":"reported_by_agent"}})
}
fn contract(policy: &str) -> Value {
    let mut c = json!({"schema_version":1,"root_obligation":ROOT,"root_attack_slug":"sample","requested_outcome":"proof","proof_policy":policy,
        "original_claim":{"statement":"Every listed case holds.","quantifiers":["all cases"],"assumption_ids":[],"proof_policy":policy,"scope":{"kind":"case_ids","case_ids":["a"]}},
        "assumption_ids":[],"resource_policy":{"max_total_moves":32,"max_total_runs":12,"max_workers":1}});
    c["required_deliverables"] = json!(["proof.tex"]);
    c
}
impl Search {
    fn new(policy: &str) -> Test<Self> {
        let ws = tempdir()?;
        let root = ws.path().join("attack");
        let c = contract(policy);
        let search = Self {
            ws,
            root,
            claim: c["original_claim"].clone(),
        };
        search.call("init", None, c)?;
        Ok(search)
    }
    fn tree(&self) -> Test<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.root.join(".search/tree.json"),
        )?)?)
    }
    fn replace(&self, doc: &Value) -> Test {
        let replacement = self.root.join(".search/tmp-tree");
        fs::write(&replacement, serde_json::to_vec(doc)?)?;
        Ok(fs::rename(
            replacement,
            self.root.join(".search/tree.json"),
        )?)
    }
    fn call_id(&self, command: &str, target: Option<&str>, spec: Value, id: &str) -> Test<Value> {
        let rev = if command == "init" {
            0
        } else {
            self.tree()?["events"].as_array().ok_or("events")?.len() as u64
        };
        let response = execute_search_command(
            &self.root,
            &SearchCommandRequest {
                command,
                target,
                spec,
                workspace_root: Some(self.ws.path()),
                expected_revision: Some(rev),
                request_id: Some(id),
                is_check: false,
            },
        )?;
        Ok(response.get("result").cloned().unwrap_or(response))
    }
    fn call(&self, command: &str, target: Option<&str>, spec: Value) -> Test<Value> {
        let rev = if command == "init" {
            0
        } else {
            self.tree()?["events"].as_array().ok_or("events")?.len()
        };
        self.call_id(command, target, spec, &format!("{command}-{rev}"))
    }
    fn read(&self, cmd: &str) -> Test<Value> {
        self.call(cmd, None, json!({}))
    }
    fn proposal(&self, slug: &str, method: &str) -> Test<Value> {
        let dir = self.root.join(slug).join("study");
        fs::create_dir_all(&dir)?;
        for (name, body) in [
            ("problem", "Statement and assumptions"),
            ("novelty", "Comparison with earlier bounds"),
            (method, "Plan the argument"),
        ] {
            fs::write(dir.join(format!("{name}.md")), body)?;
        }
        Ok(
            json!({"schema_version":3,"category":"main","relationship":"main","role":"research","method":method,"slug":slug,"claim":self.claim,
      "author":{"source":"host","actor_id":"writer","attestation_id":"author"},"task":{"kind":"proof"},
      "limits":{"max_moves":4,"max_runs":4,"workers":1,"timeout_seconds":10},"retreat_criteria":["change approach"],
      "studies":{"problem":sha(b"Statement and assumptions"),"novelty":sha(b"Comparison with earlier bounds"),"strategies":[{"method":method,"digest":sha(b"Plan the argument")}]}}),
        )
    }
    fn isolation(&self, packet: &Value, name: &str, findings: &Value) -> Test<Value> {
        let path = format!("{name}.json");
        let bytes = serde_json::to_vec(
            &json!({"decision":"approve","packet_sha256":packet["packet_sha256"],"objective_id":packet["objective_id"],"contract_digest":packet["contract_digest"],"target_id":packet["target_id"],"reviewer_id":name,"subagent_id":format!("agent-{name}"),"blocking_objections":[],"findings":findings}),
        )?;
        fs::write(self.ws.path().join(&path), &bytes)?;
        Ok(
            json!({"host":"codex","model_family":"openai","subagent_id":format!("agent-{name}"),"author_context_excluded":true,"artifact_path":path,"artifact_sha256":sha(&bytes),"blind_packet_sha256":packet["packet_sha256"]}),
        )
    }
    fn approve(&self, id: &str, kind: &str, index: u8) -> Test {
        let packet = self.call("review-packet", Some(id), json!({}))?;
        let name = format!("reader-{id}-{index}");
        let findings = json!({"statement":"Verified the statement.","renewal_basis":"The new method addresses the obstruction."});
        let iso = self.isolation(&packet, &name, &findings)?;
        let review = json!({"reviewer":{"id":name,"attestation_id":format!("isolated-same-family:{name}"),"isolated_subagent":iso},
        "target_id":id,"kind":kind,"decision":"approve","findings":findings,"blocking_objections":[]});
        assert_eq!(
            self.call("review", None, review)?["standing"],
            "isolated_same_family_review"
        );
        Ok(())
    }
    fn adopt_proposal(&self, p: Value) -> Test<Value> {
        let response = self.call("propose", None, p.clone())?;
        let id = response["proposal_id"].as_str().ok_or("proposal")?;
        self.approve(id, "proposal", 1)?;
        if p["category"] == "standalone" {
            assert!(response["obligation_id"].is_null());
            self.approve(id, "proposal", 2)?;
        }
        self.call("admit", Some(id), json!({}))
    }
    fn admit(&self) -> Test {
        self.adopt_proposal(self.proposal("sample", "direct")?)?;
        Ok(())
    }
    fn checkpoint(&self, outcome: &str, obligation: Value) -> Test<Value> {
        let bytes = b"Detailed analysis of the listed case.";
        fs::write(self.root.join("sample/proof.md"), bytes)?;
        let kind = if outcome == "obstruction" {
            "obstruction"
        } else {
            "proof"
        };
        Ok(
            json!({"kind":kind,"intended_outcome":outcome,"classification":"analytical","standard":"reviewed","dependency_ids":[],"origin":{"kind":"external_result","source_id":"analysis"},"obligation_id":obligation,
    "evidence_digests":[sha(bytes)],"analytical_artifacts":[{"path":"proof.md","sha256":sha(bytes),"size":bytes.len()}]}),
        )
    }
    fn accept(&self, outcome: &str, obligation: Value) -> Test {
        self.call(
            "checkpoint",
            Some(NODE),
            self.checkpoint(outcome, obligation)?,
        )?;
        self.approve(CP, "result", 1)?;
        self.call("accept",Some(CP),json!({"classification":"analytical","standard":"reviewed","outcome":outcome,"dependency_ids":[]}))?;
        Ok(())
    }
    fn prospective(
        &self,
        subject: &Value,
        claim: &Value,
        name: &str,
        inputs: &Value,
    ) -> Test<Value> {
        let reviewer = json!({"source":"host","actor_id":name,"attestation_id":format!("isolated-same-family:{name}")});
        let packet=self.call("review-packet",None,json!({"kind":"result","reviewer":reviewer,"subject":subject,"claim_digest":digest(claim)?,"inputs":inputs}))?;
        let findings = json!({"statement":"checked","assumptions":"checked","scope":"checked","dependencies":"checked","policy":"checked"});
        let mut review = json!({"reviewer":reviewer,"decision":"approve","subject_digest":packet["subject_digest"],"claim_digest":digest(claim)?,"findings":findings});
        review["reviewer"]["isolated_subagent"] = self.isolation(&packet, name, &findings)?;
        Ok(review)
    }
}

#[test]
fn standalone_identical_claim_never_establishes_root() -> Test {
    for outcome in ["proof", "counterexample"] {
        let s = Search::new("reviewed")?;
        s.call(
            "focus",
            None,
            json!({"session_id":"codex:case","focus_request_id":"focus"}),
        )?;
        let mut p = s.proposal("sample", "direct")?;
        p["category"] = json!("standalone");
        p["relationship"] = json!("standalone");
        s.adopt_proposal(p)?;
        assert!(s.call("begin", Some(NODE), json!({})).is_err());
        assert!(
            s.call(
                "checkpoint",
                Some(NODE),
                s.checkpoint(outcome, json!(ROOT))?
            )
            .is_err()
        );
        s.accept(outcome, Value::Null)?;
        s.call("retreat", Some(NODE), json!({"reason":"change approach"}))?;
        assert_eq!(s.read("status")?["proof_status"], "open");
        assert_ne!(s.read("next")?["action"], "finalize_root");
        assert!(
            s.call("complete", None, json!({"deliverables":["proof.tex"]}))
                .is_err()
        );
        let mut dep = s.checkpoint("proof", json!(ROOT))?;
        dep["dependency_ids"] = json!(["acceptance-000001"]);
        assert!(s.call("checkpoint", None, dep).is_err());
    }
    Ok(())
}

#[test]
fn fresh_init_and_terminal_transition_guards() -> Test {
    let s = Search::new("reviewed")?;
    assert!(s.call("init", None, contract("reviewed")).is_ok());
    assert!(
        s.call_id("init", None, contract("reviewed"), "different")
            .is_err()
    );
    let stop = json!({"session_id":"s","turn_id":"t"});
    assert_eq!(
        s.call_id("hook-stop", None, stop.clone(), "delivery")?["decision"]["kind"],
        "continue"
    );
    assert_eq!(
        s.call_id("hook-stop", None, stop.clone(), "retry")?["stop_count"],
        1
    );
    s.call("end-objective", None, control("end"))?;
    for (cmd, spec) in [
        ("replan", json!({"made_progress":true})),
        ("pause", json!({})),
        ("resume", control("resume")),
        ("complete", json!({"deliverables":[]})),
    ] {
        assert!(s.call(cmd, None, spec).is_err());
    }
    assert_eq!(
        s.call_id("hook-stop", None, stop, "delivery")?["stop_allowed"],
        true
    );
    assert_eq!(s.read("status")?["execution_status"], "ended");
    Ok(())
}

#[test]
fn stop_cap_survives_retries_and_inactive_hook() -> Test {
    let s = Search::new("reviewed")?;
    for i in 1..=40 {
        let result = s.call_id("hook-stop", None, json!({}), &format!("delivery-{i}"))?;
        assert_eq!(result["stop_count"], i);
        if i == 40 {
            assert_eq!(result["decision"]["kind"], "summary_then_stop");
        }
    }
    for id in ["delivery-1", "delivery-40"] {
        assert_eq!(
            s.call_id("hook-stop", None, json!({}), id)?["stop_allowed"],
            true
        );
    }
    let inactive = s.call("hook-stop", None, json!({"stop_hook_active":false}))?;
    assert_eq!(inactive["stop_count"], 40);
    assert_eq!(inactive["stop_allowed"], true);
    assert!(
        s.call("replan", None, json!({"made_progress":true}))
            .is_err()
    );
    s.call("resume", None, control("authorized"))?;
    assert_eq!(s.read("next")?["execution_status"], "needs_replan");
    assert_eq!(
        s.call_id("hook-stop", None, json!({}), "delivery-40")?["stop_allowed"],
        true
    );
    assert_eq!(
        s.call("hook-stop", None, json!({"stop_hook_active":false}))?["stop_count"],
        1
    );
    Ok(())
}

fn journal_row() -> Value {
    json!({"move":1,"pass":1,"walk":"direct","strategy":"direct","entry":"first","trigger_features":["f1"],"step_cites":[],"action":"test","steps":[],"costs_paid":[],"output":"progress","problem_changed":false,"failure_signal_fired":false,"closes":false})
}

#[test]
fn reserved_journal_prefix_preimage_and_interrupted_acknowledgement() -> Test {
    let s = Search::new("reviewed")?;
    s.admit()?;
    let dir = s.root.join("sample");
    fs::write(dir.join("journal.jsonl"), b" \n\n")?;
    fs::write(
        dir.join("preconditions.json"),
        serde_json::to_vec(
            &json!({"strategies":[{"name":"direct","entries":["first"],"verdict":"yes"}]}),
        )?,
    )?;
    plan_attack(&s.root, "sample")?;
    fs::write(
        dir.join("ranking.json"),
        serde_json::to_vec(&json!({"order":[{"strategy":"direct","cites":["shape.size"]}]}))?,
    )?;
    let append =
        |before| add_journal_move_with_problem_before(&s.root, "sample", journal_row(), before);
    assert!(append(None).is_err());
    assert_eq!(s.read("next")?["budget"]["next_move"], 1);
    assert!(s.call("begin", Some(NODE), json!({"runs_used":1})).is_err());
    let mv = s.call("begin", Some(NODE), json!({"author_id":"writer"}))?;
    assert_eq!(mv["move_id"], "move-node-000001-1");
    assert_eq!(mv["reservation"]["pass"], 1);
    assert_eq!(mv["reservation"]["journal_prefix_digest"], sha(b" \n\n"));
    assert!(s.call("begin", Some(NODE), json!({"move":1})).is_err());
    assert_eq!(s.read("next")?["action"], "reconcile_move");
    assert!(s.call("refresh", None, json!({"node_ids":[NODE]})).is_err());
    s.call("pause", None, json!({}))?;
    assert!(append(None).is_err());
    assert!(s.call("resume", None, json!({})).is_err());
    s.call("resume", None, control("resume-journal"))?;
    let path = s.ws.path().join("before.json");
    fs::write(&path, b"{}")?;
    assert!(append(Some(&path)).is_err());
    fs::copy(dir.join("problem.json"), &path)?;
    let mut updated: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut changed = journal_row();
    changed["problem_changed"] = json!(true);
    updated["claim"] = json!("A different claim");
    fs::write(dir.join("problem.json"), serde_json::to_vec(&updated)?)?;
    assert!(
        add_journal_move_with_problem_before(&s.root, "sample", changed.clone(), Some(&path))
            .is_err()
    );
    updated["claim"] = s.claim["statement"].clone();
    updated["shape"]["size"] = json!("One listed case");
    fs::write(dir.join("problem.json"), serde_json::to_vec(&updated)?)?;
    assert!(
        add_journal_move_with_problem_before(&s.root, "sample", changed.clone(), None).is_err()
    );
    let result = add_journal_move_with_problem_before(&s.root, "sample", changed, Some(&path))?;
    let mut tree = s.tree()?;
    tree["events"].as_array_mut().ok_or("events")?.pop();
    s.replace(&tree)?;
    let bytes = fs::read(dir.join("journal.jsonl"))?;
    assert_eq!(s.read("next")?["action"], "reconcile_move");
    assert_eq!(
        s.call("reconcile", None, json!({}))?["move_receipt"],
        result["move_receipt"]
    );
    assert_eq!(fs::read(dir.join("journal.jsonl"))?, bytes);
    let status = s.read("status")?;
    assert_eq!(status["used_moves"], 1);
    assert_eq!(status["reserved_moves"], 0);
    assert_eq!(status["accounts"][ACCOUNT]["used_moves"], 1);
    let mut cp = s.checkpoint("obstruction", json!(ROOT))?;
    cp["origin"] =
        json!({"kind":"journal_move","node_id":NODE,"move":1,"journal_prefix_digest":sha(&bytes)});
    s.call("checkpoint", Some(NODE), cp)?;
    Ok(())
}

#[test]
fn prospective_packet_isolated_and_bound_to_current_context() -> Test {
    let s = Search::new("reviewed")?;
    let ctx = s.read("strategy-context")?;
    let assessment = json!({"author":{"source":"host","actor_id":"writer","attestation_id":"author"},"context_digest":ctx["context_digest"],"what_changed":"New study","remaining_obligation_ids":[ROOT],
    "considered_failure_ids":[],"plan_bindings":{},"strategy_order":[],"assessments":[],"next_hypotheses":[],"no_new_hypothesis_reason":"No surviving approach"});
    fs::write(s.root.join("note.md"), "evidence")?;
    let inputs = json!([{"kind":"artifact","path":"note.md","digest":sha(b"evidence")}]);
    let review = s.prospective(&assessment, &s.claim, "critic", &inputs)?;
    let spec = json!({"assessment":assessment,"review":review,"inputs":inputs});
    let mut forged = spec.clone();
    forged["review"]["reviewer"] =
        json!({"source":"host","actor_id":"critic","attestation_id":"h2"});
    assert!(s.call("reassess", None, forged).is_err());
    fs::write(s.root.join("note.md"), "changed")?;
    assert!(s.call("reassess", None, spec.clone()).is_err());
    fs::write(s.root.join("note.md"), "evidence")?;
    let event = s.call("reassess", None, spec.clone())?;
    assert_eq!(
        event["review_standing"]["standing"],
        "isolated_same_family_review"
    );
    assert_eq!(event["captured_inputs"][0]["data"], "ZXZpZGVuY2U=");
    assert!(s.call("reassess", None, spec).is_err());
    fs::remove_file(s.ws.path().join("critic.json"))?;
    fs::remove_file(s.root.join("note.md"))?;
    assert_eq!(
        s.read("strategy-context")?["assessment_id"],
        "assessment-000001"
    );
    Ok(())
}

#[test]
fn studies_planning_retreat_and_refresh_are_validated() -> Test {
    let s = Search::new("reviewed")?;
    let p = s.proposal("sample", "direct")?;
    let mut bad = p.clone();
    bad["studies"]["strategies"] =
        json!([p["studies"]["strategies"][0], p["studies"]["strategies"][0]]);
    assert!(s.call("propose", None, bad).is_err());
    let path = s.root.join("sample/study/problem.md");
    fs::write(&path, "")?;
    assert!(s.call("propose", None, p.clone()).is_err());
    fs::write(&path, "Statement and assumptions")?;
    let proposal = s.call("propose", None, p)?;
    let id = proposal["proposal_id"].as_str().ok_or("proposal")?;
    s.approve(id, "proposal", 1)?;
    fs::write(&path, "different")?;
    assert!(s.call("admit", Some(id), json!({})).is_err());
    fs::write(&path, "Statement and assumptions")?;
    s.call("admit", Some(id), json!({}))?;
    let refresh = json!({"node_ids":[NODE]});
    assert!(s.call("refresh", None, refresh.clone())?["observations"][NODE].is_object());
    assert_eq!(s.call("refresh", None, refresh)?["observations"], json!({}));
    let orders = json!({"obligation_orders":[{"obligation_id":ROOT,"alternative_order":[NODE]}],"reason":"Study this case first","made_progress":true});
    s.call("replan", None, orders)?;
    assert_eq!(
        s.read("strategy-context")?["context"]["planning_priorities"]["obligation_orders"][ROOT],
        json!([NODE])
    );
    assert!(
        s.call("replan", None, json!({"deferred_node_ids":["missing"]}))
            .is_err()
    );
    fs::write(&path, "changed")?;
    assert!(s.call("begin", Some(NODE), json!({})).is_err());
    fs::write(&path, "Statement and assumptions")?;
    s.call("begin", Some(NODE), json!({}))?;
    for spec in [
        json!({}),
        json!({"move":1,"author_id":"someone"}),
        json!({"reason":"fiction"}),
    ] {
        assert!(s.call("retreat", Some(NODE), spec).is_err());
    }
    s.call(
        "retreat",
        Some(NODE),
        json!({"criterion":"change approach"}),
    )?;
    assert!(s.call("begin", Some(NODE), json!({})).is_err());
    Ok(())
}

#[test]
fn equivalent_claim_inherits_and_reviewed_renewal_conserves_usage() -> Test {
    let s = Search::new("reviewed")?;
    s.admit()?;
    s.call("begin", Some(NODE), json!({}))?;
    s.accept("obstruction", json!(ROOT))?;
    s.call("retreat", Some(NODE), json!({"reason":"change approach"}))?;
    let mut p = s.proposal("continuation", "direct")?;
    p["account"] = json!({"mode":"inherit","account_id":ACCOUNT});
    p["logical_parent"] = json!(NODE);
    p["relationship"] = json!("continuation");
    assert_eq!(s.adopt_proposal(p)?["account_id"], ACCOUNT);
    assert_eq!(
        s.adopt_proposal(s.proposal("equivalent", "direct")?)?["account_id"],
        ACCOUNT
    );
    let context = s.read("strategy-context")?;
    let cp = &context["context"]["evidence"]["checkpoint:checkpoint-000001"]["checkpoint"];
    let mut p = s.proposal("new-method", "induction")?;
    p["account"] = json!({"mode":"renew","account_id":ACCOUNT,"basis_checkpoint_id":CP,"basis_checkpoint_digest":compute_checkpoint_canonical_digest(cp)?,"historical_moves":1,"historical_runs":0});
    let mut invalid = p.clone();
    invalid["account"]["historical_moves"] = json!(0);
    assert!(s.adopt_proposal(invalid).is_err());
    let account = s.adopt_proposal(p)?;
    assert_eq!(account["account_id"], "account-000002");
    let status = s.read("status")?;
    assert_eq!(status["accounts"][ACCOUNT]["used_moves"], 1);
    assert_eq!(status["accounts"]["account-000002"]["historical_moves"], 1);
    assert_eq!(
        status["accounts"]["account-000002"]["predecessor_account_id"],
        ACCOUNT
    );
    Ok(())
}

#[test]
fn adoption_accounts_for_usage_and_reserves_slug() -> Test {
    for unknown in [false, true] {
        let s = Search::new("reviewed")?;
        let dir = s.root.join("legacy");
        fs::create_dir_all(&dir)?;
        let row = serde_json::to_vec(&json!({"move":1}))?;
        fs::write(dir.join("journal.jsonl"), &row)?;
        fs::write(dir.join("problem.json"), "{}")?;
        let snapshot = json!({"files":[{"path":"journal.jsonl","digest":sha(&row)},{"path":"problem.json","digest":sha(b"{}")}],"omitted_paths":[]});
        let mut mapping = json!({"attack_slug":"legacy","claim":s.claim,"target_obligation":ROOT,"logical_predecessor":null,
 "usage":{"moves":3,"runs":if unknown{Value::Null}else{json!(2)}},"snapshot_digest":digest(&snapshot)?,"snapshot_paths":["problem.json","journal.jsonl"]});
        mapping["review"] = s.prospective(&mapping, &s.claim, "adopter", &json!([]))?;
        mapping["verification"] = Value::Null;
        s.call("adopt", None, json!({"mappings":[mapping],"inputs":[]}))?;
        let status = s.read("status")?;
        assert_eq!(status["used_moves"], 3);
        assert_eq!(status["used_runs"], if unknown { 0 } else { 2 });
        assert!(
            s.call("propose", None, s.proposal("legacy", "direct")?)
                .is_err()
        );
        s.admit()?;
        assert_eq!(s.call("begin", Some(NODE), json!({})).is_err(), unknown);
    }
    Ok(())
}

#[test]
fn analytical_certificate_obstruction_and_canonical_origin() -> Test {
    let s = Search::new("certificate")?;
    s.admit()?;
    let mut cp = s.checkpoint("obstruction", json!(ROOT))?;
    cp["origin"]["kind"] = json!(" journal_move ");
    assert!(s.call("checkpoint", Some(NODE), cp).is_err());
    s.accept("obstruction", json!(ROOT))?;
    let audit = s.read("audit")?;
    assert!(
        !audit["findings"]
            .as_array()
            .ok_or("findings")?
            .iter()
            .any(|v| v["code"] == "evidence_drift"),
        "{audit}"
    );
    Ok(())
}

#[test]
fn descriptors_fail_before_loading_files_or_store() {
    for (cmd, target, has, check) in [
        ("strategy-context", Some("bogus"), false, false),
        ("strategy-context", None, true, false),
        ("help", None, false, true),
        ("review", None, true, true),
    ] {
        let result = validate_search_arguments(cmd, target, has, check, None, None);
        assert!(result.is_err());
        if check {
            assert!(result.is_err_and(|e| e.to_string().contains("check_unsupported")));
        }
    }
    for cmd in [
        "adopt",
        "reassess",
        "refresh",
        "run",
        "amend-computation",
        "amend-foundation",
        "interpret",
    ] {
        let target = (!matches!(cmd, "adopt" | "reassess" | "refresh")).then_some(NODE);
        assert!(validate_search_arguments(cmd, target, true, false, None, Some("new")).is_err());
        assert!(validate_search_arguments(cmd, target, true, false, Some(1), None).is_err());
    }
}

fn make_contract() -> Value {
    json!({"schema_version":1,"domain":{"kind":"case_ids","case_ids":["a"]},
            "basis":{"kind":"root_finite_scope","deduction_digest":"a".repeat(64),"dependencies":[],
                "completeness_acceptance_id":null,"bound_acceptance_id":null},
            "preflight":{"uncertainty":"unknown","inspected_evidence":[],"already_determined":false,
                "cheapest_sufficient_check":"enumerate","failure_signal":"missing case"},
            "verification_plan":{"certificate_shape":"table","checker_method":"compare","producer_seconds":2,
                "checker_seconds":1,"checker_cap_seconds":2,"fallback":"manual","max_input_bytes":4096}})
}

fn computational(s: &Search) -> Test<Value> {
    let mut p = s.proposal("sample", "direct")?;
    p["limits"]["max_moves"] = json!(1);
    p["task"] = json!({"kind":"finite_proof","purpose":"check","input_domain":"all"});
    p["computation"] = make_contract();
    p["contribution"] = json!({"necessity":{"obligation_id":ROOT,"stopping_condition":"done","outcomes":[{"outcome":"yes","next_action":"check"},{"outcome":"no","next_action":"revise"}]}});
    Ok(p)
}
fn project(s: &Search) -> Test<Value> {
    let dir = s.root.join("sample/deterministic/check");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("work.sh"), "exit 0")?;
    Ok(
        json!({"kind":"command","step_dir":"check","artifacts":[{"path":"sample/deterministic/check/work.sh",
            "role":"source","digest":sha(b"exit 0")}],"external_dependencies":[],
            "environment":{},"dependency_enumeration":"Shell only","timeout_seconds":1,
            "expected_outputs":[],"argv":["/bin/sh","work.sh"]}),
    )
}

#[test]
fn controlled_run_requires_last_move_and_refines_indeterminate_charge() -> Test {
    let s = Search::new("reviewed")?;
    s.adopt_proposal(computational(&s)?)?;
    let job = project(&s)?;
    s.call(
        "replan",
        None,
        json!({"reason":"Check the domain","made_progress":true}),
    )?;
    assert!(s.call("run", Some(NODE), job.clone()).is_err());
    s.call("begin", Some(NODE), json!({}))?;
    let path = s.root.join(".search/runs/run-000001");
    let mut invalid = job.clone();
    invalid["artifacts"][0]["digest"] = json!("0".repeat(64));
    assert!(s.call("run", Some(NODE), invalid).is_err());
    assert!(!path.exists());
    let receipt = s.call_id("run", Some(NODE), job.clone(), "only-run")?;
    assert_eq!(receipt["status"], "terminal", "{receipt}");
    assert_eq!(
        s.call_id("run", Some(NODE), job, "only-run")?["token"],
        receipt["token"]
    );
    assert_eq!(s.read("next")?["action"], "interpret_run");
    assert!(
        s.call("complete", None, json!({"deliverables":[]}))
            .is_err()
    );
    let mut tree = s.tree()?;
    tree["events"].as_array_mut().ok_or("events")?.pop();
    s.replace(&tree)?;
    let terminal = path.join("terminal.json");
    let late = path.join("late.json");
    fs::rename(&terminal, &late)?;
    assert_eq!(s.read("next")?["action"], "reconcile_run");
    let indeterminate = s.read("reconcile")?["run_receipts"][0].clone();
    assert_eq!(indeterminate["status"], "indeterminate");
    assert_eq!(s.read("status")?["used_runs"], 1);
    let provisional = path.join("indeterminate.json");
    fs::write(&provisional, serde_json::to_vec(&indeterminate)?)?;
    fs::rename(late, terminal)?;
    assert_eq!(
        s.read("reconcile")?["run_receipts"][0]["status"],
        "terminal"
    );
    assert_eq!(s.read("status")?["used_runs"], receipt["charged_units"]);
    Ok(())
}

#[test]
fn failure_observations_precede_new_evidence_and_survive_file_removal() -> Test {
    let s = Search::new("reviewed")?;
    s.admit()?;
    let path = s.root.join("sample/preconditions.json");
    fs::write(&path, "{")?;
    for cmd in ["strategy-context", "next"] {
        assert!(
            s.read(cmd)
                .is_err_and(|e| e.to_string().contains("preconditions.json"))
        );
    }
    fs::write(
        &path,
        serde_json::to_vec(
            &json!({"strategies":[{"name":"direct","entries":["first"],"verdict":"no","failed_after_move":1,"note":"The direct method failed."}]}),
        )?,
    )?;
    s.call(
        "replan",
        None,
        json!({"reason":"Review the failed step","made_progress":false}),
    )?;
    fs::remove_file(path)?;
    assert!(s.call("begin", Some(NODE), json!({})).is_err());
    s.call(
        "checkpoint",
        Some(NODE),
        s.checkpoint("obstruction", json!(ROOT))?,
    )?;
    let ctx = s.read("strategy-context")?;
    let evidence = &ctx["context"]["evidence"];
    let failure = evidence["strategy-failure:node-000001:direct"]["failure_seq"]
        .as_u64()
        .ok_or("failure sequence")?;
    let sequence = evidence["checkpoint:checkpoint-000001"]["evidence_seq"]
        .as_u64()
        .ok_or("checkpoint sequence")?;
    assert!(failure > 0 && failure < sequence);
    Ok(())
}

fn historical_tree() -> Test<Value> {
    let raw = include_bytes!("fixtures/historical/historical-v1-completed-run.json");
    let fixture: Value = serde_json::from_slice(raw)?;
    let Some(encoded) = fixture["tree_base64"].as_str() else {
        return Err("Missing historical document".into());
    };
    let mut bytes = Vec::new();
    let mut bits = 0;
    let mut buffer = 0u16;
    for ch in encoded.trim_end_matches('=').bytes() {
        let index = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            .iter()
            .position(|b| *b == ch)
            .ok_or("Invalid fixture encoding")?;
        buffer = (buffer << 6) | index as u16;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    assert_eq!(bytes.len(), 12831);
    assert_eq!(sha(&bytes), fixture["tree_sha256"]);
    Ok(serde_json::from_slice(&bytes)?)
}

#[test]
fn reviewed_schema_one_migration_preserves_historical_run() -> Test {
    let s = Search::new("reviewed")?;
    let tree = historical_tree()?;
    s.replace(&tree)?;
    let history = s.read("status")?["history"].clone();
    let proposal = &history["proposals"]["proposal-000001"];
    let claim = &proposal["record"]["claim"];
    let subject = json!({"proposal_id":"proposal-000001","proposal_digest":proposal["digest"],"snapshot_digest":history["document_digest"],"claim":claim});
    let review = s.prospective(&subject, claim, "migration", &json!([]))?;
    s.call(
        "adopt",
        None,
        json!({"historical_migration":{"subject":subject,"review":review,"inputs":[]}}),
    )?;
    assert_eq!(s.read("status")?["used_runs"], 1);
    let dir = s.root.join("sample");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("problem.json"),
        serde_json::to_vec(&json!({"claim":claim["statement"],"statement":claim["statement"]}))?,
    )?;
    fs::write(
        dir.join("journal.jsonl"),
        serde_json::to_vec(&journal_row())?,
    )?;
    let mut computation = make_contract();
    computation["basis"]["kind"] = json!("diagnostic");
    let amendment =
        json!({"node_id":NODE,"proposal_digest":proposal["digest"],"computation":computation});
    let review = s.prospective(&amendment, claim, "amendment", &json!([]))?;
    s.call("amend-computation",Some(NODE),json!({"proposal_digest":proposal["digest"],"computation":computation,"review":review,"inputs":[]}))?;
    let job = project(&s)?;
    assert!(s.call("run", Some(NODE), job.clone()).is_err());
    let mv = s.call("begin", Some(NODE), json!({}))?;
    assert_eq!(mv["move_id"], "move-node-000001-2");
    let result = s.call("run", Some(NODE), job)?;
    assert_eq!(result["run_id"], "run-000002");
    assert_eq!(result["charged_units"], 1);
    assert_eq!(s.read("status")?["used_runs"], 2);
    Ok(())
}

fn v2_event(doc: &mut Value, cmd: &str, target: &str, spec: Value, result: Value) -> Test {
    let events = doc["events"].as_array_mut().ok_or("events")?;
    let sequence = events.len() + 1;
    events.push(json!({"kind":"service_operation","sequence":sequence,"request_id":format!("old-{sequence}"),"payload":{
        "policy_version":2,"command":cmd,"target":target,"spec":spec,"spec_digest":digest(&spec)?,"result":result
    }}));
    Ok(())
}

#[test]
fn version_two_interval_is_measured_from_the_original_allocation() -> Test {
    let s = Search::new("reviewed")?;
    let mut doc: Value = serde_json::from_slice(include_bytes!("fixtures/v0952/cashout.json"))?;
    doc["events"].as_array_mut().ok_or("events")?.truncate(5);
    v2_event(
        &mut doc,
        "side-interval",
        NODE,
        json!({"max_moves":4}),
        json!({"target":NODE,"max_moves":4}),
    )?;
    for m in 2..=5 {
        v2_event(
            &mut doc,
            "begin",
            NODE,
            json!({"move":m,"runs_used":1}),
            json!({"node_id":NODE,"move_id":format!("move-{NODE}-{m}")}),
        )?;
    }
    s.replace(&doc)?;
    let status = s.read("status")?;
    assert_eq!(status["used_runs"], 4);
    let side = &status["side_interval"];
    assert_eq!(side["start_used_moves"], 1);
    assert_eq!(side["end_used_moves"], 5);
    assert_eq!(side["remaining_moves"], 0);
    Ok(())
}

#[test]
fn historical_incomplete_studies_are_actionable_on_each_read() -> Test {
    let s = Search::new("reviewed")?;
    let mut doc: Value = serde_json::from_slice(include_bytes!("fixtures/v0952/cashout.json"))?;
    let admit = doc["events"][3].clone();
    doc["events"].as_array_mut().ok_or("events")?.truncate(2);
    let proposal = &mut doc["events"][1]["payload"];
    proposal["spec"]["studies"]["strategies"][0]
        .as_object_mut()
        .ok_or("study")?
        .remove("digest");
    proposal["spec_digest"] = json!(digest(&proposal["spec"])?);
    s.replace(&doc)?;
    s.approve("proposal-000001", "proposal", 1)?;
    let mut doc = s.tree()?;
    doc["events"][2]["payload"]["policy_version"] = json!(2);
    doc["events"].as_array_mut().ok_or("events")?.push(admit);
    s.replace(&doc)?;
    for cmd in ["status", "strategy-context", "next"] {
        let data = s.read(cmd)?;
        assert_eq!(
            data["native_eligibility"][0]["defects"][0], "incomplete_historical_studies",
            "{cmd}"
        );
        assert_ne!(data["action"], "execute_node");
    }
    Ok(())
}

#[test]
fn future_disposition_cannot_suppress_mandatory_work() -> Test {
    let s = Search::new("reviewed")?;
    let mut doc = s.tree()?;
    doc["events"][0]["payload"]["policy_version"] = json!(2);
    let id = "checkpoint-000002";
    v2_event(
        &mut doc,
        "set-aside",
        id,
        json!({"instruction":"Wait"}),
        json!({"kind":"result_set_aside","target":id,"instruction":"Wait"}),
    )?;
    s.replace(&doc)?;
    assert_eq!(
        s.read("status")?["diagnostics"][0]["code"],
        "ambiguous_historical_disposition"
    );
    s.admit()?;
    s.accept("proof", json!(ROOT))?;
    s.call(
        "checkpoint",
        Some(NODE),
        s.checkpoint("obstruction", json!(ROOT))?,
    )?;
    assert_eq!(s.read("next")?["checkpoint_id"], id);
    assert!(
        s.call("complete", None, json!({"deliverables":["proof.tex"]}))
            .is_err_and(|e| e.to_string().contains("pending"))
    );
    Ok(())
}

#[test]
fn live_basis_requires_a_pinned_reviewed_acceptance() -> Test {
    let s = Search::new("reviewed")?;
    s.admit()?;
    s.accept("proof", json!(ROOT))?;
    let ctx = s.read("strategy-context")?;
    let accepted = &ctx["context"]["evidence"]["acceptance:acceptance-000001"]["acceptance"];
    assert_eq!(accepted["status"], "accepted");
    let mut p = computational(&s)?;
    s.proposal("producer", "direct")?;
    p["slug"] = json!("producer");
    let dep = json!({"acceptance_id":"acceptance-000001","acceptance_digest":digest(accepted)?,"claim_digest":digest(&s.claim)?});
    p["computation"]["basis"]["dependencies"] = json!([dep]);
    let mut bad = p.clone();
    bad["computation"]["basis"]["dependencies"][0]["acceptance_digest"] = json!("0".repeat(64));
    assert!(s.adopt_proposal(bad).is_err());
    let admitted = s.adopt_proposal(p)?;
    assert_eq!(admitted["node_id"], "node-000002");
    Ok(())
}

#[test]
fn lean_preparation_reads_the_live_project_inventory() -> Test {
    let s = Search::new("reviewed")?;
    s.admit()?;
    s.call("begin", Some(NODE), json!({}))?;
    let dir = s.root.join("sample/deterministic/check");
    fs::create_dir_all(&dir)?;
    let run = || s.call("run", Some(NODE), json!({"kind":"lean","step_dir":"check"}));
    assert!(run().is_err_and(|e| e.to_string().contains("Missing Lean project")));
    fs::write(dir.join("lean-toolchain"), "leanprover/lean4:v4.19.0")?;
    assert!(run().is_err_and(|e| e.to_string().contains("one Lean project definition")));
    fs::write(dir.join("lakefile.toml"), "name = 'demo'")?;
    assert!(run().is_err_and(|e| !e.to_string().contains("one Lean project definition")));
    fs::write(dir.join("lean-toolchain"), "")?;
    assert!(run().is_err_and(|e| e.to_string().contains("invalid Lean project metadata")));
    assert_eq!(s.read("status")?["used_runs"], 0);
    Ok(())
}

#[test]
fn ranking_and_regenerated_openings_select_the_same_studied_strategy() -> Test {
    let s = Search::new("reviewed")?;
    let mut proposal = s.proposal("sample", "direct")?;
    let other = s.proposal("sample", "induction")?;
    proposal["studies"]["strategies"]
        .as_array_mut()
        .ok_or("studies")?
        .push(other["studies"]["strategies"][0].clone());
    s.adopt_proposal(proposal)?;
    let dir = s.root.join("sample");
    let scan = json!({"strategies":[{"name":"direct","entries":["first"],"verdict":"yes"},{"name":"induction","entries":["second"],"verdict":"yes"}]});
    fs::write(dir.join("preconditions.json"), serde_json::to_vec(&scan)?)?;
    plan_attack(&s.root, "sample")?;
    fs::write(
        dir.join("ranking.json"),
        serde_json::to_vec(
            &json!({"order":[{"strategy":"induction","cites":["shape.size"]},{"strategy":"direct","cites":["shape.size"]}]}),
        )?,
    )?;
    let next = s.read("next")?;
    assert_eq!(next["strategy"], "induction", "{next}");
    let stop = s.call("hook-stop", None, json!({"delivery_id":"x"}))?;
    assert_eq!(stop["next"]["strategy"], next["strategy"]);
    let mut stale = scan.clone();
    stale["strategies"][1]["entries"] = json!(["new"]);
    fs::write(dir.join("preconditions.json"), serde_json::to_vec(&stale)?)?;
    assert_ne!(s.read("next")?["action"], "execute_node");
    assert_ne!(
        s.call("hook-stop", None, json!({"delivery_id":"x"}))?["next"]["action"],
        "execute_node"
    );
    assert!(s.call("begin", Some(NODE), json!({})).is_err());
    fs::write(dir.join("preconditions.json"), serde_json::to_vec(&scan)?)?;
    assert_eq!(
        s.call("begin", Some(NODE), json!({}))?["reservation"]["strategy"],
        "induction"
    );
    Ok(())
}

#[test]
fn structured_retreat_requires_a_fired_predicate() -> Test {
    let s = Search::new("reviewed")?;
    let mut proposal = s.proposal("sample", "direct")?;
    let failure = json!({"kind":"strategy_failure","strategy_id":"direct"});
    proposal["retreat_criteria"] = json!([failure,{"kind":"move_limit","threshold":2}]);
    s.adopt_proposal(proposal)?;
    assert!(
        s.call("retreat", Some(NODE), json!({"criterion":failure}))
            .is_err()
    );
    assert!(
        s.call("retreat", Some(NODE), json!({"criterion":"move_limit"}))
            .is_err()
    );
    fs::write(
        s.root.join("sample/preconditions.json"),
        serde_json::to_vec(
            &json!({"strategies":[{"name":"direct","entries":["first"],"verdict":"no","failed_after_move":0,"note":"No direct argument."}]}),
        )?,
    )?;
    let retreat = s.call("retreat", Some(NODE), json!({"criterion":failure}))?;
    assert_eq!(retreat["criterion"], failure);
    assert_eq!(s.read("status")?["used_moves"], 0);
    Ok(())
}

#[test]
fn approved_version_one_result_requires_a_new_checkpoint() -> Test {
    let s = Search::new("reviewed")?;
    let golden: Value =
        serde_json::from_slice(include_bytes!("fixtures/v0950_golden_math_search.json"))?;
    let mut tree = golden["tree_before_deliver"].clone();
    let events = tree["events"].as_array_mut().ok_or("events")?;
    let index = events
        .iter()
        .position(|event| event["payload"]["command"] == "accept")
        .ok_or("acceptance")?;
    let checkpoint = events[index]["payload"]["target"].clone();
    events.truncate(index);
    s.replace(&tree)?;
    let next = s.read("next")?;
    assert_eq!(next["action"], "prepare_result");
    assert_eq!(next["step"], "recheckpoint");
    assert_eq!(next["checkpoint_id"], checkpoint);
    let stop = s.call("hook-stop", None, json!({"delivery_id":"historical"}))?;
    assert_eq!(stop["next"], next);
    Ok(())
}

#[test]
fn resumed_move_keeps_its_original_context_and_cannot_be_replaced_by_replanning() -> Test {
    let s = Search::new("reviewed")?;
    s.adopt_proposal(computational(&s)?)?;
    let job = project(&s)?;
    let movement = s.call("begin", Some(NODE), json!({}))?;
    s.call("pause", None, json!({}))?;
    assert!(s.call("run", Some(NODE), job.clone()).is_err());
    s.call("resume", None, control("continue-work"))?;
    let status = s.read("status")?;
    assert_eq!(
        status["move_reservations"]["move-node-000001-1"],
        movement["reservation"]
    );
    assert_eq!(status["reserved_moves"], 1);
    fs::write(s.root.join("sample/study/direct.md"), "different method")?;
    assert!(s.call("run", Some(NODE), job.clone()).is_err());
    fs::write(s.root.join("sample/study/direct.md"), "Plan the argument")?;
    s.call(
        "replan",
        None,
        json!({"made_progress":true,"deferred_node_ids":[NODE]}),
    )?;
    assert!(s.call("run", Some(NODE), job).is_err());
    assert_eq!(s.read("status")?["used_runs"], 0);
    Ok(())
}
