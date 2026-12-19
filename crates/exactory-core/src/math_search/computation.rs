//! Finite computation admission, frozen execution and historical decoding.
//! Inputs named node, run, proposal, and context are controller-owned projections.
//! Verified transitions require an authoritative review observation. The
//! controller supplies audited acceptances for the same snapshot. The node carries
//! the original proposal under `admission` and selected amendments under
//! `computation` and `foundation`. Its `basis_context` holds the original contract,
//! objective_id, routes, reviews, obligations, acceptances, checkpoints,
//! audited_acceptance_ids and independent_approvers from that transaction.

use super::reassessment::{
    ProspectiveReviewContext, Unverified, read_digest, read_list, read_strings, read_text, require,
    validate_fields, validate_inputs, validate_relative_path, validate_result_review,
};
use super::{
    BTreeMap, BTreeSet, CoreError, CoreResult, Duration, Instant, OUTPUT_LIMIT_BYTES, Path,
    PathBuf, SecureRandom, Serialize, Stdio, SystemRandom, Value, compute_canonical_digest,
    compute_sha256_hex, ensure_private_dir, fs, is_valid_step_dir_name, json,
    normalize_and_validate_scope, read_regular_file, read_regular_file_capped,
    read_strict_json_file, require_obj, validate_confined_relative_path_components, validate_slug,
    write_atomic_bytes, write_canonical_file,
};
use crate::fs_atomic::compute_file_hashes;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::Command;

fn read_count(v: &Value) -> CoreResult<u64> {
    v.as_u64()
        .ok_or_else(|| CoreError::Validation("Expected a nonnegative integer".into()))
}

fn read_positive(v: &Value) -> CoreResult<u64> {
    let n = read_count(v)?;
    require(n != 0, "Expected a positive integer")?;
    Ok(n)
}

fn validate_domain(domain: &Value, allow_named: bool) -> CoreResult<()> {
    match read_text(&domain["kind"])? {
        "named" if allow_named => validate_fields(domain, "kind name")?,
        "case_ids" => validate_fields(domain, "kind case_ids")?,
        "integer_interval" => {
            validate_fields(domain, "kind lower upper lower_inclusive upper_inclusive")?
        }
        "bounded_encoding" if !allow_named => {
            validate_fields(domain, "kind encoding_digest max_instances")?;
            read_digest(&domain["encoding_digest"])?;
        }
        _ => return Err(CoreError::Validation("Invalid domain kind".into())),
    }
    normalize_and_validate_scope(domain, !allow_named)?;
    Ok(())
}

fn validate_contract_fields(val: &Value, verification: bool, finite_proof: bool) -> CoreResult<()> {
    validate_fields(
        val,
        "schema_version domain basis preflight verification_plan",
    )?;
    require(
        val["schema_version"] == 1,
        "Unknown computation schema version",
    )?;
    validate_domain(&val["domain"], false)?;
    let basis = &val["basis"];
    let kind = read_text(&basis["kind"])?;
    match kind {
        "finite_residue" => validate_fields(
            basis,
            "kind deduction_digest dependencies completeness_acceptance_id bound_acceptance_id reduction_acceptance_id",
        )?,
        "root_finite_scope" | "diagnostic" | "standalone" | "counterexample" => validate_fields(
            basis,
            "kind deduction_digest dependencies completeness_acceptance_id bound_acceptance_id",
        )?,
        _ => return Err(CoreError::Validation("Invalid computation basis".into())),
    }
    read_digest(&basis["deduction_digest"])?;
    let mut ids = BTreeSet::new();
    for dependency in read_list(&basis["dependencies"])? {
        validate_fields(dependency, "acceptance_id acceptance_digest claim_digest")?;
        require(
            ids.insert(read_text(&dependency["acceptance_id"])?),
            "Duplicate computation dependency",
        )?;
        read_digest(&dependency["acceptance_digest"])?;
        read_digest(&dependency["claim_digest"])?;
    }
    let proof_encoding = val["domain"]["kind"] == "bounded_encoding"
        && (finite_proof || matches!(kind, "root_finite_scope" | "finite_residue"));
    for key in [
        "completeness_acceptance_id",
        "bound_acceptance_id",
        "reduction_acceptance_id",
    ] {
        let required = if key == "reduction_acceptance_id" {
            kind == "finite_residue"
        } else {
            proof_encoding
        };
        if required || !basis[key].is_null() {
            require(
                ids.contains(read_text(&basis[key])?),
                "Missing pinned basis dependency",
            )?;
        }
    }
    let pre = &val["preflight"];
    validate_fields(
        pre,
        "uncertainty inspected_evidence already_determined cheapest_sufficient_check failure_signal",
    )?;
    for key in ["uncertainty", "cheapest_sufficient_check", "failure_signal"] {
        read_text(&pre[key])?;
    }
    for d in read_strings(&pre["inspected_evidence"])? {
        super::validate_sha256_hex(d)?;
    }
    require(
        pre["already_determined"] == false || (verification && pre["already_determined"] == true),
        "Producers require an undetermined preflight",
    )?;
    let plan = &val["verification_plan"];
    validate_fields(
        plan,
        "certificate_shape checker_method producer_seconds checker_seconds checker_cap_seconds fallback max_input_bytes",
    )?;
    for key in ["certificate_shape", "checker_method", "fallback"] {
        read_text(&plan[key])?;
    }
    read_positive(&plan["max_input_bytes"])?;
    read_positive(&plan["producer_seconds"])?;
    require(
        read_positive(&plan["checker_seconds"])? <= read_positive(&plan["checker_cap_seconds"])?,
        "Checker cost exceeds the reviewed cap",
    )
}

/// Structural producer validation. Acceptance freshness is a live store check.
pub fn validate_computation_contract(val: &Value) -> CoreResult<Value> {
    validate_contract_fields(val, false, false)?;
    Ok(val.clone())
}

pub(super) fn is_finite_task(task: &Value) -> bool {
    matches!(
        task["kind"].as_str(),
        Some("finite_decision" | "finite_proof" | "counterexample_search")
    )
}

fn validate_necessity(necessity: &Value) -> CoreResult<()> {
    read_text(&necessity["stopping_condition"])?;
    let mut outcomes = BTreeSet::new();
    for item in read_list(&necessity["outcomes"])? {
        validate_fields(item, "outcome next_action")?;
        require(
            outcomes.insert(read_text(&item["outcome"])?),
            "Duplicate admitted outcome",
        )?;
        read_text(&item["next_action"])?;
    }
    require(
        outcomes.len() >= 2,
        "Two reviewed finite-task alternatives required",
    )
}

pub(super) fn validate_admitted_contract(
    c: &Value,
    p: &Value,
    verification: bool,
) -> CoreResult<()> {
    require(is_finite_task(&p["task"]), "Finite task required")?;
    validate_contract_fields(c, verification, p["task"]["kind"] == "finite_proof")?;
    let cap = read_positive(&p["limits"]["timeout_seconds"])?;
    for field in ["producer_seconds", "checker_cap_seconds"] {
        require(
            read_positive(&c["verification_plan"][field])? <= cap,
            "Verification plan exceeds admitted time",
        )?;
    }
    validate_necessity(&p["contribution"]["necessity"])?;
    let scope = &p["claim"]["scope"];
    let finite = matches!(
        scope["kind"].as_str(),
        Some("integer_interval" | "case_ids")
    );
    let kind = read_text(&c["basis"]["kind"])?;
    match kind {
        "root_finite_scope" | "finite_residue" => require(finite, "A finite target is required")?,
        "standalone" => require(
            p["category"] == "standalone" && p["contribution"]["standalone"].is_object(),
            "Missing reviewed standalone contribution",
        )?,
        "counterexample" => require(
            p["task"]["kind"] == "counterexample_search",
            "Counterexample task required",
        )?,
        _ => {}
    }
    if finite && c["domain"]["kind"] != "bounded_encoding" {
        require(
            c["domain"] == *scope,
            "Computation scope differs from the admitted scope",
        )?;
    }
    Ok(())
}

/// Borrow a single controller snapshot for the entire dependency walk.
pub(crate) struct ComputationSupportProjection<'a> {
    acceptances: &'a Value,
    checkpoints: &'a Value,
    routes: &'a Value,
}

pub(crate) fn build_computation_support_projection<'a>(
    acceptances: &'a Value,
    checkpoints: &'a Value,
    routes: &'a Value,
) -> ComputationSupportProjection<'a> {
    ComputationSupportProjection {
        acceptances,
        checkpoints,
        routes,
    }
}

impl<'a> ComputationSupportProjection<'a> {
    pub(crate) fn checkpoint(&self, id: &str) -> CoreResult<&'a Value> {
        let a = &self.acceptances[id];
        let cp_id = read_text(&a["checkpoint_id"])?;
        let cp = &self.checkpoints[cp_id];
        let digest = super::compute_checkpoint_canonical_digest(cp)?;
        require(
            cp["claim"].is_object()
                && a.get("id").is_none_or(|v| v == id)
                && cp.get("id").is_none_or(|v| v == cp_id)
                && cp
                    .get("obligation_id")
                    .is_none_or(|v| v == &a["obligation_id"])
                && a.get("verified_analytical_evidence")
                    .is_none_or(|v| v["checkpoint_sha256"] == digest)
                && a.pointer("/review/reviewed_packet_sha256")
                    .is_none_or(|pin| pin == &digest)
                && a.get("checkpoint_digest").is_none_or(|pin| pin == &digest),
            "Checkpoint or acceptance binding changed",
        )?;
        if let Some(candidate) = cp.get("result_candidate") {
            require(
                ["classification", "standard", "outcome"]
                    .iter()
                    .all(|key| candidate[*key] == a[*key])
                    && read_strings(&candidate["dependency_ids"])?
                        == read_strings(&a["dependency_ids"])?
                    && candidate["claim_identity"] == super::compute_claim_identity(&cp["claim"])?,
                "Reviewed result candidate changed",
            )?;
        }
        Ok(cp)
    }

    fn validate_residue(
        &self,
        graph: &Value,
        id: &str,
        node: &Value,
        supported: &BTreeSet<&str>,
    ) -> CoreResult<()> {
        let reduction = &self.acceptances[id];
        let cp = self.checkpoint(id)?;
        let rid = read_text(&cp["route_id"])?;
        let route = &self.routes[rid];
        let candidate = &cp["result_candidate"];
        let target = read_text(&node["obligation_id"])?;
        let root = read_text(&graph["contract"]["root_obligation"])?;
        let obligations = &graph["obligations"];
        let premises = read_strings(&route["premises"])?;
        require(
            reduction["outcome"] == "reduction"
                && reduction["route_id"] == rid
                && reduction["obligation_id"] == root
                && cp["kind"] == "reduction"
                && cp["claim"] == obligations[root]["claim"]
                && route["id"] == rid
                && route["status"] == "established"
                && route["conclusion"] == root
                && candidate["route_id"] == rid
                && candidate["premise_obligation_ids"] == route["premises"]
                && premises.contains(target)
                && !premises.contains(root)
                && obligations[target]["claim"] == node["claim"],
            "Missing or changed finite reduction",
        )?;
        let (digest, _) = super::build_canonical_route_review_packet_and_digest(
            read_text(&graph["objective_id"])?,
            &compute_canonical_digest(&graph["contract"])?,
            rid,
            route,
            |oid| super::compute_claim_identity(&obligations[oid]["claim"]).map(Some),
        )?;
        require(
            candidate["route_implication_digest"] == digest,
            "Reviewed implication changed",
        )?;
        let est = &route["establishment"];
        let review_id = read_text(&est["review_id"])?;
        let established = match read_text(&est["kind"])? {
            "reduction_acceptance" => {
                est["acceptance_id"] == id
                    && est["checkpoint_id"] == cp["id"]
                    && reduction["review_id"] == review_id
            }
            "route_review" => {
                let review = &graph["reviews"][review_id];
                est.get("acceptance_id").is_none()
                    && review["id"] == review_id
                    && review["target_id"] == rid
                    && review["decision"] == "approve"
                    && review["kind"] == "result"
                    && review["reviewed_packet_sha256"] == digest
                    && review
                        .get("blocking_objections")
                        .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
            }
            _ => false,
        };
        require(established, "Reduction route lacks a current establishment")?;
        for oid in premises {
            let scope = &obligations[oid]["claim"]["scope"];
            require(
                supported.contains(oid)
                    || (matches!(
                        scope["kind"].as_str(),
                        Some("case_ids" | "integer_interval")
                    ) && normalize_and_validate_scope(scope, false).is_ok()),
                "Unbounded residue premise",
            )?;
        }
        Ok(())
    }
}

/// The reducer supplies this projection from an audited store snapshot. No
/// identifiers from a submitted spec can add to the audited set.
pub(crate) fn validate_basis_context(c: &Value, p: &Value, node: &Value) -> CoreResult<()> {
    let graph = &node["basis_context"];
    let basis = &c["basis"];
    let projection = build_computation_support_projection(
        &graph["acceptances"],
        &graph["checkpoints"],
        &graph["routes"],
    );
    let deps = read_list(&basis["dependencies"])?;
    let mut stack = Vec::new();
    for dep in deps {
        let id = read_text(&dep["acceptance_id"])?;
        let accepted = &graph["acceptances"][id];
        let cp = projection.checkpoint(id)?;
        require(
            compute_canonical_digest(accepted)? == dep["acceptance_digest"]
                && compute_canonical_digest(&cp["claim"])? == dep["claim_digest"],
            "Pinned acceptance or checkpoint claim changed",
        )?;
        stack.push((id, false));
    }
    let mut supported = BTreeSet::new();
    if !stack.is_empty() {
        let audited = read_strings(&graph["audited_acceptance_ids"])?;
        let allowed = read_strings(&p["claim"]["assumption_ids"])?;
        let policy = read_text(&p["claim"]["proof_policy"])?;
        let mut visiting = BTreeSet::new();
        let mut complete = BTreeSet::new();
        while let Some((id, done)) = stack.pop() {
            if done {
                complete.insert(id);
                visiting.remove(id);
                continue;
            }
            if complete.contains(id) {
                continue;
            }
            let a = &graph["acceptances"][id];
            let cp = projection.checkpoint(id)?;
            let outcome = read_text(&a["outcome"])?;
            let standard = read_text(&a["standard"])?;
            let reduction =
                basis["kind"] == "finite_residue" && basis["reduction_acceptance_id"] == id;
            let sufficient = match read_text(&a["classification"])? {
                "analytical" => {
                    super::analytical::analytical_policy_allows(policy, outcome, standard)
                }
                "computational" => {
                    super::POLICIES.contains(&standard)
                        && super::policy_allows(policy, "computational", standard)
                }
                _ => false,
            };
            require(
                visiting.insert(id)
                    && audited.contains(id)
                    && a["status"] == "accepted"
                    && outcome == if reduction { "reduction" } else { "proof" }
                    && sufficient
                    && read_strings(&cp["claim"]["assumption_ids"])?.is_subset(&allowed),
                "Invalid, stale, cyclic or insufficient computation support",
            )?;
            if !reduction {
                supported.insert(read_text(&a["obligation_id"])?);
            }
            stack.push((id, true));
            stack.extend(
                read_strings(&a["dependency_ids"])?
                    .into_iter()
                    .map(|d| (d, false)),
            );
        }
    }
    match read_text(&basis["kind"])? {
        "root_finite_scope" => {
            let root = &graph["contract"]["original_claim"]["scope"];
            let target = &p["claim"]["scope"];
            let contained = match root["kind"].as_str() {
                Some("case_ids") if target["kind"] == "case_ids" => {
                    read_strings(&target["case_ids"])?.is_subset(&read_strings(&root["case_ids"])?)
                }
                Some("integer_interval") if target["kind"] == "integer_interval" => {
                    let child = normalize_and_validate_scope(target, false)?;
                    let parent = normalize_and_validate_scope(root, false)?;
                    child["lower"].as_i64() >= parent["lower"].as_i64()
                        && child["upper"].as_i64() <= parent["upper"].as_i64()
                }
                _ => false,
            };
            require(
                contained,
                "Root computation is not a finite subdomain of the original claim",
            )?;
        }
        "finite_residue" => {
            let reduction = read_text(&basis["reduction_acceptance_id"])?;
            require(
                deps.iter().any(|d| d["acceptance_id"] == reduction),
                "Missing pinned reduction",
            )?;
            projection.validate_residue(graph, reduction, node, &supported)?;
        }
        "standalone" => {
            let mut actors = BTreeSet::new();
            let mut attestations = BTreeSet::new();
            for reviewer in read_list(&graph["independent_approvers"])? {
                let actor = super::normalize_actor_id(read_text(&reviewer["actor_id"])?);
                let attestation = read_text(&reviewer["attestation_id"])?;
                require(
                    actor != super::normalize_actor_id(read_text(&p["author"]["actor_id"])?)
                        && p["author"]["attestation_id"] != attestation
                        && actors.insert(actor)
                        && attestations.insert(attestation),
                    "Standalone reviews must be independent",
                )?;
            }
            require(
                actors.len() >= 2,
                "Two independent standalone approvals required",
            )?;
        }
        _ => {}
    }
    Ok(())
}

fn read_admission(node: &Value) -> CoreResult<&Value> {
    read_text(&node["id"])?;
    read_text(&node["proposal_id"])?;
    require(
        matches!(
            node["status"].as_str(),
            Some("admitted" | "active" | "waiting" | "result_ready")
        ),
        "Expected an admitted nonterminal node",
    )?;
    let admission = node.get("admission").unwrap_or(node);
    if let Some(pin) = admission.get("proposal_digest") {
        read_digest(pin)?;
        require(
            node.get("proposal_digest").is_none_or(|d| d == pin),
            "Admitted proposal digest differs",
        )?;
    }
    require(
        node["claim"].is_object()
            && compute_canonical_digest(&node["claim"])? == read_digest(&node["claim_digest"])?
            && admission
                .get("claim")
                .is_none_or(|claim| claim == &node["claim"]),
        "Admitted claim changed",
    )?;
    Ok(admission)
}

fn unverified(root: &Path) -> ProspectiveReviewContext<'_> {
    ProspectiveReviewContext {
        current: &Value::Null,
        base_root: root,
        verifier: &Unverified,
    }
}

fn build_amendment_event(
    subject: &Value,
    spec: &Value,
    node: &Value,
    author: &Value,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    validate_inputs(&spec["inputs"])?;
    let digest = validate_result_review(
        &spec["review"],
        subject,
        read_digest(&node["claim_digest"])?,
        [author],
    )?;
    let standing = authority.verify("result", subject, &spec["review"], Some(&spec["inputs"]))?;
    Ok(
        json!({"subject":subject,"review":spec["review"],"digest":digest,"review_standing":standing}),
    )
}

pub fn validate_amend_computation_spec(
    node: &Value,
    spec: &Value,
    original_proposal: &Value,
    existing_amendments: &BTreeMap<String, Value>,
) -> CoreResult<Value> {
    check_amend_computation(
        node,
        spec,
        original_proposal,
        existing_amendments,
        &unverified(Path::new("")),
    )
}

fn check_amend_computation(
    node: &Value,
    spec: &Value,
    original_proposal: &Value,
    existing_amendments: &BTreeMap<String, Value>,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    validate_fields(spec, "proposal_digest computation review inputs")?;
    let admission = read_admission(node)?;
    let id = read_text(&node["id"])?;
    let p = original_proposal.get("record").unwrap_or(original_proposal);
    require(
        p["schema_version"] == 1
            && is_finite_task(&p["task"])
            && !existing_amendments.contains_key(id)
            && p["computation"].is_null()
            && node["computation"].is_null(),
        "Only unamended schema-1 finite proposals are eligible",
    )?;
    let digest = compute_canonical_digest(p)?;
    require(
        spec["proposal_digest"] == digest
            && node.get("proposal_digest").is_none_or(|d| d == &digest)
            && admission
                .get("proposal_digest")
                .is_none_or(|d| d == &digest)
            && original_proposal
                .get("id")
                .is_none_or(|id| id == &node["proposal_id"])
            && original_proposal.get("digest").is_none_or(|d| d == &digest),
        "Original proposal digest mismatch",
    )?;
    require(
        p["claim"] == node["claim"],
        "Amendment cannot change the claim",
    )?;
    for key in [
        "task",
        "limits",
        "budget",
        "account_id",
        "claim",
        "role",
        "author",
        "contribution",
        "category",
    ] {
        if let Some(expected) = admission.get(key) {
            require(expected == &p[key], "Admitted proposal changed")?;
        }
    }
    if !p["budget"]["account_id"].is_null() {
        require(
            p["budget"]["account_id"] == node["account_id"],
            "Account mismatch",
        )?;
    }
    validate_admitted_contract(&spec["computation"], p, p["role"] == "verification")?;
    validate_basis_context(&spec["computation"], p, node)?;
    let subject = json!({"node_id":id,"proposal_digest":digest,"computation":spec["computation"]});
    build_amendment_event(&subject, spec, node, &p["author"], authority)
}

pub fn validate_and_apply_amend_computation(
    node: &Value,
    spec: &Value,
    proposal: &Value,
    amendments: &mut BTreeMap<String, Value>,
) -> CoreResult<Value> {
    validate_and_apply_amend_computation_verified(
        node,
        spec,
        proposal,
        amendments,
        &unverified(Path::new("")),
    )
}

pub(crate) fn validate_and_apply_amend_computation_verified(
    node: &Value,
    spec: &Value,
    proposal: &Value,
    amendments: &mut BTreeMap<String, Value>,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    let event = check_amend_computation(node, spec, proposal, amendments, authority)?;
    amendments.insert(read_text(&node["id"])?.into(), event.clone());
    Ok(event)
}

#[derive(Serialize)]
pub(crate) struct VerifiedFoundationSnapshot {
    pub workspace: String,
    pub profile: String,
    pub revision: u64,
    pub snapshot_digest: String,
    pub preparation_digest: String,
    pub claim_binding: Value,
}

pub(crate) fn verify_foundation_against_store(
    f: &Value,
    node: &Value,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    validate_foundation(f, node)?;
    let mut observed = json!(authority.verifier.verify_foundation_against_store(f)?);
    observed["schema_version"] = json!(1);
    require(
        &observed == f,
        "Foundation differs from pinned workspace or preparation",
    )?;
    Ok(observed)
}

fn validate_foundation_evidence(entry: &Value) -> CoreResult<String> {
    if let Some(record) = entry.get("record_id") {
        validate_fields(entry, "record_id digest")?;
        read_digest(&entry["digest"])?;
        return Ok(read_text(record)?.into());
    }
    validate_fields(entry, "version_id source_id artifact locator")?;
    read_text(&entry["version_id"])?;
    read_text(&entry["source_id"])?;
    let artifact = &entry["artifact"];
    validate_fields(artifact, "sha256 size path media_type")?;
    read_digest(&artifact["sha256"])?;
    validate_relative_path(read_text(&artifact["path"])?)?;
    read_text(&artifact["media_type"])?;
    let size = read_positive(&artifact["size"])?;
    let locator = &entry["locator"];
    match read_text(&locator["kind"])? {
        "artifact" => validate_fields(locator, "kind")?,
        "span" | "text" => {
            let start = read_count(&locator["start"])?;
            let end = read_count(&locator["end"])?;
            require(
                start < end && end <= size,
                "Invalid foundation source range",
            )?;
            if locator["kind"] == "span" {
                read_digest(&locator["sha256"])?;
            } else {
                read_text(&locator["quote"])?;
            }
        }
        _ => {
            return Err(CoreError::Validation(
                "Unknown foundation source locator".into(),
            ));
        }
    }
    compute_canonical_digest(entry)
}

fn validate_foundation(f: &Value, node: &Value) -> CoreResult<()> {
    validate_fields(
        f,
        "schema_version workspace profile revision snapshot_digest preparation_digest claim_binding",
    )?;
    let workspace = read_text(&f["workspace"])?;
    require(
        f["schema_version"] == 1 && (workspace == "." || workspace.split('/').all(|p| p == "..")),
        "Invalid foundation version or workspace",
    )?;
    read_count(&f["revision"])?;
    read_digest(&f["snapshot_digest"])?;
    read_digest(&f["preparation_digest"])?;
    let binding = &f["claim_binding"];
    let role = node.get("role").unwrap_or(&node["admission"]["role"]);
    match read_text(&f["profile"])? {
        "research" => require(
            binding.is_null() && role != "verification",
            "Research requires the full objective",
        )?,
        "verification" => {
            validate_fields(binding, "root_claim_digest claim_digest evidence reason")?;
            read_digest(&binding["root_claim_digest"])?;
            read_text(&binding["reason"])?;
            let evidence = read_list(&binding["evidence"])?;
            let mut records = BTreeSet::new();
            for entry in evidence {
                require(
                    records.insert(validate_foundation_evidence(entry)?),
                    "Duplicate foundation evidence",
                )?;
            }
            let root = node
                .pointer("/basis_context/contract/original_claim")
                .map(compute_canonical_digest)
                .transpose()?;
            let root_digest = root
                .as_deref()
                .or_else(|| node["root_claim_digest"].as_str());
            require(
                role == "verification"
                    && binding["claim_digest"] == node["claim_digest"]
                    && root_digest == binding["root_claim_digest"].as_str()
                    && !evidence.is_empty()
                    && node
                        .get("root_claim_digest")
                        .is_none_or(|pin| pin == &binding["root_claim_digest"]),
                "Missing verification claim binding",
            )?;
        }
        _ => return Err(CoreError::Validation("Unknown foundation profile".into())),
    }
    Ok(())
}

pub fn validate_amend_foundation_spec(
    node: &Value,
    spec: &Value,
    prior_foundation: Option<&Value>,
) -> CoreResult<Value> {
    check_amend_foundation(node, spec, prior_foundation, &unverified(Path::new("")))
}

fn check_amend_foundation(
    node: &Value,
    spec: &Value,
    prior_foundation: Option<&Value>,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    validate_fields(spec, "subject review inputs")?;
    let admission = read_admission(node)?;
    let subject = &spec["subject"];
    validate_fields(
        subject,
        "node_id proposal_digest previous_snapshot_digest foundation reason",
    )?;
    read_text(&subject["reason"])?;
    require(
        subject["node_id"] == node["id"]
            && subject["proposal_digest"]
                == read_digest(
                    node.get("proposal_digest")
                        .unwrap_or(&admission["proposal_digest"]),
                )?
            && node["pending_work"] != true,
        "Amendment target changed or work is pending",
    )?;
    let prior = prior_foundation.filter(|f| !f.is_null());
    let f = &subject["foundation"];
    let snapshot = verify_foundation_against_store(f, node, authority)?;
    if let Some(prev) = prior {
        require(
            subject["previous_snapshot_digest"] == read_digest(&prev["snapshot_digest"])?
                && prev["workspace"] == f["workspace"]
                && prev["snapshot_digest"] != f["snapshot_digest"],
            "Foundation predecessor mismatch",
        )?;
    } else {
        require(
            subject["previous_snapshot_digest"].is_null(),
            "Unexpected previous foundation",
        )?;
    }
    let mut event = build_amendment_event(
        subject,
        spec,
        node,
        admission.get("author").unwrap_or(&node["author"]),
        authority,
    )?;
    event["verified_foundation"] = snapshot;
    Ok(event)
}

/// Store each amendment by its own digest and advance only the selection pointer.
pub fn validate_and_apply_amend_foundation(
    node: &Value,
    spec: &Value,
    amendments: &mut BTreeMap<String, Value>,
    selection: &mut BTreeMap<String, String>,
) -> CoreResult<Value> {
    validate_and_apply_amend_foundation_verified(
        node,
        spec,
        amendments,
        selection,
        &unverified(Path::new("")),
    )
}

pub(crate) fn validate_and_apply_amend_foundation_verified(
    node: &Value,
    spec: &Value,
    amendments: &mut BTreeMap<String, Value>,
    selection: &mut BTreeMap<String, String>,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    let id = read_text(&node["id"])?;
    let prior = if let Some(key) = selection.get(id) {
        Some(
            amendments
                .get(key)
                .and_then(|event| event.pointer("/subject/foundation"))
                .ok_or_else(|| CoreError::Validation("Selected foundation is missing".into()))?,
        )
    } else {
        node.pointer("/admission/foundation")
    };
    let event = check_amend_foundation(node, spec, prior, authority)?;
    let digest = read_digest(&event["digest"])?;
    require(
        !amendments.contains_key(digest),
        "Foundation amendment already exists",
    )?;
    amendments.insert(digest.into(), event.clone());
    selection.insert(id.into(), digest.into());
    Ok(event)
}

fn resolve_root(root: &Path) -> CoreResult<PathBuf> {
    super::ensure_confined_real_dir(root, "attack root")?;
    fs::canonicalize(root).map_err(|e| CoreError::format_io(root, e))
}

fn resolve_local(root: &Path, rel: &str) -> CoreResult<PathBuf> {
    validate_relative_path(rel)?;
    validate_confined_relative_path_components(root, rel, "local file")
}

#[derive(Clone, Copy)]
enum Inventory {
    Adoption,
    Step,
    Output,
}

fn collect_inventory(
    root: &Path,
    mode: Inventory,
) -> CoreResult<(BTreeSet<String>, BTreeSet<String>)> {
    let mut files = BTreeSet::new();
    let mut omitted = BTreeSet::new();
    let mut pending = vec![String::new()];
    while let Some(prefix) = pending.pop() {
        let dir = if prefix.is_empty() {
            root.to_owned()
        } else {
            resolve_local(root, &prefix)?
        };
        super::ensure_confined_real_dir(&dir, "file inventory")?;
        let entries = fs::read_dir(&dir).map_err(|e| CoreError::format_io(&dir, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| CoreError::format_io(&dir, e))?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| CoreError::Validation("Non-UTF-8 inventory path".into()))?;
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let kind = entry
                .file_type()
                .map_err(|e| CoreError::format_io(&dir, e))?;
            require(
                kind.is_file() || kind.is_dir(),
                "Symlink or special file in inventory",
            )?;
            let skip = match mode {
                Inventory::Adoption => {
                    name.starts_with('.')
                        || (kind.is_dir()
                            && matches!(
                                name.as_str(),
                                "__pycache__" | "node_modules" | "build" | "dist"
                            ))
                }
                Inventory::Step => {
                    (kind.is_dir() && matches!(name.as_str(), ".git" | ".lake" | "__pycache__"))
                        || (kind.is_file()
                            && matches!(
                                path.as_str(),
                                "result.json"
                                    | "inspection.log"
                                    | "axioms-check.lean"
                                    | "verification-review.json"
                            ))
                }
                Inventory::Output => false,
            };
            if skip {
                omitted.insert(path);
                continue;
            }
            validate_relative_path(&path)?;
            if kind.is_dir() {
                pending.push(path);
            } else {
                files.insert(path);
            }
        }
    }
    Ok((files, omitted))
}

fn validate_claim(claim: &Value) -> CoreResult<()> {
    validate_fields(
        claim,
        "statement quantifiers assumption_ids proof_policy scope",
    )?;
    read_text(&claim["statement"])?;
    if claim["quantifiers"].is_array() {
        read_strings(&claim["quantifiers"])?;
    } else {
        read_text(&claim["quantifiers"])?;
    }
    read_strings(&claim["assumption_ids"])?;
    require(
        matches!(
            read_text(&claim["proof_policy"])?,
            "reviewed" | "certificate" | "lean-kernel"
        ),
        "Unknown claim policy",
    )?;
    validate_domain(&claim["scope"], true)
}

fn validate_adoption_review(
    m: &Value,
    import_id: &str,
    inputs: &Value,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    let mut subject = require_obj(m, "mapping")?.clone();
    subject.remove("review");
    subject.remove("verification");
    let claim_digest = compute_canonical_digest(&m["claim"])?;
    let subject = Value::Object(subject);
    validate_result_review(&m["review"], &subject, &claim_digest, [])?;
    let mut observed =
        json!({"review_standing":authority.verify("result",&subject,&m["review"],Some(inputs))?});
    let verification = &m["verification"];
    if !verification.is_null() {
        validate_fields(verification, "proposal review allowance_review")?;
        let p = &verification["proposal"];
        let review = &verification["review"];
        let proposal_digest = compute_canonical_digest(p)?;
        require(
            p["role"] == "verification"
                && p["claim"] == m["claim"]
                && p["budget"]["mode"] != "renew",
            "Adopted verification must preserve the original claim",
        )?;
        validate_fields(
            review,
            "schema_version subject_digest claim_digest reviewer decision findings unresolved_objections",
        )?;
        validate_fields(
            &review["findings"],
            "root_connection mathematical_substance assumptions scope equivalence necessity novelty significance renewal_basis",
        )?;
        require(
            review["schema_version"] == 1
                && review["subject_digest"] == proposal_digest
                && review["claim_digest"] == claim_digest
                && review["decision"] == "approve"
                && read_list(&review["unresolved_objections"])?.is_empty()
                && review["reviewer"]["actor_id"] != p["author"]["actor_id"]
                && review["reviewer"]["attestation_id"] != p["author"]["attestation_id"],
            "Independent approval of the verification proposal is required",
        )?;
        let allowance = json!({"import_id":import_id,"snapshot_digest":m["snapshot_digest"],"claim_digest":claim_digest,
            "proposal_digest":proposal_digest,"limits":p["limits"]});
        validate_result_review(
            &verification["allowance_review"],
            &allowance,
            &claim_digest,
            [&p["author"]],
        )?;
        observed["proposal_standing"] = authority.verify("proposal", p, review, Some(inputs))?;
        observed["allowance_standing"] = authority.verify(
            "result",
            &allowance,
            &verification["allowance_review"],
            Some(inputs),
        )?;
    }
    Ok(observed)
}

fn build_import(
    m: &Value,
    root: &Path,
    number: usize,
    inputs: &Value,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    validate_fields(
        m,
        "attack_slug claim target_obligation logical_predecessor snapshot_digest snapshot_paths usage review verification",
    )?;
    let slug = read_text(&m["attack_slug"])?;
    validate_slug(slug)?;
    validate_claim(&m["claim"])?;
    for key in ["target_obligation", "logical_predecessor"] {
        if !m[key].is_null() {
            read_text(&m[key])?;
        }
    }
    let dir = resolve_local(root, slug)?;
    let paths = read_strings(&m["snapshot_paths"])?;
    let (actual, omitted) = collect_inventory(&dir, Inventory::Adoption)?;
    require(
        paths.contains("problem.json")
            && paths.contains("journal.jsonl")
            && actual.iter().map(String::as_str).eq(paths.iter().copied()),
        "Incomplete adoption snapshot",
    )?;
    let mut files = Vec::new();
    let mut count = 0;
    for rel in paths {
        let file = resolve_local(&dir, rel)?;
        let digest = if rel == "journal.jsonl" {
            let bytes = read_regular_file(&file)?;
            let journal =
                std::str::from_utf8(&bytes).map_err(|e| CoreError::Json(e.to_string()))?;
            for line in journal.lines().filter(|l| !l.trim().is_empty()) {
                let row = super::parse_strict_json(line, super::DEFAULT_JSON_MAX_DEPTH)?;
                require_obj(&row, "journal row")?;
                count += 1;
            }
            compute_sha256_hex(&bytes)
        } else {
            compute_file_hashes(&file)?.sha256_hex
        };
        files.push(json!({"path":rel,"digest":digest}));
    }
    let snapshot = json!({"files":files,"omitted_paths":omitted});
    require(
        m["snapshot_digest"] == compute_canonical_digest(&snapshot)?,
        "Legacy snapshot digest differs",
    )?;
    let usage = &m["usage"];
    validate_fields(usage, "moves runs")?;
    if !usage["moves"].is_null() {
        require(
            read_count(&usage["moves"])? >= count,
            "Historical moves omit journal entries",
        )?;
    }
    if !usage["runs"].is_null() {
        read_count(&usage["runs"])?;
    }
    let mut observation =
        validate_adoption_review(m, &format!("import-{number:06}"), inputs, authority)?;
    observation["snapshot"] = snapshot;
    observation["journal_moves"] = json!(count);
    observation["finished"] = json!(actual.contains("units/FINISHED.json"));
    observation["historical_usage"] =
        json!(if usage["runs"].is_null() || usage["moves"].is_null() {
            "unknown"
        } else {
            "known"
        });
    Ok(observation)
}

fn build_adoption(
    spec: &Value,
    attack_root: &Path,
    offset: usize,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    validate_fields(spec, "mappings inputs")?;
    validate_inputs(&spec["inputs"])?;
    let mappings = read_list(&spec["mappings"])?;
    require(
        (1..=64).contains(&mappings.len()),
        "Adoption requires 1 to 64 explicit mappings",
    )?;
    let root = resolve_root(attack_root)?;
    require(
        resolve_root(authority.base_root)? == root,
        "Adoption review workspace changed",
    )?;
    let mut slugs = BTreeSet::new();
    let mut observations = Vec::new();
    for (index, m) in mappings.iter().enumerate() {
        require(
            slugs.insert(read_text(&m["attack_slug"])?),
            "Duplicate adoption slug",
        )?;
        observations.push(build_import(
            m,
            &root,
            offset + index + 1,
            &spec["inputs"],
            authority,
        )?);
    }
    Ok(
        json!({"mappings":mappings,"observations":observations,"inputs":spec["inputs"],
        "execution_credit":false,"acceptance_credit":false}),
    )
}

pub fn validate_adopt_spec(spec: &Value, attack_root: &Path) -> CoreResult<Value> {
    build_adoption(spec, attack_root, 0, &unverified(attack_root))
}

pub fn validate_and_apply_adopt(
    spec: &Value,
    attack_root: &Path,
    imports: &mut BTreeMap<String, Value>,
) -> CoreResult<Value> {
    validate_and_apply_adopt_verified(spec, attack_root, imports, &unverified(attack_root))
}

pub(crate) fn validate_and_apply_adopt_verified(
    spec: &Value,
    attack_root: &Path,
    imports: &mut BTreeMap<String, Value>,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    if let Some(migration) = spec.get("historical_migration") {
        validate_fields(spec, "historical_migration")?;
        require(
            resolve_root(attack_root)? == resolve_root(authority.base_root)?,
            "Migration workspace changed",
        )?;
        let path = validate_confined_relative_path_components(
            attack_root,
            ".search/tree.json",
            "historical journal",
        )?;
        let event = validate_and_apply_historical_migration(
            &read_strict_json_file(&path)?,
            migration,
            authority,
        )?;
        let slug = read_text(&event["node"]["slug"])?;
        require(
            !imports.contains_key(slug),
            "Historical migration already applied",
        )?;
        imports.insert(slug.into(), event.clone());
        return Ok(event);
    }
    let validated = build_adoption(spec, attack_root, imports.len(), authority)?;
    let mappings = read_list(&validated["mappings"])?;
    let mut additions = BTreeMap::new();
    for (index, m) in mappings.iter().enumerate() {
        let slug = read_text(&m["attack_slug"])?;
        require(!imports.contains_key(slug), "Legacy mapping already exists")?;
        additions.insert(
            slug.to_owned(),
            json!({"mapping":m,"observation":validated["observations"][index]}),
        );
    }
    imports.extend(additions);
    Ok(validated)
}

const THREAD_VARIABLES: &[&str] = &[
    "OMP_NUM_THREADS",
    "OMP_THREAD_LIMIT",
    "OPENBLAS_NUM_THREADS",
    "MKL_NUM_THREADS",
    "NUMEXPR_NUM_THREADS",
    "VECLIB_MAXIMUM_THREADS",
    "RAYON_NUM_THREADS",
    "BLIS_NUM_THREADS",
];

fn build_environment(
    spec: &Value,
    workers: u64,
    dir: &Path,
) -> CoreResult<BTreeMap<String, String>> {
    let mut env = BTreeMap::from([
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("LANG".into(), "C".into()),
        (
            "EXACTORY_OUTPUT_DIR".into(),
            format!("{}/output", dir.display()),
        ),
        ("TMPDIR".into(), format!("{}/build", dir.display())),
        ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
    ]);
    for (name, val) in require_obj(&spec["environment"], "environment")? {
        let key = name.as_str();
        require(
            key.starts_with(|ch: char| ch.is_ascii_uppercase())
                && key
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                && ![
                    "SECRET",
                    "TOKEN",
                    "PASSWORD",
                    "PASSWD",
                    "CREDENTIAL",
                    "API_KEY",
                    "APIKEY",
                    "PRIVATE_KEY",
                    "ACCESS_KEY",
                    "AUTH",
                    "COOKIE",
                    "THREAD",
                    "WORKER",
                ]
                .iter()
                .any(|word| key.contains(word))
                && ![
                    "LD_",
                    "DYLD_",
                    "PYTHON",
                    "BASH",
                    "EXACTORY_",
                    "LEAN",
                    "LAKE",
                    "ELAN",
                    "OMP_",
                    "MKL_",
                    "OPENBLAS_",
                    "NUMEXPR_",
                    "RAYON_",
                    "GOMP_",
                ]
                .iter()
                .any(|p| key.starts_with(p))
                && !matches!(
                    key,
                    "ENV"
                        | "SHELLOPTS"
                        | "IFS"
                        | "CDPATH"
                        | "HOME"
                        | "TMP"
                        | "TEMP"
                        | "TMPDIR"
                        | "GOMAXPROCS"
                        | "NODE_OPTIONS"
                        | "RUBYOPT"
                        | "PERL5OPT"
                ),
            "Reserved or secret execution environment name",
        )?;
        let value = val
            .as_str()
            .filter(|v| !v.contains('\0'))
            .ok_or_else(|| CoreError::Validation("Invalid environment value".into()))?;
        if key == "PATH" {
            for path in value.split(':') {
                require(
                    Path::new(path).is_absolute()
                        && !path.split('/').any(|c| matches!(c, "." | "..")),
                    "PATH must contain absolute directories",
                )?;
            }
        }
        env.insert(name.clone(), value.to_owned());
    }
    for key in THREAD_VARIABLES {
        env.insert((*key).into(), workers.to_string());
    }
    Ok(env)
}

fn read_mode(path: &Path) -> CoreResult<u32> {
    let meta = fs::symlink_metadata(path).map_err(|e| CoreError::format_io(path, e))?;
    require(meta.is_file(), "Expected a regular file")?;
    #[cfg(unix)]
    {
        require(
            meta.mode() & 0o7000 == 0,
            "Special permissions are prohibited",
        )?;
        Ok(meta.mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        Ok(0o600)
    }
}

fn validate_run_fields(spec: &Value) -> CoreResult<&str> {
    let kind = read_text(&spec["kind"])?;
    let extra = match kind {
        "command" => "argv",
        "certificate" => "input_review input_modes",
        "lean" => {
            "input_review input_modes requested_declaration requested_type toolchain_inventory_digest inspection_source_digest"
        }
        _ => return Err(CoreError::Validation("Unknown workload kind".into())),
    };
    validate_fields(
        spec,
        &format!(
            "kind step_dir artifacts external_dependencies environment dependency_enumeration timeout_seconds expected_outputs {extra}"
        ),
    )?;
    let step = read_text(&spec["step_dir"])?;
    validate_relative_path(step)?;
    require(is_valid_step_dir_name(step), "Invalid step directory")?;
    read_text(&spec["dependency_enumeration"])?;
    for path in read_strings(&spec["expected_outputs"])? {
        validate_relative_path(path)?;
    }
    Ok(kind)
}

fn validate_run_admission<'a>(
    node: &'a Value,
    spec: &Value,
    kind: &str,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<(&'a Value, &'a Value, Value)> {
    let p = read_admission(node)?;
    let task = &p["task"];
    let c = node.get("computation").unwrap_or(&p["computation"]);
    let timeout = read_positive(&spec["timeout_seconds"])?;
    require(
        timeout <= read_positive(&p["limits"]["timeout_seconds"])?
            && Instant::now()
                .checked_add(Duration::from_secs(timeout))
                .is_some(),
        "Timeout exceeds admission",
    )?;
    if is_finite_task(task) {
        validate_admitted_contract(c, p, kind != "command" && p["role"] == "verification")?;
        validate_basis_context(c, p, node)?;
        if kind != "command" {
            require(
                timeout <= read_positive(&c["verification_plan"]["checker_cap_seconds"])?,
                "Checker cap exceeded",
            )?;
        }
        if let Some(pin) = node.get("computation_digest") {
            require(
                pin == &compute_canonical_digest(c)?,
                "Effective computation changed",
            )?;
        }
    } else {
        require(
            task["kind"] == "proof" && kind != "command" && c.is_null(),
            "Generic execution requires finite admission",
        )?;
    }
    require(
        node["current_account"] != false
            && node["historical_usage"] != "unknown"
            && node["pending_work"] != true
            && node["probe_origin"] != true
            && node["stale_plan"] != true,
        "Workload authorization is stale",
    )?;
    if let Some(remaining) = node.get("remaining_runs") {
        require(
            read_count(remaining)? >= if kind == "lean" { 2 } else { 1 },
            "Insufficient command units",
        )?;
    }
    let mut review_standing = Value::Null;
    if kind == "command" {
        require(
            p["role"] != "verification"
                && node["role"] != "verification"
                && node["purpose"] != "verification",
            "Verification cannot launch a producer",
        )?;
    } else {
        read_text(&spec["environment"]["PATH"])?;
        let mut unsigned = require_obj(spec, "spec")?.clone();
        unsigned.remove("input_review");
        let subject =
            json!({"node_id":node["id"],"task":task,"spec_without_input_review":unsigned});
        validate_result_review(
            &spec["input_review"],
            &subject,
            read_digest(&node["claim_digest"])?,
            [p.get("author").unwrap_or(&node["author"])],
        )?;
        review_standing = authority.verify("result", &subject, &spec["input_review"], None)?;
    }
    Ok((p, c, review_standing))
}

struct FrozenFile {
    bytes: Vec<u8>,
    mode: u32,
}

fn capture_artifacts(
    root: &Path,
    step: &str,
    spec: &Value,
    mut remaining: u64,
) -> CoreResult<BTreeMap<String, FrozenFile>> {
    let mut inputs = BTreeMap::new();
    let (required, _) = collect_inventory(&resolve_local(root, step)?, Inventory::Step)?;
    for item in read_list(&spec["artifacts"])? {
        validate_fields(item, "path digest role")?;
        let rel = read_text(&item["path"])?;
        require(
            !inputs.contains_key(rel)
                && matches!(
                    read_text(&item["role"])?,
                    "proof"
                        | "source"
                        | "study"
                        | "certificate"
                        | "checker"
                        | "theorem"
                        | "toolchain"
                        | "input"
                ),
            "Unknown role or duplicate artifact",
        )?;
        let path = resolve_local(root, rel)?;
        let mode = read_mode(&path)?;
        let bytes = read_regular_file_capped(&path, remaining)?;
        remaining -= bytes.len() as u64;
        require(
            !bytes.is_empty() && compute_sha256_hex(&bytes) == read_digest(&item["digest"])?,
            "Input digest changed",
        )?;
        inputs.insert(rel.to_owned(), FrozenFile { bytes, mode });
    }
    require(
        !required.is_empty()
            && required
                .iter()
                .all(|file| inputs.contains_key(&format!("{step}/{file}"))),
        "Incomplete local dependency inventory",
    )?;
    Ok(inputs)
}

fn collect_external_bindings(root: &Path, spec: &Value) -> CoreResult<BTreeMap<PathBuf, String>> {
    let mut pins = BTreeMap::new();
    for item in read_list(&spec["external_dependencies"])? {
        validate_fields(item, "path digest")?;
        let path = Path::new(read_text(&item["path"])?);
        require(
            path.is_absolute()
                && !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "Expected an absolute dependency",
        )?;
        let canonical = fs::canonicalize(path).map_err(|e| CoreError::format_io(path, e))?;
        require(
            !canonical.starts_with(root) && canonical == path,
            "Local or aliased external dependency",
        )?;
        let digest = compute_file_hashes(path)?.sha256_hex;
        require(
            digest == read_digest(&item["digest"])? && pins.insert(canonical, digest).is_none(),
            "External dependency changed or duplicated",
        )?;
    }
    Ok(pins)
}

fn resolve_program(raw: &str, path: &str, root: &Path) -> CoreResult<PathBuf> {
    let program = if raw.contains('/') {
        PathBuf::from(raw)
    } else {
        path.split(':')
            .map(|p| Path::new(p).join(raw))
            .find(|p| p.is_file())
            .ok_or_else(|| CoreError::Validation("Executable missing from declared PATH".into()))?
    };
    super::is_trusted_production_executable(&program, root)
        .ok_or_else(|| CoreError::Validation("Untrusted external executable".into()))
}

fn build_lean_inspection(
    spec: &Value,
    files: &BTreeMap<String, FrozenFile>,
    step: &str,
) -> CoreResult<String> {
    let description = files
        .get(&format!("{step}/step.json"))
        .ok_or_else(|| CoreError::Validation("Missing Lean step".into()))?;
    let description = super::parse_strict_json(
        std::str::from_utf8(&description.bytes).map_err(|e| CoreError::Json(e.to_string()))?,
        super::DEFAULT_JSON_MAX_DEPTH,
    )?;
    let declaration = read_text(&spec["requested_declaration"])?;
    let ty = read_text(&spec["requested_type"])?;
    let file = description["file"].as_str().unwrap_or("Main.lean");
    validate_relative_path(file)?;
    let module = file
        .strip_suffix(".lean")
        .ok_or_else(|| CoreError::Validation("Expected Lean source".into()))?
        .replace('/', ".");
    require(
        super::is_valid_lean_qualified_identifier(declaration, false)
            && super::is_valid_lean_qualified_identifier(&module, false)
            && description["theorem"] == declaration
            && !ty.contains(['\n', '\r'])
            && files.contains_key(&format!("{step}/{file}"))
            && files.contains_key(&format!("{step}/lean-toolchain"))
            && !files.contains_key(&format!("{step}/axioms-check.lean")),
        "Lean inspection does not match the frozen theorem",
    )?;
    let inspection = format!(
        "import {module}\n#eval IO.println \"EXACTORY_TYPE_BEGIN\"\n#check @{declaration}\n#eval IO.println \"EXACTORY_TYPE_END\"\ntheorem exactory_correspondence : {ty} := @{declaration}\n#print axioms {declaration}\n#print axioms exactory_correspondence\n"
    );
    require(
        compute_sha256_hex(inspection.as_bytes())
            == read_digest(&spec["inspection_source_digest"])?,
        "Lean inspection source changed",
    )?;
    Ok(inspection)
}

fn project_inventory(project: &Path) -> CoreResult<Value> {
    super::ensure_confined_real_dir(project, "Lean project")?;
    let mut files = Vec::new();
    let mut lakefiles = 0;
    for name in [
        "lean-toolchain",
        "lakefile.lean",
        "lakefile.toml",
        "lake-manifest.json",
    ] {
        let Some(bytes) = crate::fs_atomic::read_confined_regular_file(project, name)? else {
            require(name != "lean-toolchain", "Missing Lean toolchain")?;
            continue;
        };
        let text = std::str::from_utf8(&bytes).map_err(|e| CoreError::Validation(e.to_string()))?;
        require(
            !text.trim().is_empty() && !text.contains('\0'),
            "Empty or invalid Lean project metadata",
        )?;
        if name.starts_with("lakefile.") {
            lakefiles += 1;
        }
        files.push(json!({"path":name,"digest":compute_sha256_hex(&bytes)}));
    }
    require(lakefiles == 1, "Expected one Lean project definition")?;
    Ok(
        json!({"root":project,"files":files,"project_digest":compute_canonical_digest(&json!(files))?}),
    )
}

/// Hash project metadata without evaluating an untrusted Lake configuration.
pub(crate) fn resolve_live_lean_toolchain_inventory(
    attack_root: &Path,
    slug: &str,
) -> CoreResult<Value> {
    validate_slug(slug)?;
    let root = resolve_root(attack_root)?;
    let node = resolve_local(&root, slug)?;
    if node
        .join("lean-toolchain")
        .try_exists()
        .map_err(|e| CoreError::format_io(&node, e))?
    {
        return project_inventory(&node);
    }
    let steps = resolve_local(&node, "deterministic")?;
    let mut project = None;
    for entry in fs::read_dir(&steps).map_err(|e| CoreError::format_io(&steps, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(&steps, e))?;
        if entry
            .file_type()
            .map_err(|e| CoreError::format_io(&steps, e))?
            .is_dir()
            && entry
                .path()
                .join("lean-toolchain")
                .try_exists()
                .map_err(|e| CoreError::format_io(&steps, e))?
        {
            require(
                project.is_none(),
                "Multiple Lean projects require a specific step",
            )?;
            project = Some(entry.path());
        }
    }
    project_inventory(&project.ok_or_else(|| CoreError::Validation("Missing Lean project".into()))?)
}

fn bind_lean_inventory(run: &mut Value, inventory: &Value) -> CoreResult<()> {
    require(
        compute_canonical_digest(inventory)? == read_digest(&run["toolchain_inventory_digest"])?,
        "Lean inventory differs from review",
    )?;
    run["toolchain_inventory"] = inventory.clone();
    Ok(())
}

fn validate_toolchain(inventory: &Value, pin: &Value, lake: &Path) -> CoreResult<()> {
    require(
        compute_canonical_digest(inventory)? == read_digest(pin)?,
        "Toolchain inventory mismatch",
    )?;
    let root = Path::new(read_text(&inventory["root"])?);
    if inventory.get("project_digest").is_some() {
        return require(
            project_inventory(root)? == *inventory,
            "Lean project metadata changed",
        );
    }
    validate_fields(inventory, "root files")?;
    require(
        root.is_absolute() && lake == root.join("bin/lake"),
        "Lake installation changed",
    )?;
    let (files, _) = collect_inventory(root, Inventory::Output)?;
    let mut seen = BTreeSet::new();
    for item in read_list(&inventory["files"])? {
        validate_fields(item, "path digest")?;
        let rel = read_text(&item["path"])?;
        require(
            seen.insert(rel)
                && compute_file_hashes(&resolve_local(root, rel)?)?.sha256_hex
                    == read_digest(&item["digest"])?,
            "Toolchain file changed",
        )?;
    }
    require(
        files.iter().map(String::as_str).eq(seen),
        "Toolchain membership changed",
    )
}

/// Not cloneable or externally constructible. Launch consumes the frozen reservation.
pub struct PreparedRun {
    staging: Option<StagedSnapshot>,
    root: PathBuf,
    dir: PathBuf,
    step: String,
    run: Value,
    manifest: Value,
    commands: Vec<Vec<String>>,
    environment: BTreeMap<String, String>,
    pins: BTreeMap<PathBuf, String>,
    toolchain: Option<Value>,
}

impl PreparedRun {
    pub(crate) fn promote(&mut self) -> CoreResult<()> {
        if let Some(staging) = &self.staging {
            require(
                read_strict_json_file(&staging.path.join("config.json"))?["run"] == self.run,
                "Reservation changed",
            )?;
            promote_staged_snapshot(&staging.path, &self.dir)?;
            self.staging = None;
        }
        Ok(())
    }

    pub fn reservation(&self) -> &Value {
        &self.run
    }

    fn resolve_argument(
        &self,
        arg: &str,
        program: bool,
        inputs: &BTreeMap<String, FrozenFile>,
    ) -> CoreResult<String> {
        let path = Path::new(arg);
        let rel = if path.is_absolute() {
            if let Ok(local) = path.strip_prefix(&self.root) {
                local.to_string_lossy().into_owned()
            } else {
                require(
                    !path
                        .components()
                        .any(|c| c == std::path::Component::ParentDir)
                        && (program || self.pins.contains_key(path)),
                    "Unpinned absolute argument",
                )?;
                return Ok(arg.to_owned());
            }
        } else {
            require(
                !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
                "Traversal in command argument",
            )?;
            if !program || !arg.contains('/') {
                return Ok(arg.to_owned());
            }
            format!("{}/{}", self.step, arg.strip_prefix("./").unwrap_or(arg))
        };
        validate_relative_path(&rel)?;
        let file = inputs
            .get(&rel)
            .ok_or_else(|| CoreError::Validation("Undeclared local argument".into()))?;
        require(
            !program || file.mode & 0o111 != 0,
            "Local executable lacks execute permission",
        )?;
        Ok(self
            .dir
            .join("build")
            .join(rel)
            .to_string_lossy()
            .into_owned())
    }

    fn prepare_commands(
        &mut self,
        spec: &Value,
        files: &BTreeMap<String, FrozenFile>,
    ) -> CoreResult<Option<String>> {
        let kind = read_text(&spec["kind"])?;
        let mut inspection = None;
        match kind {
            "command" => {
                let mut argv = Vec::new();
                for (index, arg) in read_list(&spec["argv"])?.iter().enumerate() {
                    argv.push(self.resolve_argument(read_text(arg)?, index == 0, files)?);
                }
                require(!argv.is_empty(), "Missing executable")?;
                self.commands.push(argv);
            }
            "certificate" => {
                require(
                    files
                        .get(&format!("{}/check.sh", self.step))
                        .is_some_and(|f| f.mode & 0o111 != 0),
                    "Missing executable check.sh",
                )?;
                self.commands
                    .push(vec!["/bin/sh".into(), "check.sh".into()]);
            }
            _ => {
                inspection = Some(build_lean_inspection(spec, files, &self.step)?);
                self.commands.push(vec!["lake".into(), "build".into()]);
                self.commands.push(vec![
                    "lake".into(),
                    "env".into(),
                    "lean".into(),
                    "axioms-check.lean".into(),
                ]);
            }
        }
        for command in &mut self.commands {
            if Path::new(&command[0]).starts_with(self.dir.join("build")) {
                continue;
            }
            let program = resolve_program(&command[0], &self.environment["PATH"], &self.root)?;
            if kind != "command" {
                require(
                    self.pins.contains_key(&program),
                    "Verification executable must be pinned",
                )?;
            }
            if kind == "lean" {
                if self
                    .toolchain
                    .as_ref()
                    .is_some_and(|i| i.get("project_digest").is_some())
                {
                    let lean = resolve_program("lean", &self.environment["PATH"], &self.root)?;
                    require(
                        self.pins.contains_key(&lean) && lean.parent() == program.parent(),
                        "The reviewed Lean installation must pin both Lake and Lean",
                    )?;
                }
                validate_toolchain(
                    self.toolchain.as_ref().unwrap_or(&Value::Null),
                    &spec["toolchain_inventory_digest"],
                    &program,
                )?;
            }
            self.pins
                .insert(program.clone(), compute_file_hashes(&program)?.sha256_hex);
            command[0] = program.to_string_lossy().into_owned();
        }
        Ok(inspection)
    }
}

struct StagedSnapshot {
    path: PathBuf,
    // An exclusive lease distinguishes a concurrent preparer from a crash.
    _lease: fs::File,
}

fn staging_identity(path: &Path) -> CoreResult<&str> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let (id, nonce) = name
        .strip_prefix(".staging-")
        .and_then(|s| s.rsplit_once('-'))
        .ok_or_else(|| CoreError::Validation("Invalid staging name".into()))?;
    validate_slug(id)?;
    require(
        nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid staging nonce",
    )?;
    super::ensure_confined_real_dir(path, "staged snapshot")?;
    let intent = read_strict_json_file(&path.join("staging.json"))?;
    require(
        intent == json!({"schema_version":1,"run_id":id,"nonce":nonce}),
        "Mismatched staging intent",
    )?;
    for entry in fs::read_dir(path).map_err(|e| CoreError::format_io(path, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(path, e))?;
        let kind = entry
            .file_type()
            .map_err(|e| CoreError::format_io(path, e))?;
        let safe = match entry.file_name().to_str() {
            Some("input" | "output" | "build") => kind.is_dir(),
            Some("staging.json" | "manifest.json" | "config.json" | "stage.lock") => kind.is_file(),
            _ => false,
        };
        require(safe, "Unexpected execution evidence in staging")?;
    }
    let output = path.join("output");
    if output.exists() {
        require(
            fs::read_dir(&output)
                .map_err(|e| CoreError::format_io(&output, e))?
                .next()
                .is_none(),
            "Unexpected output in staging",
        )?;
    }
    Ok(id)
}

fn check_runs_dir(runs: &Path) -> CoreResult<()> {
    require(
        runs.ends_with(".search/runs"),
        "Expected the controller runs directory",
    )?;
    let parent = runs
        .parent()
        .ok_or_else(|| CoreError::Validation("Missing search directory".into()))?;
    super::ensure_confined_real_dir(parent, "search directory")?;
    super::ensure_confined_real_dir(runs, "runs directory")
}

/// Call under the controller writer lock. Only a recognized, idle staging
/// intent with no launch or receipt files can be removed.
pub(crate) fn cleanup_orphan_staging_dirs(runs_dir: &Path) -> CoreResult<Vec<String>> {
    check_runs_dir(runs_dir)?;
    let mut removed = Vec::new();
    for entry in fs::read_dir(runs_dir).map_err(|e| CoreError::format_io(runs_dir, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(runs_dir, e))?;
        let path = entry.path();
        let Some(name) = entry
            .file_name()
            .into_string()
            .ok()
            .filter(|n| n.starts_with(".staging-"))
        else {
            continue;
        };
        if staging_identity(&path).is_err() {
            continue;
        }
        let Ok(lease) = fs::OpenOptions::new()
            .write(true)
            .open(path.join("stage.lock"))
        else {
            continue;
        };
        if lease.try_lock().is_err() || staging_identity(&path).is_err() {
            continue;
        }
        fs::remove_dir_all(&path).map_err(|e| CoreError::format_io(&path, e))?;
        removed.push(name);
    }
    removed.sort();
    Ok(removed)
}

fn staging_manifest(dir: &Path) -> CoreResult<Value> {
    let mut entries = Vec::new();
    for name in ["input", "build"] {
        let root = dir.join(name);
        for rel in collect_inventory(&root, Inventory::Output)?.0 {
            let path = resolve_local(&root, &rel)?;
            entries.push(json!({"path":format!("{name}/{rel}"),"digest":compute_file_hashes(&path)?.sha256_hex,"mode":read_mode(&path)?}));
        }
    }
    Ok(
        json!({"config_sha256":compute_file_hashes(&dir.join("config.json"))?.sha256_hex,"files":entries}),
    )
}

fn require_absent(path: &Path) -> CoreResult<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::format_io(path, e)),
        Ok(_) => Err(CoreError::Validation("Run directory already exists".into())),
    }
}

/// Publish only after the controller has durably committed the reservation.
pub(crate) fn promote_staged_snapshot(staging_dir: &Path, final_dir: &Path) -> CoreResult<()> {
    let runs = final_dir
        .parent()
        .ok_or_else(|| CoreError::Validation("Missing runs directory".into()))?;
    check_runs_dir(runs)?;
    require(
        staging_dir.parent() == Some(runs),
        "Staging directory is not a sibling",
    )?;
    let id = staging_identity(staging_dir)?;
    require(
        final_dir == runs.join(id)
            && read_strict_json_file(&staging_dir.join("config.json"))?["run"]["id"] == id
            && read_strict_json_file(&staging_dir.join("manifest.json"))?
                == staging_manifest(staging_dir)?,
        "Staged run changed",
    )?;
    require_absent(final_dir)?;
    fs::rename(staging_dir, final_dir).map_err(|e| CoreError::format_io(final_dir, e))?;
    #[cfg(unix)]
    fs::File::open(runs)
        .and_then(|f| f.sync_all())
        .map_err(|e| CoreError::format_io(runs, e))?;
    Ok(())
}

fn publish_snapshot(
    prepared: &PreparedRun,
    files: BTreeMap<String, FrozenFile>,
    inspection: Option<String>,
) -> CoreResult<StagedSnapshot> {
    ensure_private_dir(&prepared.root.join(".search"))?;
    let runs = prepared.root.join(".search/runs");
    ensure_private_dir(&runs)?;
    require_absent(&prepared.dir)?;
    cleanup_orphan_staging_dirs(&runs)?;
    let id = read_text(&prepared.run["id"])?;
    let mut nonce = [0u8; 16];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| CoreError::Validation("Cannot generate a staging nonce".into()))?;
    let nonce = hex::encode(nonce);
    let path = runs.join(format!(".staging-{id}-{nonce}"));
    let dir = &path;
    fs::create_dir(dir).map_err(|e| CoreError::format_io(dir, e))?;
    ensure_private_dir(dir)?;
    let lease =
        fs::File::create_new(dir.join("stage.lock")).map_err(|e| CoreError::format_io(dir, e))?;
    lease.lock().map_err(|e| CoreError::format_io(dir, e))?;
    write_canonical_file(
        &dir.join("staging.json"),
        &json!({"schema_version":1,"run_id":id,"nonce":nonce}),
        false,
    )?;
    for name in ["input", "build", "output"] {
        ensure_private_dir(&dir.join(name))?;
    }
    for (rel, file) in files {
        for name in ["input", "build"] {
            let path = dir.join(name).join(&rel);
            if let Some(parent) = path.parent() {
                ensure_private_dir(parent)?;
            }
            require(
                !path
                    .try_exists()
                    .map_err(|e| CoreError::format_io(&path, e))?,
                "Duplicate snapshot path",
            )?;
            write_atomic_bytes(&path, &file.bytes, false)?;
            #[cfg(unix)]
            fs::set_permissions(&path, fs::Permissions::from_mode(file.mode))
                .map_err(|e| CoreError::format_io(&path, e))?;
        }
    }
    if let Some(source) = inspection {
        write_atomic_bytes(
            &dir.join("build")
                .join(&prepared.step)
                .join("axioms-check.lean"),
            source.as_bytes(),
            false,
        )?;
    }
    write_canonical_file(
        &dir.join("config.json"),
        &json!({"run":prepared.run,"inputs":prepared.manifest,"toolchain_inventory":prepared.toolchain}),
        false,
    )?;
    prepared.verify_files(dir, true)?;
    write_canonical_file(&dir.join("manifest.json"), &staging_manifest(dir)?, false)?;
    Ok(StagedSnapshot {
        path,
        _lease: lease,
    })
}

pub fn validate_run_spec_and_prepare_snapshot(
    attack_root: &Path,
    node: &Value,
    spec: &Value,
    run_id: &str,
) -> CoreResult<PreparedRun> {
    validate_run_spec_and_prepare_snapshot_verified(
        attack_root,
        node,
        spec,
        run_id,
        &unverified(attack_root),
    )
}

pub(crate) fn validate_run_spec_and_prepare_snapshot_verified(
    attack_root: &Path,
    node: &Value,
    spec: &Value,
    run_id: &str,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<PreparedRun> {
    validate_slug(run_id)?;
    if node.get("historical_document_digest").is_some() {
        let reservation = read_text(&node["reservation_id"])?;
        require(
            !read_strings(&node["historical_reserved_move_ids"])?.contains(reservation)
                && !read_strings(&node["historical_run_ids"])?.contains(run_id),
            "Historical continuation requires a new reservation and run",
        )?;
    }
    let kind = validate_run_fields(spec)?;
    require(
        resolve_root(attack_root)? == resolve_root(authority.base_root)?,
        "Run review workspace changed",
    )?;
    let (p, c, standing) = validate_run_admission(node, spec, kind, authority)?;
    let root = resolve_root(attack_root)?;
    let slug = read_text(node.get("attack_slug").unwrap_or(&node["slug"]))?;
    validate_slug(slug)?;
    let step = format!("{slug}/deterministic/{}", read_text(&spec["step_dir"])?);
    let dir = root.join(".search/runs").join(run_id);
    let workers = read_positive(&p["limits"]["workers"])?;
    let environment = build_environment(spec, workers, &dir)?;
    let cap = if c.is_null() {
        super::MAX_HANDOFF_ARTIFACT_BYTES
    } else {
        read_positive(&c["verification_plan"]["max_input_bytes"])?
    };
    let files = capture_artifacts(&root, &step, spec, cap)?;
    let modes: Vec<_> = read_list(&spec["artifacts"])?
        .iter()
        .map(|item| {
            let path = read_text(&item["path"])?;
            Ok(json!({"path":path,"mode":files[path].mode}))
        })
        .collect::<CoreResult<_>>()?;
    if kind != "command" {
        require(
            read_list(&spec["input_modes"])? == modes,
            "Reviewed input modes changed",
        )?;
    }
    let mut manifest = json!({"schema_version":1,"claim_digest":node["claim_digest"],"artifacts":spec["artifacts"],
        "external_dependencies":spec["external_dependencies"]});
    if let Some(f) = node
        .get("foundation")
        .or_else(|| p.get("foundation"))
        .filter(|f| !f.is_null())
    {
        manifest["schema_version"] = json!(2);
        manifest["foundation"] = verify_foundation_against_store(f, node, authority)?;
    } else {
        require(
            p["role"] != "verification" && node["role"] != "verification",
            "Verification requires a current foundation",
        )?;
    }
    let pins = collect_external_bindings(&root, spec)?;
    let toolchain = if kind == "lean" {
        let inventory = if node["toolchain_inventory"].is_null() {
            match resolve_live_lean_toolchain_inventory(&root, slug) {
                Ok(inventory) if inventory["root"] == json!(root.join(&step)) => inventory,
                _ => project_inventory(&resolve_local(&root, &step)?)?,
            }
        } else {
            node["toolchain_inventory"].clone()
        };
        if inventory.get("project_digest").is_some() {
            require(
                inventory["root"] == json!(root.join(&step)),
                "Wrong Lean project",
            )?;
            for item in read_list(&inventory["files"])? {
                let path = format!("{step}/{}", read_text(&item["path"])?);
                require(
                    files
                        .get(&path)
                        .is_some_and(|file| compute_sha256_hex(&file.bytes) == item["digest"]),
                    "Toolchain metadata is not frozen",
                )?;
            }
        }
        Some(inventory)
    } else {
        None
    };
    let mut prepared = PreparedRun {
        staging: None,
        root,
        dir,
        step,
        run: Value::Null,
        manifest,
        environment,
        pins,
        commands: Vec::new(),
        toolchain,
    };
    let inspection = prepared.prepare_commands(spec, &files)?;
    let mut token = [0u8; 32];
    SystemRandom::new()
        .fill(&mut token)
        .map_err(|_| CoreError::Validation("Cannot generate a launch token".into()))?;
    let bindings: Vec<_> = prepared
        .pins
        .iter()
        .map(|(path, digest)| json!({"path":path,"digest":digest}))
        .collect();
    let computation_digest = if c.is_null() {
        None
    } else {
        Some(compute_canonical_digest(c)?)
    };
    let toolchain_digest = files
        .get(&format!("{}/lean-toolchain", prepared.step))
        .map(|f| compute_sha256_hex(&f.bytes));
    prepared.run = json!({"id":run_id,"node_id":node["id"],"account_id":node["account_id"],"reservation_id":node["reservation_id"],
        "kind":kind,"task":p["task"],"input_digest":compute_canonical_digest(&prepared.manifest)?,"spec_digest":compute_canonical_digest(spec)?,
        "computation_digest":computation_digest,"strategy_context_digest":node["strategy_context_digest"],
        "cwd":prepared.dir.join("build").join(&prepared.step),"snapshot_root":prepared.dir.join("input"),"output_root":prepared.dir.join("output"),
        "commands":prepared.commands,"environment":prepared.environment,"threads":workers,"timeout_seconds":spec["timeout_seconds"],
        "expected_outputs":spec["expected_outputs"],"dependency_enumeration":spec["dependency_enumeration"],"executable_bindings":bindings,
        "reserved_units":prepared.commands.len(),"token":hex::encode(token),"requested_declaration":spec["requested_declaration"],
        "requested_type_digest":spec["requested_type"].as_str().map(|s|compute_sha256_hex(s.as_bytes())),
        "toolchain_digest":toolchain_digest,"toolchain_inventory_digest":spec["toolchain_inventory_digest"],
        "inspection_source_digest":spec["inspection_source_digest"],"publication_prestate":[],"input_modes":modes});
    if let Some(inventory) = &prepared.toolchain {
        bind_lean_inventory(&mut prepared.run, inventory)?;
    }
    if !standing.is_null() {
        prepared.run["input_review_standing"] = standing;
    }
    prepared.staging = Some(publish_snapshot(&prepared, files, inspection)?);
    Ok(prepared)
}

impl PreparedRun {
    fn verify_boundary(&self, pristine: bool) -> CoreResult<()> {
        let dir = validate_confined_relative_path_components(
            &self.root,
            &format!(".search/runs/{}", read_text(&self.run["id"])?),
            "run",
        )?;
        require(dir == self.dir, "Run directory changed")?;
        self.verify_files(&dir, pristine)
    }

    fn verify_files(&self, dir: &Path, pristine: bool) -> CoreResult<()> {
        require(
            read_strict_json_file(&dir.join("config.json"))?
                == json!({"run":self.run,"inputs":self.manifest,"toolchain_inventory":self.toolchain}),
            "Run config changed",
        )?;
        for name in ["build", "input", "output"] {
            super::ensure_confined_real_dir(&dir.join(name), "run directory")?;
        }
        if pristine {
            require(
                collect_inventory(&dir.join("output"), Inventory::Output)?
                    .0
                    .is_empty(),
                "Outputs already exist",
            )?;
        }
        let mut expected = BTreeSet::new();
        for (item, mode) in read_list(&self.manifest["artifacts"])?
            .iter()
            .zip(read_list(&self.run["input_modes"])?)
        {
            let rel = read_text(&item["path"])?;
            expected.insert(rel.to_owned());
            for base in [&self.root, &dir.join("input"), &dir.join("build")] {
                if !pristine && base == &dir.join("build") {
                    continue;
                }
                let path = resolve_local(base, rel)?;
                require(
                    mode["mode"] == read_mode(&path)?
                        && item["digest"] == compute_file_hashes(&path)?.sha256_hex,
                    "Run boundary input or mode changed",
                )?;
            }
        }
        require(
            collect_inventory(&dir.join("input"), Inventory::Output)?.0 == expected,
            "Snapshot inventory changed",
        )?;
        if let Some(inventory) = &self.toolchain {
            let rel = format!("{}/axioms-check.lean", self.step);
            let source = resolve_local(&dir.join("build"), &rel)?;
            require(
                compute_file_hashes(&source)?.sha256_hex == self.run["inspection_source_digest"],
                "Inspection source changed",
            )?;
            expected.insert(rel);
            validate_toolchain(
                inventory,
                &self.run["toolchain_inventory_digest"],
                Path::new(&self.commands[0][0]),
            )?;
        }
        if pristine {
            require(
                collect_inventory(&dir.join("build"), Inventory::Output)?.0 == expected,
                "Build inventory changed",
            )?;
            let source = resolve_local(&self.root, &self.step)?;
            for path in collect_inventory(&source, Inventory::Step)?.0 {
                require(
                    expected.contains(&format!("{}/{path}", self.step)),
                    "New undeclared input",
                )?;
            }
        }
        for (path, pin) in &self.pins {
            require(
                fs::canonicalize(path).is_ok_and(|p| p == *path)
                    && compute_file_hashes(path)?.sha256_hex == *pin,
                "External dependency changed",
            )?;
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct RunExecutionReceipt {
    pub run_id: String,
    pub token: String,
    pub status: String,
    pub started_units: u64,
    pub charged_units: u64,
    pub result_digest: String,
    pub termination: String,
    pub success: bool,
    pub outputs: Vec<Value>,
    pub result: Value,
    pub computation_digest: Option<String>,
    pub reservation: Value,
    pub proof_credit: bool,
}

#[cfg(target_os = "macos")]
fn build_sandbox_command(prepared: &PreparedRun, argv: &[String]) -> CoreResult<Vec<String>> {
    let wrapper =
        super::is_trusted_production_executable(Path::new("/usr/bin/sandbox-exec"), &prepared.root)
            .ok_or_else(|| CoreError::Validation("OS sandbox unavailable".into()))?;
    let mut profile = String::from(
        "(version 1)\n(allow default)\n(deny network* file-write* file-read-data)\n(allow file-read-data (subpath \"/System\") (subpath \"/Library/Apple\") (subpath \"/usr\") (subpath \"/bin\") (subpath \"/dev\") (subpath \"/private/etc\"))\n(allow file-write* (literal \"/dev/null\"))\n",
    );
    for path in [prepared.dir.join("build"), prepared.dir.join("output")] {
        let raw = super::validate_macos_sandbox_literal_path(&path, "workload")?;
        profile.push_str(&format!(
            "(allow file-read* file-write* (subpath \"{raw}\"))\n"
        ));
    }
    for path in prepared.pins.keys() {
        let raw = super::validate_macos_sandbox_literal_path(path, "dependency")?;
        profile.push_str(&format!("(allow file-read* (literal \"{raw}\"))\n"));
    }
    if let Some(inventory) = &prepared.toolchain
        && inventory.get("project_digest").is_none()
    {
        let raw = super::validate_macos_sandbox_literal_path(
            Path::new(read_text(&inventory["root"])?),
            "toolchain",
        )?;
        profile.push_str(&format!("(allow file-read* (subpath \"{raw}\"))\n"));
    }
    let mut args = vec![wrapper.to_string_lossy().into_owned(), "-p".into(), profile];
    args.extend_from_slice(argv);
    Ok(args)
}

#[cfg(target_os = "linux")]
fn build_sandbox_command(prepared: &PreparedRun, argv: &[String]) -> CoreResult<Vec<String>> {
    let wrapper =
        super::is_trusted_production_executable(Path::new("/usr/bin/bwrap"), &prepared.root)
            .ok_or_else(|| CoreError::Validation("OS sandbox unavailable".into()))?;
    let mut args = vec![wrapper.to_string_lossy().into_owned()];
    args.extend(
        [
            "--die-with-parent",
            "--unshare-pid",
            "--unshare-net",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
        ]
        .map(String::from),
    );
    let mut mounts = vec!["/usr", "/bin", "/lib", "/lib64", "/etc/ld.so.cache"];
    if let Some(inventory) = &prepared.toolchain
        && inventory.get("project_digest").is_none()
    {
        mounts.push(read_text(&inventory["root"])?);
    }
    for path in mounts
        .into_iter()
        .map(Path::new)
        .chain(prepared.pins.keys().map(PathBuf::as_path))
    {
        if path.exists() {
            let raw = path.to_string_lossy().into_owned();
            args.extend(["--ro-bind".to_owned(), raw.clone(), raw]);
        }
    }
    for name in ["build", "output"] {
        let raw = prepared.dir.join(name).to_string_lossy().into_owned();
        args.extend(["--bind".to_owned(), raw.clone(), raw]);
    }
    args.extend([
        "--chdir".to_owned(),
        read_text(&prepared.run["cwd"])?.to_owned(),
        "--".to_owned(),
    ]);
    args.extend_from_slice(argv);
    Ok(args)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn build_sandbox_command(_: &PreparedRun, _: &[String]) -> CoreResult<Vec<String>> {
    Err(CoreError::Validation("No supported OS sandbox".into()))
}

fn collect_outputs(prepared: &PreparedRun) -> CoreResult<Vec<Value>> {
    let root = prepared.dir.join("output");
    let (files, _) = collect_inventory(&root, Inventory::Output)?;
    let mut outputs = Vec::new();
    let mut remaining = OUTPUT_LIMIT_BYTES;
    for path in files {
        let file = resolve_local(&root, &path)?;
        #[cfg(unix)]
        require(
            fs::symlink_metadata(&file).is_ok_and(|m| m.nlink() == 1),
            "Aliased run output",
        )?;
        let raw = read_regular_file_capped(&file, remaining)?;
        remaining -= raw.len() as u64;
        outputs.push(json!({"path":path,"digest":compute_sha256_hex(&raw)}));
    }
    Ok(outputs)
}

#[cfg(unix)]
fn set_nonblocking(pipe: &impl std::os::fd::AsFd) -> std::io::Result<()> {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    fcntl_setfl(pipe, fcntl_getfl(pipe)? | OFlags::NONBLOCK)?;
    Ok(())
}

#[cfg(unix)]
fn drain_stream(pipe: &mut impl std::io::Read, bytes: &mut Vec<u8>) -> std::io::Result<bool> {
    let mut buf = [0u8; 16384];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                let size = n.min(OUTPUT_LIMIT_BYTES as usize - bytes.len());
                bytes.extend_from_slice(&buf[..size]);
                if size < n {
                    return Ok(false);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

#[cfg(unix)]
fn wait_for_command(
    child: &mut std::process::Child,
    deadline: Instant,
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
) -> std::io::Result<(i32, &'static str)> {
    use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
    let group = Pid::from_child(child);
    let mut out = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("Missing stdout"))?;
    let mut err = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("Missing stderr"))?;
    set_nonblocking(&out)?;
    set_nonblocking(&err)?;
    loop {
        let timed_out = Instant::now() >= deadline;
        if timed_out || !drain_stream(&mut out, stdout)? || !drain_stream(&mut err, stderr)? {
            // The unreaped child still owns this process-group identity.
            let _ = kill_process_group(group, Signal::KILL);
            let _ = child.kill();
            child.wait()?;
            return Ok((-1, if timed_out { "timeout" } else { "output_limit" }));
        }
        if let Some(status) = child.try_wait()? {
            let code = status.code().unwrap_or(-1);
            let limited = !drain_stream(&mut out, stdout)? || !drain_stream(&mut err, stderr)?;
            let reason = if test_kill_process_group(group).is_ok() {
                "indeterminate"
            } else if limited {
                "output_limit"
            } else if !status.success() {
                "nonzero_exit"
            } else {
                "exit"
            };
            return Ok((code, reason));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

// The callback performs its final boundary check while the controller guards
// are held. The launcher alone owns the pipe and writes after they are dropped.
type Release<'a> = dyn FnMut() -> CoreResult<()> + 'a;
type Authorize<'a> = dyn FnMut(&Value, &Value, &mut Release<'_>) -> CoreResult<()> + 'a;

#[cfg(unix)]
fn run_command(
    prepared: &PreparedRun,
    wrapped: &[String],
    index: usize,
    deadline: Instant,
    authorize: &mut Authorize<'_>,
    started: &mut u64,
) -> CoreResult<(Option<Value>, &'static str)> {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    let dir = &prepared.dir;
    let token = read_text(&prepared.run["token"])?;
    // Only the fixed gate runs before authorization. User arguments are always positional.
    let mut launch = Command::new("/bin/sh");
    launch
        .arg("-c")
        .arg(
            r#"IFS= read -r permit && [ "$permit" = "$1" ] || exit 125
shift
ulimit -f 2048 || exit 125
exec "$@""#,
        )
        .arg("exactory-launch")
        .arg(token)
        .args(wrapped)
        .current_dir(dir.join("build").join(&prepared.step))
        .process_group(0)
        .env_clear()
        .envs(&prepared.environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match launch.spawn() {
        Ok(child) => child,
        Err(_) => return Ok((None, "never_started")),
    };
    let identity = json!({"pid":child.id(),"process_group":child.id(),"token":token,
        "start_identity":format!("{}-{}-{index}",child.id(),chrono::Utc::now().timestamp_micros())});
    let name = if index == 0 {
        "launcher.json".into()
    } else {
        format!("launcher-{index}.json")
    };
    let mut released = false;
    let mut attempted = false;
    let handoff = (|| {
        write_canonical_file(&dir.join(name), &identity, false)?;
        let mut gate = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::Validation("Missing launcher channel".into()))?;
        let mut committed = false;
        authorize(&prepared.run, &identity, &mut || {
            require(!committed, "Duplicate launch authorization")?;
            prepared.verify_boundary(index == 0)?;
            require(Instant::now() < deadline, "Launch deadline elapsed")?;
            committed = true;
            Ok(())
        })?;
        require(committed, "Launch ownership was not committed")?;
        prepared.verify_boundary(index == 0)?;
        require(Instant::now() < deadline, "Launch deadline elapsed")?;
        write_canonical_file(
            &dir.join("started.json"),
            &json!({"token":token,"started_units":*started+1}),
            false,
        )?;
        attempted = true;
        gate.write_all(format!("{token}\n").as_bytes())
            .and_then(|()| gate.flush())
            .map_err(|e| CoreError::format_io(dir, e))?;
        released = true;
        *started += 1;
        Ok::<(), CoreError>(())
    })();
    if handoff.is_err() || !released {
        let _ = child.kill();
        let _ = child.wait();
        return Ok((
            None,
            if attempted {
                "indeterminate"
            } else {
                "never_started"
            },
        ));
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let (code, reason) = match wait_for_command(&mut child, deadline, &mut stdout, &mut stderr) {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Ok((None, "indeterminate"));
        }
    };
    write_atomic_bytes(&dir.join(format!("{index}.stdout")), &stdout, false)?;
    write_atomic_bytes(&dir.join(format!("{index}.stderr")), &stderr, false)?;
    Ok((
        Some(json!({"argv":prepared.commands[index],"exit_code":code,
        "stdout_digest":compute_sha256_hex(&stdout),"stderr_digest":compute_sha256_hex(&stderr)})),
        reason,
    ))
}

#[cfg(not(unix))]
fn run_command(
    _: &PreparedRun,
    _: &[String],
    _: usize,
    _: Instant,
    _: &mut Authorize<'_>,
    _: &mut u64,
) -> CoreResult<(Option<Value>, &'static str)> {
    Err(CoreError::Validation(
        "Process ownership unavailable".into(),
    ))
}

fn execute_with_launcher(
    prepared: PreparedRun,
    wrap: impl Fn(&PreparedRun, &[String]) -> CoreResult<Vec<String>>,
    mut authorize: impl FnMut(&Value, &Value, &mut Release<'_>) -> CoreResult<()>,
) -> CoreResult<RunExecutionReceipt> {
    let mut prepared = prepared;
    prepared.promote()?;
    let dir = &prepared.dir;
    let run = &prepared.run;
    let run_id = read_text(&run["id"])?;
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(read_positive(&run["timeout_seconds"])?))
        .ok_or_else(|| CoreError::Validation("Deadline overflow".into()))?;
    validate_confined_relative_path_components(
        &prepared.root,
        &format!(".search/runs/{run_id}"),
        "run",
    )?;
    let _owner = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(dir.join("owner.lock"))
        .map_err(|e| CoreError::format_io(dir, e))?;
    for name in [
        "launcher.json",
        "started.json",
        "terminal.json",
        "indeterminate.json",
    ] {
        match fs::symlink_metadata(dir.join(name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                return Err(CoreError::Validation(
                    "Recovery conflict with original run receipt".into(),
                ));
            }
        }
    }
    let mut started = 0;
    let mut commands = Vec::new();
    let mut termination = "never_started";
    for (index, argv) in prepared.commands.iter().enumerate() {
        if Instant::now() >= deadline {
            termination = "timeout";
            break;
        }
        if prepared.verify_boundary(index == 0).is_err() {
            if started > 0 {
                termination = "boundary_changed";
            }
            break;
        }
        let Ok(wrapped) = wrap(&prepared, argv) else {
            termination = "never_started";
            break;
        };
        match run_command(
            &prepared,
            &wrapped,
            index,
            deadline,
            &mut authorize,
            &mut started,
        ) {
            Ok((record, reason)) => {
                if let Some(command) = record {
                    commands.push(command);
                }
                termination = reason;
            }
            Err(_) => termination = "indeterminate",
        }
        if termination != "exit" {
            break;
        }
    }
    if termination == "exit" && prepared.verify_boundary(false).is_err() {
        termination = "boundary_changed";
    }
    let mut outputs = Vec::new();
    if termination == "exit" {
        match collect_outputs(&prepared) {
            Err(_) => termination = "invalid_output",
            Ok(captured) => {
                let expected = read_strings(&run["expected_outputs"])?;
                let actual: BTreeSet<_> =
                    captured.iter().filter_map(|v| v["path"].as_str()).collect();
                if actual != expected {
                    termination = "missing_output";
                } else {
                    outputs = captured;
                }
            }
        }
    }
    let uncertain = termination == "indeterminate";
    let result = json!({"schema_version":1,"run_id":run_id,"claim_digest":prepared.manifest["claim_digest"],
        "input_digest":run["input_digest"],"commands":commands,"kind":run["kind"],"outputs":outputs,"termination":termination});
    let receipt = RunExecutionReceipt {
        run_id: run_id.into(),
        token: read_text(&run["token"])?.into(),
        status: if uncertain {
            "indeterminate"
        } else {
            "terminal"
        }
        .into(),
        started_units: started,
        charged_units: if uncertain {
            prepared.commands.len() as u64
        } else {
            started
        },
        result_digest: compute_canonical_digest(&result)?,
        result,
        outputs,
        termination: termination.into(),
        success: termination == "exit" && commands.len() == prepared.commands.len(),
        proof_credit: false,
        computation_digest: run["computation_digest"].as_str().map(String::from),
        reservation: run.clone(),
    };
    let path = dir.join(if uncertain {
        "indeterminate.json"
    } else {
        "terminal.json"
    });
    write_canonical_file(&path, &json!(receipt), false)?;
    Ok(receipt)
}

/// Execute a pre-authorized reservation. The controller should use
/// execute_controlled_run to perform live authorization at token release.
pub fn execute_prepared_run(prepared: PreparedRun) -> CoreResult<RunExecutionReceipt> {
    execute_with_launcher(prepared, build_sandbox_command, |_, _, release| release())
}

pub fn execute_controlled_run(
    prepared: PreparedRun,
    mut authorize: impl FnMut(&Value, &Value, &mut Release<'_>) -> CoreResult<()>,
) -> CoreResult<Value> {
    execute_controlled_run_with_settlement(
        prepared,
        |run, identity, commit| {
            authorize(run, identity, commit)?;
            Ok(read_text(&run["token"])?.into())
        },
        |_| Ok(()),
    )
}

/// Enter with no controller lock. The first callback acquires the writer and
/// pinned store guards, calls the boundary check and durably commits ownership.
/// It drops its guards on return. The last callback reacquires the writer,
/// reloads the reservation and commits settlement from the durable receipt.
pub(crate) fn execute_controlled_run_with_settlement(
    prepared: PreparedRun,
    mut authorize: impl FnMut(&Value, &Value, &mut Release<'_>) -> CoreResult<String>,
    settle: impl FnOnce(&Value) -> CoreResult<()>,
) -> CoreResult<Value> {
    let receipt = json!(execute_with_launcher(
        prepared,
        build_sandbox_command,
        |run, identity, check| {
            let token = authorize(run, identity, check)?;
            require(
                run["token"] == token && identity["token"] == token,
                "Launch ownership changed",
            )
        }
    )?);
    settle(&receipt)?;
    Ok(receipt)
}

/// Compute the replacement total for either a native or a historical receipt.
/// The controller still audits terminal evidence before committing the total.
pub(crate) fn settled_run_usage(used: u64, pending: &Value, receipt: &Value) -> CoreResult<u64> {
    let reservation = pending.get("reservation").unwrap_or(pending);
    let units = read_positive(&reservation["reserved_units"])?;
    let charged = read_count(&receipt["charged_units"])?;
    let previous = match read_text(&pending["status"])? {
        "reserved" | "launched" => 0,
        "indeterminate" if receipt["status"] == "terminal" && pending["charged_units"] == units => {
            units
        }
        _ => {
            return Err(CoreError::Validation(
                "Duplicate or conflicting settlement".into(),
            ));
        }
    };
    require(
        read_run_id(receipt)? == read_text(&reservation["id"])?
            && read_run_id(pending)? == read_run_id(receipt)?
            && pending
                .get("token")
                .is_none_or(|t| t == &reservation["token"])
            && read_text(&reservation["token"])? == read_text(&receipt["token"])?
            && pending.get("reservation") == receipt.get("reservation")
            && charged <= units
            && ((receipt["status"] == "terminal"
                && read_count(&receipt["started_units"])? <= charged)
                || (receipt["status"] == "indeterminate" && charged == units)),
        "Receipt does not match its reservation",
    )?;
    used.checked_sub(previous)
        .and_then(|n| n.checked_add(charged))
        .ok_or_else(|| CoreError::Validation("Invalid run accounting".into()))
}

fn read_run_id(run: &Value) -> CoreResult<&str> {
    read_text(run.get("run_id").unwrap_or(&run["id"]))
}

/// Check the immutable result and the files named by a controller-owned run.
/// Historical store-backed records supply their audited result blob directly.
pub(super) fn audit_terminal_result(run: &Value, node: &Value, live: bool) -> CoreResult<bool> {
    let reserved = run.get("reservation").unwrap_or(run);
    let result = &run["result"];
    let id = read_run_id(run)?;
    require(
        compute_canonical_digest(result)? == read_digest(&run["result_digest"])?
            && result["run_id"] == id
            && result["input_digest"] == reserved["input_digest"]
            && result["claim_digest"] == node["claim_digest"]
            && reserved["id"] == id
            && reserved["node_id"] == node["id"]
            && reserved["computation_digest"] == run["computation_digest"]
            && reserved["token"] == run["token"],
        "Result does not match its reservation",
    )?;
    read_digest(&result["input_digest"])?;
    read_digest(&result["claim_digest"])?;
    if let Some(termination) = result.get("termination") {
        require(
            termination == &run["termination"],
            "Run termination changed",
        )?;
    }
    if let Some(outputs) = result.get("outputs") {
        require(outputs == &run["outputs"], "Result outputs changed")?;
    }
    let expected = read_list(&reserved["commands"])?;
    let commands = read_list(&result["commands"])?;
    let units = if reserved["kind"] == "lean" { 2 } else { 1 };
    require(
        expected.len() == units
            && commands.len() <= units
            && run["started_units"] == commands.len()
            && run["charged_units"] == run["started_units"],
        "Command accounting mismatch",
    )?;
    let dir = if let Some(output) = reserved.get("output_root").filter(|_| live) {
        let path = Path::new(read_text(output)?);
        let dir = path
            .parent()
            .ok_or_else(|| CoreError::Validation("Missing run directory".into()))?;
        require(
            path == dir.join("output")
                && dir.ends_with(Path::new(".search/runs").join(id))
                && fs::canonicalize(dir).is_ok_and(|d| d == dir),
            "Unconfined run output",
        )?;
        let receipt = read_strict_json_file(&dir.join("terminal.json"))?;
        require(
            receipt["result_digest"] == run["result_digest"]
                && receipt["reservation"] == *reserved
                && receipt["outputs"] == run["outputs"]
                && receipt["token"] == run["token"],
            "Terminal receipt differs",
        )?;
        Some(dir)
    } else {
        None
    };
    let mut success =
        run["termination"] == "exit" && run["success"] != false && commands.len() == units;
    for (index, command) in commands.iter().enumerate() {
        require(
            command["argv"] == expected[index] && !read_list(&command["argv"])?.is_empty(),
            "Run argv changed",
        )?;
        success &= command["exit_code"] == 0;
        for stream in ["stdout", "stderr"] {
            let pin = read_digest(&command[format!("{stream}_digest")])?;
            if let Some(base) = dir {
                let bytes = read_regular_file_capped(
                    &base.join(format!("{index}.{stream}")),
                    OUTPUT_LIMIT_BYTES,
                )?;
                require(compute_sha256_hex(&bytes) == pin, "Captured stream changed")?;
            }
        }
    }
    let mut paths = BTreeSet::new();
    for output in read_list(&run["outputs"])? {
        validate_fields(output, "path digest")?;
        let path = read_text(&output["path"])?;
        validate_relative_path(path)?;
        require(paths.insert(path), "Duplicate output")?;
        let digest = read_digest(&output["digest"])?;
        if let Some(dir) = dir {
            let file = resolve_local(dir, &format!("output/{path}"))?;
            require(
                compute_sha256_hex(&read_regular_file_capped(&file, OUTPUT_LIMIT_BYTES)?) == digest,
                "Run output changed",
            )?;
        }
    }
    Ok(success && paths == read_strings(&reserved["expected_outputs"])?)
}

/// node_task carries the admitted task plus its necessity, category and root binding.
pub fn validate_interpret_spec(
    run_record: &Value,
    computation_contract: &Value,
    node_task: &Value,
    remaining_obligations: &[String],
    spec: &Value,
) -> CoreResult<Value> {
    validate_interpret_binding(
        run_record,
        computation_contract,
        node_task,
        remaining_obligations,
        spec,
        true,
    )
}

pub(super) fn validate_interpret_binding(
    run_record: &Value,
    computation_contract: &Value,
    node_task: &Value,
    remaining_obligations: &[String],
    spec: &Value,
    live: bool,
) -> CoreResult<Value> {
    validate_fields(
        spec,
        "result_digest computation_digest outcome inconclusive_reason classification root_decision remaining_obligation_ids next_action",
    )?;
    let run = run_record;
    let id = read_run_id(run)?;
    let reserved = run.get("reservation").unwrap_or(run);
    let admission = node_task.get("admission").unwrap_or(node_task);
    let task = admission.get("task").unwrap_or(admission);
    require(
        run["status"] == "terminal"
            && run["interpretation"].is_null()
            && run["interpreted"] != true
            && run["run_interpretations"].get(id).is_none()
            && reserved["task"] == *task
            && is_finite_task(task),
        "Expected an uninterpreted terminal finite run",
    )?;
    for key in ["result_digest", "computation_digest"] {
        require(
            run[key] == read_digest(&spec[key])?,
            "Interpretation digest mismatch",
        )?;
    }
    require(
        run["computation_digest"] == compute_canonical_digest(computation_contract)?,
        "Computation contract changed",
    )?;
    validate_contract_fields(
        computation_contract,
        reserved["kind"] != "command",
        task["kind"] == "finite_proof",
    )?;
    let success = audit_terminal_result(run, node_task, live)?;
    let class = read_text(&spec["classification"])?;
    require(
        matches!(
            class,
            "observation"
                | "audit_only"
                | "undecided"
                | "proof_candidate"
                | "counterexample_candidate"
        ),
        "Invalid interpretation classification",
    )?;
    let decision = &spec["root_decision"];
    validate_fields(decision, "kind reason")?;
    read_text(&decision["reason"])?;
    read_text(&spec["next_action"])?;
    let obligations: BTreeSet<_> = remaining_obligations.iter().map(String::as_str).collect();
    require(
        read_strings(&spec["remaining_obligation_ids"])?.is_subset(&obligations),
        "Unknown remaining obligation",
    )?;
    let outcome = &spec["outcome"];
    let reason = &spec["inconclusive_reason"];
    require(
        outcome.is_null() != reason.is_null(),
        "Declare either an outcome or an inconclusive reason",
    )?;
    if !outcome.is_null() {
        read_text(outcome)?;
        let necessity = &admission["contribution"]["necessity"];
        validate_necessity(necessity)?;
        require(
            read_list(&necessity["outcomes"])?.iter().any(|item| {
                item["outcome"] == *outcome && item["next_action"] == spec["next_action"]
            }),
            "Outcome or next action differs from admission",
        )?;
    } else {
        read_text(reason)?;
    }
    let candidate = matches!(class, "proof_candidate" | "counterexample_candidate");
    if candidate {
        let required_task = if class == "proof_candidate" {
            "finite_proof"
        } else {
            "counterexample_search"
        };
        let basis = read_text(&computation_contract["basis"]["kind"])?;
        require(
            success
                && reason.is_null()
                && !read_text(outcome)?.trim().eq_ignore_ascii_case("unknown")
                && task["kind"] == required_task
                && !matches!(basis, "diagnostic" | "standalone")
                && (class != "proof_candidate" || basis != "counterexample")
                && matches!(node_task["category"].as_str(), Some("main" | "coverage"))
                && node_task["obligation_id"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
            "Candidate requires a successful root-connected run of the admitted task",
        )?;
    }
    require(
        decision["kind"] == "undecided" || (candidate && decision["kind"] == class),
        "Root decision differs from classification",
    )?;
    let mut interpretation = spec.clone();
    interpretation["run_id"] = json!(id);
    Ok(json!({"interpretation":interpretation,"digest":compute_canonical_digest(&interpretation)?}))
}

pub fn validate_and_apply_interpret(
    run: &Value,
    c: &Value,
    node: &Value,
    obligations: &[String],
    spec: &Value,
    interpretations: &mut BTreeMap<String, Value>,
) -> CoreResult<Value> {
    let id = read_run_id(run)?;
    require(
        !interpretations.contains_key(id),
        "Run interpretation already exists",
    )?;
    let event = validate_interpret_spec(run, c, node, obligations, spec)?;
    interpretations.insert(id.into(), event.clone());
    Ok(event)
}

/// Read-only projection of the original Python document. The historical
/// quantifier encoding and operation payloads remain part of their original pins.
#[derive(Debug, Default, Serialize)]
pub struct HistoricalPythonSummary {
    pub objective_id: String,
    pub contract_digest: String,
    pub document_digest: String,
    pub revision: u64,
    pub proof_status: String,
    pub used_moves: u64,
    pub reserved_moves: u64,
    pub used_runs: u64,
    pub reserved_runs: u64,
    pub proposals: BTreeMap<String, Value>,
    pub runs: BTreeMap<String, Value>,
    pub acceptances: BTreeMap<String, Value>,
    pub invalidated_acceptance_ids: BTreeSet<String>,
    pub invalidated_route_ids: BTreeSet<String>,
    pub closure_acceptance_ids: BTreeSet<String>,
    pub operations: Vec<Value>,
    pub effects: Vec<Value>,
}

const COMMAND_OPERATIONS: &[(&str, &str)] = &[
    ("init", "discovery_recorded strategy_policy_enabled"),
    ("render", ""),
    (
        "propose",
        "proposal_recorded review_workspace_recorded probe_origins_recorded",
    ),
    (
        "adopt",
        "legacy_imported legacy_import_version_recorded adoption_allowance_recorded review_workspace_recorded probe_origins_recorded",
    ),
    ("review", "review_recorded probe_origins_recorded"),
    ("admit", "proposal_admitted"),
    (
        "checkpoint",
        "checkpoint_recorded node_facts_recorded review_workspace_recorded probe_origins_recorded",
    ),
    (
        "accept",
        "result_accepted node_facts_recorded review_workspace_recorded probe_origins_recorded",
    ),
    ("refresh", "node_facts_recorded"),
    (
        "complete",
        "objective_completed review_workspace_recorded probe_origins_recorded",
    ),
    ("audit", "evidence_invalidated"),
    ("retreat", "node_retreated"),
    ("replan", "replan_recorded"),
    ("focus", "control_recorded discovery_recorded"),
    ("pause", "control_recorded"),
    ("resume", "control_recorded discovery_recorded"),
    ("hook-stop", "control_recorded node_facts_recorded"),
    ("side-interval", "control_recorded strategy_policy_enabled"),
    ("set-aside", "result_set_aside node_facts_recorded"),
    ("end-objective", "objective_ended"),
    (
        "begin",
        "strategy_policy_enabled move_reserved review_workspace_recorded probe_origins_recorded",
    ),
    (
        "reassess",
        "strategy_policy_enabled strategies_reassessed review_workspace_recorded probe_origins_recorded",
    ),
    (
        "amend-computation",
        "computation_amended review_workspace_recorded probe_origins_recorded",
    ),
    (
        "amend-foundation",
        "foundation_amended probe_origins_recorded",
    ),
    ("interpret", "run_interpreted"),
    ("run", "run_reserved review_workspace_recorded"),
    ("execution-launch", "run_launched review_workspace_recorded"),
    ("legacy-journal", "journal_intended probe_origins_recorded"),
    ("legacy-native", "native_intended review_workspace_recorded"),
    (
        "reconcile",
        "journal_acknowledged node_facts_recorded run_finished native_acknowledged",
    ),
];

fn historical_routes(record: &Value) -> CoreResult<BTreeSet<&str>> {
    let mut routes = BTreeSet::new();
    if let Some(route) = record["route_id"].as_str() {
        routes.insert(route);
    }
    if let Some(list) = record.get("route_bindings") {
        for binding in read_list(list)? {
            routes.insert(read_text(&binding["route_id"])?);
        }
    }
    Ok(routes)
}

impl HistoricalPythonSummary {
    fn invalidate_evidence(&mut self, payload: &Value) -> CoreResult<()> {
        let mut ids = BTreeSet::new();
        let mut routes = BTreeSet::new();
        for (field, values) in [("acceptance", &mut ids), ("route", &mut routes)] {
            if let Some(value) = payload.get(format!("{field}_id")) {
                values.insert(read_text(value)?);
            }
            for prefix in ["", "invalidated_"] {
                if let Some(list) = payload.get(format!("{prefix}{field}_ids")) {
                    values.extend(read_strings(list)?);
                }
            }
        }
        let mut uncertain = ids.is_empty() && routes.is_empty()
            || ids.iter().any(|id| !self.acceptances.contains_key(*id));
        self.invalidated_acceptance_ids
            .extend(ids.into_iter().map(String::from));
        // Historical dependencies precede their consumers. Walk the original
        // acceptance order so one pass also invalidates indirect consumers.
        self.invalidated_route_ids
            .extend(routes.iter().copied().map(String::from));
        for index in 1..=self.acceptances.len() {
            let id = format!("acceptance-{index:06}");
            let record = &self.acceptances[&id];
            let dependencies = read_strings(&record["dependency_ids"])?;
            let mut invalid = self.invalidated_acceptance_ids.contains(&id)
                || dependencies
                    .iter()
                    .any(|dep| self.invalidated_acceptance_ids.contains(*dep));
            let bindings = historical_routes(record)?;
            for route in &bindings {
                routes.remove(route);
                invalid |= self.invalidated_route_ids.contains(*route);
            }
            if invalid {
                self.invalidated_acceptance_ids.insert(id);
                self.invalidated_route_ids
                    .extend(bindings.into_iter().map(String::from));
            }
        }
        uncertain |= !routes.is_empty() || payload["closure_invalidated"] == true;
        if uncertain {
            self.invalidated_acceptance_ids
                .extend(self.closure_acceptance_ids.iter().cloned());
        }
        if matches!(self.proof_status.as_str(), "proved" | "disproved")
            && (uncertain
                || self.closure_acceptance_ids.is_empty()
                || !self
                    .closure_acceptance_ids
                    .is_disjoint(&self.invalidated_acceptance_ids))
        {
            self.proof_status = "invalidated".into();
        }
        Ok(())
    }
}

fn decode_operation(
    summary: &mut HistoricalPythonSummary,
    op: &Value,
    pending: &mut BTreeSet<String>,
) -> CoreResult<()> {
    let kind = read_text(&op["kind"])?;
    let p = &op["payload"];
    require_obj(p, "operation payload")?;
    let pinned = match kind {
        "proposal_recorded" => Some("proposal"),
        "review_recorded" => Some("review"),
        "checkpoint_recorded" => Some("checkpoint"),
        "result_accepted" => Some("acceptance"),
        "objective_completed" => Some("closure"),
        "strategies_reassessed" => Some("assessment"),
        "computation_amended" | "foundation_amended" => Some("subject"),
        "run_interpreted" => Some("interpretation"),
        _ => None,
    };
    if let Some(key) = pinned {
        require(
            p[key].is_object() && p["digest"] == compute_canonical_digest(&p[key])?,
            "Historical record digest mismatch",
        )?;
    }
    match kind {
        "proposal_recorded" => {
            let id = format!("proposal-{:06}", summary.proposals.len() + 1);
            summary
                .proposals
                .insert(id, json!({"record":p["proposal"],"digest":p["digest"]}));
        }
        "move_reserved" => {
            require(
                pending.insert(read_text(&p["reservation"]["id"])?.into()),
                "Duplicate historical reservation",
            )?;
        }
        "journal_acknowledged" => {
            require(
                pending.remove(read_text(&p["reservation_id"])?),
                "Unreserved historical acknowledgement",
            )?;
            summary.used_moves += 1;
        }
        "run_reserved" => {
            let mut r = p["run"].clone();
            let units = read_positive(&r["reserved_units"])?;
            require(
                matches!(read_text(&r["kind"])?, "lean" | "command" | "certificate")
                    && units == if r["kind"] == "lean" { 2 } else { 1 }
                    && pending.contains(read_text(&r["reservation_id"])?),
                "Invalid historical run reservation",
            )?;
            r["status"] = json!("reserved");
            require(
                summary
                    .runs
                    .insert(read_text(&r["id"])?.into(), r)
                    .is_none(),
                "Duplicate historical run",
            )?;
            summary.reserved_runs += units;
        }
        "run_launched" | "run_finished" => {
            if kind == "run_launched" {
                validate_fields(p, "run_id token identity")?;
            } else {
                validate_fields(
                    p,
                    "run_id token status started_units charged_units result_digest termination legacy_result legacy_inspection outputs inspection",
                )?;
            }
            let r = summary
                .runs
                .get_mut(read_text(&p["run_id"])?)
                .ok_or_else(|| CoreError::Validation("Unknown historical run".into()))?;
            require(
                r["token"] == p["token"] && r["status"] != "terminal",
                "Conflicting historical receipt",
            )?;
            if kind == "run_launched" {
                require(
                    r["status"] == "reserved" && p["identity"]["token"] == r["token"],
                    "Historical launch identity mismatch",
                )?;
                r["status"] = json!("launched");
                r["identity"] = p["identity"].clone();
            } else {
                let units = read_positive(&r["reserved_units"])?;
                let used = settled_run_usage(summary.used_runs, r, p)?;
                require(
                    read_count(&p["started_units"])? <= read_count(&p["charged_units"])?,
                    "Invalid historical charge",
                )?;
                if !p["result_digest"].is_null() {
                    read_digest(&p["result_digest"])?;
                }
                if r["status"] != "indeterminate" {
                    summary.reserved_runs -= units;
                }
                summary.used_runs = used;
                for (key, value) in require_obj(p, "receipt")? {
                    if key != "run_id" && key != "token" {
                        r[key] = value.clone();
                    }
                }
            }
        }
        "result_accepted" => {
            let id = format!("acceptance-{:06}", summary.acceptances.len() + 1);
            let record = &p["acceptance"];
            if historical_routes(record)?
                .iter()
                .any(|rid| summary.invalidated_route_ids.contains(*rid))
                || read_strings(&record["dependency_ids"])?.iter().any(|dep| {
                    !summary.acceptances.contains_key(*dep)
                        || summary.invalidated_acceptance_ids.contains(*dep)
                })
            {
                summary.invalidated_acceptance_ids.insert(id.clone());
            }
            summary.acceptances.insert(id, record.clone());
        }
        "evidence_invalidated" => summary.invalidate_evidence(p)?,
        "objective_completed" => {
            let closure = &p["closure"];
            let ids = closure["subject"]
                .get("acceptance_ids")
                .or_else(|| closure["audit"].get("acceptance_ids"))
                .map(read_strings)
                .transpose()?
                .unwrap_or_default();
            let valid = !ids.is_empty()
                && ids.iter().all(|id| {
                    summary.acceptances.contains_key(*id)
                        && !summary.invalidated_acceptance_ids.contains(*id)
                })
                && closure["audit"]
                    .get("acceptance_ids")
                    .is_none_or(|audit| read_strings(audit).is_ok_and(|a| a == ids));
            summary.closure_acceptance_ids = ids.into_iter().map(String::from).collect();
            summary.proof_status = match read_text(&closure["subject"]["outcome"])? {
                "proof" | "counterexample" if !valid => "invalidated",
                "proof" => "proved",
                "counterexample" => "disproved",
                _ => return Err(CoreError::Validation("Unknown closure outcome".into())),
            }
            .into();
        }
        _ => {}
    }
    summary.operations.push(op.clone());
    Ok(())
}

/// Materialize the reviewed admission, retaining the complete historical
/// journal projection. A separate amendment and a new move authorize execution.
pub(crate) fn validate_and_apply_historical_migration(
    tree: &Value,
    spec: &Value,
    authority: &ProspectiveReviewContext<'_>,
) -> CoreResult<Value> {
    validate_fields(spec, "subject review inputs")?;
    let history = decode_historical_python_tree(tree)?
        .ok_or_else(|| CoreError::Validation("Expected a historical Python tree".into()))?;
    let subject = &spec["subject"];
    validate_fields(subject, "proposal_id proposal_digest snapshot_digest claim")?;
    let pid = read_text(&subject["proposal_id"])?;
    let proposal = history
        .proposals
        .get(pid)
        .ok_or_else(|| CoreError::Validation("Missing historical proposal".into()))?;
    let p = &proposal["record"];
    let claim_digest = compute_canonical_digest(&p["claim"])?;
    require(
        authority.current["context"]["objective_id"] == history.objective_id
            && authority.current["context"]["contract_digest"] == history.contract_digest
            && subject["snapshot_digest"] == history.document_digest
            && subject["proposal_digest"] == proposal["digest"]
            && subject["claim"] == p["claim"]
            && p["schema_version"] == 1
            && p["computation"].is_null()
            && is_finite_task(&p["task"])
            && history.runs.values().all(|run| run["status"] == "terminal"),
        "Historical proposal, objective or settlement mismatch",
    )?;
    validate_slug(read_text(&p["attack_slug"])?)?;
    validate_result_review(&spec["review"], subject, &claim_digest, [&p["author"]])?;
    let standing = authority.verify("result", subject, &spec["review"], Some(&spec["inputs"]))?;
    let mut admitted = BTreeMap::new();
    let mut account_by_node = BTreeMap::new();
    let mut accounts = BTreeMap::new();
    let mut moves = BTreeMap::new();
    let mut reviewed = false;
    let mut selected = None;
    for op in &history.operations {
        let payload = &op["payload"];
        match read_text(&op["kind"])? {
            "review_recorded" if payload["proposal_id"] == pid => {
                let r = &payload["review"];
                reviewed = r["subject_digest"] == proposal["digest"]
                    && r["decision"] == "approve"
                    && r["claim_digest"] == claim_digest;
            }
            "proposal_admitted" => {
                let id = format!("node-{:06}", admitted.len() + 1);
                let original = read_text(&payload["proposal_id"])?;
                let record = history
                    .proposals
                    .get(original)
                    .ok_or_else(|| CoreError::Validation("Unknown historical admission".into()))?;
                if original == pid {
                    require(
                        reviewed && selected.is_none(),
                        "Missing or duplicate historical admission",
                    )?;
                    selected = Some(id.clone());
                }
                admitted.insert(id, &record["record"]);
            }
            "move_reserved" => {
                let mv = &payload["reservation"];
                let node_id = read_text(&mv["node_id"])?;
                let account_id = read_text(&mv["account_id"])?;
                let original = admitted
                    .get(node_id)
                    .ok_or_else(|| CoreError::Validation("Unknown move owner".into()))?;
                require(
                    account_by_node
                        .insert(node_id, account_id)
                        .is_none_or(|old| old == account_id)
                        && (original["budget"]["account_id"].is_null()
                            || original["budget"]["account_id"] == account_id),
                    "Historical account changed",
                )?;
                let account = accounts.entry(account_id).or_insert_with(||json!({"id":account_id,"limits":original["limits"],
                    "used_moves":0,"reserved_moves":0,"used_runs":0,"reserved_runs":0,"lineage_owner":account_id}));
                require(
                    account["limits"] == original["limits"],
                    "Ambiguous historical account limits",
                )?;
                account["reserved_moves"] = json!(read_count(&account["reserved_moves"])? + 1);
                require(
                    moves.insert(read_text(&mv["id"])?, mv).is_none(),
                    "Repeated historical move",
                )?;
            }
            "journal_acknowledged" => {
                let mv = moves
                    .get(read_text(&payload["reservation_id"])?)
                    .ok_or_else(|| {
                        CoreError::Validation("Missing historical reservation".into())
                    })?;
                let account = accounts
                    .get_mut(read_text(&mv["account_id"])?)
                    .ok_or_else(|| CoreError::Validation("Missing move account".into()))?;
                account["reserved_moves"] = json!(read_positive(&account["reserved_moves"])? - 1);
                account["used_moves"] = json!(read_count(&account["used_moves"])? + 1);
            }
            _ => {}
        }
    }
    for run in history.runs.values() {
        let mv = moves
            .get(read_text(&run["reservation_id"])?)
            .ok_or_else(|| CoreError::Validation("Missing historical move".into()))?;
        require(
            mv["node_id"] == run["node_id"] && mv["account_id"] == run["account_id"],
            "Run owner changed",
        )?;
        let account = accounts
            .get_mut(read_text(&run["account_id"])?)
            .ok_or_else(|| CoreError::Validation("Missing run account".into()))?;
        account["used_runs"] =
            json!(read_count(&account["used_runs"])? + read_count(&run["charged_units"])?);
    }
    let id = selected.ok_or_else(|| CoreError::Validation("Proposal was never admitted".into()))?;
    require(
        !history.operations.iter().any(|op| {
            (op["payload"]["node_id"] == id || op["payload"]["subject"]["node_id"] == id)
                && matches!(
                    op["kind"].as_str(),
                    Some("computation_amended" | "node_retreated")
                )
        }),
        "Historical node is ineligible",
    )?;
    let account_id = account_by_node
        .get(id.as_str())
        .ok_or_else(|| CoreError::Validation("No historical account binding".into()))?;
    let account = &accounts[account_id];
    let remaining = read_positive(&account["limits"]["max_runs"])?
        .checked_sub(read_count(&account["used_runs"])?)
        .ok_or_else(|| CoreError::Validation("Historical run budget exceeded".into()))?;
    let node = json!({"id":id,"status":"admitted","admission":p,"proposal_id":pid,"proposal_digest":proposal["digest"],
        "claim":p["claim"],"claim_digest":claim_digest,"slug":p["attack_slug"],"obligation_id":p["target_obligation"],
        "account_id":account_id,"remaining_runs":remaining,"historical_usage":"known","historical_document_digest":history.document_digest,
        "historical_reserved_move_ids":moves.keys().collect::<Vec<_>>(),"historical_run_ids":history.runs.keys().collect::<Vec<_>>(),
        "basis_context":{"contract":tree["contract"],"objective_id":history.objective_id}});
    Ok(
        json!({"node":node,"accounts":accounts,"history":history,"subject":subject,"review":spec["review"],
        "review_standing":standing,"execution_credit":false,"acceptance_credit":false}),
    )
}

pub fn decode_historical_python_tree(doc: &Value) -> CoreResult<Option<HistoricalPythonSummary>> {
    if !doc["contract"]["original_claim"]["quantifiers"].is_string() {
        return Ok(None);
    }
    validate_fields(doc, "schema_version objective_id contract events")?;
    require(
        doc["schema_version"] == 1,
        "Unknown historical tree version",
    )?;
    validate_claim(&doc["contract"]["original_claim"])?;
    let mut summary = HistoricalPythonSummary {
        objective_id: read_text(&doc["objective_id"])?.into(),
        contract_digest: compute_canonical_digest(&doc["contract"])?,
        document_digest: compute_canonical_digest(doc)?,
        proof_status: "open".into(),
        ..Default::default()
    };
    let mut requests = BTreeSet::new();
    let mut pending = BTreeSet::new();
    for event in read_list(&doc["events"])? {
        validate_fields(event, "sequence request_id kind payload")?;
        require(
            event["sequence"] == summary.revision + 1
                && requests.insert(read_text(&event["request_id"])?),
            "Historical sequence gap or duplicate request",
        )?;
        let kind = read_text(&event["kind"])?;
        let p = &event["payload"];
        if kind == "service_operation" {
            validate_fields(p, "command target spec_digest operations effects")?;
            read_digest(&p["spec_digest"])?;
            if !p["target"].is_null() {
                read_text(&p["target"])?;
            }
            let (_, allowed) = COMMAND_OPERATIONS
                .iter()
                .find(|(command, _)| p["command"] == *command)
                .ok_or_else(|| CoreError::Validation("Unknown historical command".into()))?;
            let operations = read_list(&p["operations"])?;
            require(
                operations.len() <= 256,
                "Historical operation limit exceeded",
            )?;
            for op in operations {
                validate_fields(op, "kind payload")?;
                require(
                    allowed.split_ascii_whitespace().any(|k| op["kind"] == k),
                    "Unexpected operation for command",
                )?;
                decode_operation(&mut summary, op, &mut pending)?;
            }
            for effect in read_list(&p["effects"])? {
                validate_fields(effect, "kind slug snapshot_digest")?;
                read_digest(&effect["snapshot_digest"])?;
                match read_text(&effect["kind"])? {
                    "initialize_workspace" => validate_slug(read_text(&effect["slug"])?)?,
                    "preserve_manual_views" => {
                        require(effect["slug"] == ".", "Invalid manual view location")?
                    }
                    _ => return Err(CoreError::Validation("Unknown historical effect".into())),
                }
                summary.effects.push(effect.clone());
            }
        } else {
            require(
                COMMAND_OPERATIONS
                    .iter()
                    .any(|(_, allowed)| allowed.split_ascii_whitespace().any(|v| v == kind)),
                "Unknown direct historical event",
            )?;
            decode_operation(
                &mut summary,
                &json!({"kind":kind,"payload":p}),
                &mut pending,
            )?;
        }
        summary.revision += 1;
    }
    summary.reserved_moves = pending.len() as u64;
    Ok(Some(summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;

    type TestResult = Result<(), Box<dyn Error>>;
    use super::super::reassessment::{
        StrategyContextSummary, TestVerifier, build_strategy_context_data,
    };

    fn review_context(node: &Value) -> CoreResult<Value> {
        build_strategy_context_data(&StrategyContextSummary {
            objective_id: "objective".into(),
            contract_digest: "d".repeat(64),
            nodes: BTreeMap::from([(read_text(&node["id"])?.into(), node.clone())]),
            ..Default::default()
        })
    }

    fn authority<'a>(
        root: &'a Path,
        current: &'a Value,
        verifier: &'a TestVerifier,
    ) -> ProspectiveReviewContext<'a> {
        ProspectiveReviewContext {
            base_root: root,
            current,
            verifier,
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

    fn make_node() -> CoreResult<Value> {
        let claim = json!({"statement":"Test","quantifiers":"All","proof_policy":"reviewed","assumption_ids":[],
            "scope":make_contract()["domain"]});
        let task = json!({"kind":"finite_proof","purpose":"check","input_domain":"all"});
        let admission = json!({"schema_version":1,"task":task,"claim":claim,"role":"research","category":"main",
            "studies":{"strategies":[]},"limits":{"timeout_seconds":4,"workers":1,"max_runs":4},"author":{"source":"host","actor_id":"a","attestation_id":"a1"},
            "contribution":{"necessity":{"obligation_id":"o","stopping_condition":"done","outcomes":[
                {"outcome":"yes","next_action":"check"},{"outcome":"no","next_action":"revise"}]}}});
        Ok(
            json!({"id":"n","attack_slug":"sample","claim":claim,"claim_digest":compute_canonical_digest(&claim)?,
            "proposal_id":"p","proposal_digest":compute_canonical_digest(&admission)?,"admission":admission,
            "basis_context":{"contract":{"original_claim":claim}},
            "account_id":"a","obligation_id":"o","status":"active","category":"main","computation":make_contract()}),
        )
    }

    fn make_review(subject: &Value, claim: &Value) -> CoreResult<Value> {
        Ok(
            json!({"subject_digest":compute_canonical_digest(subject)?,"decision":"approve",
            "claim_digest":compute_canonical_digest(claim)?,"reviewer":{"source":"host","actor_id":"b","attestation_id":"review-assignment:b1"},
            "findings":{"statement":"checked","assumptions":"checked","scope":"checked","dependencies":"checked","policy":"checked"}}),
        )
    }

    #[test]
    fn validates_all_bases_and_requires_pinned_encoding_support() -> TestResult {
        let mut c = make_contract();
        for kind in [
            "root_finite_scope",
            "counterexample",
            "standalone",
            "diagnostic",
        ] {
            c["basis"]["kind"] = json!(kind);
            assert_eq!(validate_computation_contract(&c)?, c);
        }
        c["basis"]["kind"] = json!("finite_residue");
        c["basis"]["reduction_acceptance_id"] = json!("bridge");
        assert!(validate_computation_contract(&c).is_err());
        let dep = json!({"acceptance_id":"bridge","acceptance_digest":"c".repeat(64),"claim_digest":"b".repeat(64)});
        c["basis"]["dependencies"] = json!([dep]);
        validate_computation_contract(&c)?;
        c["domain"] =
            json!({"kind":"bounded_encoding","encoding_digest":"d".repeat(64),"max_instances":5});
        assert!(validate_computation_contract(&c).is_err());
        c["basis"]["completeness_acceptance_id"] = json!("bridge");
        assert!(validate_computation_contract(&c).is_err());
        c["basis"]["bound_acceptance_id"] = json!("bridge");
        validate_computation_contract(&c)?;
        c["basis"]["dependencies"] = json!([dep, dep]);
        assert!(validate_computation_contract(&c).is_err());
        Ok(())
    }

    #[test]
    fn refuses_empty_intervals_widened_schemas_and_invalid_costs() -> TestResult {
        let mut c = make_contract();
        c["domain"] = json!({"kind":"integer_interval","lower":-1,"upper":0,"lower_inclusive":true,"upper_inclusive":false});
        validate_computation_contract(&c)?;
        for (section, key, bad) in [
            ("domain", "lower_inclusive", json!(false)),
            ("domain", "extra", Value::Null),
            ("basis", "kind", json!("unknown")),
            ("basis", "bound_acceptance_id", json!("missing")),
            ("preflight", "already_determined", json!(true)),
            ("preflight", "inspected_evidence", json!(["bad"])),
            ("verification_plan", "checker_seconds", json!(3)),
            ("verification_plan", "producer_seconds", json!(1.2)),
            ("verification_plan", "max_input_bytes", json!(0)),
        ] {
            let mut bad_contract = c.clone();
            bad_contract[section][key] = bad;
            assert!(
                validate_computation_contract(&bad_contract).is_err(),
                "{key}"
            );
        }
        Ok(())
    }

    #[test]
    fn amendments_are_immutable_independent_and_scope_bound() -> TestResult {
        let mut node = make_node()?;
        if let Some(obj) = node.as_object_mut() {
            obj.remove("computation");
        }
        let p = node["admission"].clone();
        let mut records = BTreeMap::new();
        for (field, bad) in [
            ("domain", json!({"kind":"case_ids","case_ids":["a","b"]})),
            ("limit", json!(5)),
            ("reviewer", json!("a1")),
            ("digest", json!("d".repeat(64))),
            ("none", Value::Null),
        ] {
            let mut c = make_contract();
            if field == "domain" {
                c["domain"] = bad.clone();
            }
            if field == "limit" {
                c["verification_plan"]["producer_seconds"] = bad.clone();
            }
            let mut subject =
                json!({"node_id":"n","proposal_digest":node["proposal_digest"],"computation":c});
            if field == "digest" {
                subject["proposal_digest"] = bad.clone();
            }
            let mut spec = json!({"proposal_digest":subject["proposal_digest"],"computation":c,"inputs":[],
                "review":make_review(&subject,&node["claim"])?});
            if field == "reviewer" {
                spec["review"]["reviewer"]["attestation_id"] = bad;
            }
            if field == "none" {
                assert!(
                    validate_and_apply_amend_computation(&node, &spec, &p, &mut records).is_err()
                );
                let current = review_context(&node)?;
                let stale = TestVerifier {
                    packet: Some(json!("a".repeat(64))),
                    ..Default::default()
                };
                assert!(
                    validate_and_apply_amend_computation_verified(
                        &node,
                        &spec,
                        &p,
                        &mut records,
                        &authority(Path::new("."), &current, &stale)
                    )
                    .is_err()
                );
                assert!(records.is_empty());
                let event = validate_and_apply_amend_computation_verified(
                    &node,
                    &spec,
                    &p,
                    &mut records,
                    &authority(Path::new("."), &current, &TestVerifier::default()),
                )?;
                assert_eq!(event["review_standing"]["standing"], "verified_assignment");
                assert_eq!(event["subject"], subject);
                assert!(validate_amend_computation_spec(&node, &spec, &p, &records).is_err());
            } else {
                assert!(
                    validate_and_apply_amend_computation(&node, &spec, &p, &mut records).is_err()
                );
                assert!(records.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn foundation_preserves_predecessor_and_exact_claim() -> TestResult {
        let node = make_node()?;
        let prior = json!({"snapshot_digest":"a".repeat(64),"workspace":"."});
        let mut subject = json!({"node_id":"n","proposal_digest":node["proposal_digest"],"reason":"recheck",
            "previous_snapshot_digest":prior["snapshot_digest"],"foundation":{"schema_version":1,"workspace":".",
                "revision":2,"profile":"research","snapshot_digest":"b".repeat(64),"preparation_digest":"c".repeat(64),"claim_binding":null}});
        let spec =
            json!({"subject":subject,"review":make_review(&subject,&node["claim"])?,"inputs":[]});
        let mut node = node;
        node["admission"]["foundation"] = prior.clone();
        let mut records = BTreeMap::new();
        let mut selected = BTreeMap::new();
        assert!(
            validate_and_apply_amend_foundation(&node, &spec, &mut records, &mut selected).is_err()
        );
        let current = review_context(&node)?;
        for key in [
            "snapshot_digest",
            "preparation_digest",
            "revision",
            "workspace",
        ] {
            let mut store = subject["foundation"].clone();
            store[key] = json!("e".repeat(64));
            let verifier = TestVerifier {
                foundation: Some(store),
                ..Default::default()
            };
            assert!(
                validate_and_apply_amend_foundation_verified(
                    &node,
                    &spec,
                    &mut records,
                    &mut selected,
                    &authority(Path::new("."), &current, &verifier)
                )
                .is_err()
            );
        }
        assert!(records.is_empty() && selected.is_empty());
        let verifier = TestVerifier {
            foundation: Some(subject["foundation"].clone()),
            ..Default::default()
        };
        let event = validate_and_apply_amend_foundation_verified(
            &node,
            &spec,
            &mut records,
            &mut selected,
            &authority(Path::new("."), &current, &verifier),
        )?;
        assert_eq!(
            event["verified_foundation"]["snapshot_digest"],
            subject["foundation"]["snapshot_digest"]
        );
        assert_eq!(
            event["subject"]["previous_snapshot_digest"],
            prior["snapshot_digest"]
        );
        assert!(validate_amend_foundation_spec(&node, &spec, None).is_err());
        subject["foundation"]["profile"] = json!("verification");
        let invalid =
            json!({"subject":subject,"review":make_review(&subject,&node["claim"])?,"inputs":[]});
        assert!(validate_amend_foundation_spec(&node, &invalid, Some(&prior)).is_err());
        Ok(())
    }

    #[test]
    fn adoption_preserves_unknown_usage_and_original_bytes() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join("sample"))?;
        let raw = b"{\"move\": 1}\n";
        fs::write(root.join("sample/journal.jsonl"), raw)?;
        fs::write(root.join("sample/problem.json"), b"{}")?;
        let snapshot = json!({"files":[{"path":"journal.jsonl","digest":compute_sha256_hex(raw)},
            {"path":"problem.json","digest":compute_sha256_hex(b"{}")}],"omitted_paths":[]});
        let mut m = json!({"attack_slug":"sample","claim":make_node()?["claim"],"target_obligation":"o",
            "logical_predecessor":null,"usage":{"moves":null,"runs":null},"snapshot_digest":compute_canonical_digest(&snapshot)?,
            "snapshot_paths":["problem.json","journal.jsonl"]});
        m["review"] = make_review(&m, &m["claim"])?;
        m["verification"] = Value::Null;
        let mut spec = json!({"mappings":[m],"inputs":[]});
        let mut imports = BTreeMap::new();
        assert!(validate_and_apply_adopt(&spec, root, &mut imports).is_err());
        let record = validate_and_apply_adopt_verified(
            &spec,
            root,
            &mut imports,
            &authority(
                root,
                &review_context(&make_node()?)?,
                &TestVerifier::default(),
            ),
        )?;
        assert_eq!(
            imports["sample"]["observation"]["review_standing"]["standing"],
            "verified_assignment"
        );
        assert!(record["mappings"][0]["usage"]["moves"].is_null());
        assert_eq!(record["mappings"][0]["usage"], m["usage"]);
        assert_eq!(record["execution_credit"], false);
        assert_eq!(record["acceptance_credit"], false);
        assert_eq!(fs::read(root.join("sample/journal.jsonl"))?, raw);
        spec["mappings"][0]["snapshot_paths"][0] = json!("../outside");
        assert!(validate_adopt_spec(&spec, root).is_err());
        for mappings in [json!([]), json!([m, m]), json!(vec![m; 65])] {
            spec["mappings"] = mappings;
            assert!(validate_adopt_spec(&spec, root).is_err());
        }
        Ok(())
    }

    fn make_project(root: &Path, script: &str) -> Result<Value, Box<dyn Error>> {
        let dir = root.join("sample/deterministic/check");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("work.sh"), script)?;
        Ok(
            json!({"kind":"command","step_dir":"check","artifacts":[{"path":"sample/deterministic/check/work.sh",
            "role":"source","digest":compute_sha256_hex(script.as_bytes())}],"external_dependencies":[],
            "environment":{},"dependency_enumeration":"Shell only","timeout_seconds":1,
            "expected_outputs":[],"argv":["/bin/sh","work.sh"]}),
        )
    }

    #[test]
    fn search_run_settles_once_and_never_credits_a_failed_process() -> TestResult {
        use super::super::{
            SearchCommandRequest, add_journal_move, execute_search_command, plan_attack,
            requires_revision,
        };
        let ws = tempfile::tempdir()?;
        let root = ws.path().join("attack");
        fs::create_dir_all(&root)?;
        let execute = |command: &str, target: Option<&str>, spec: Value| {
            let expected_revision = if requires_revision(command) {
                let tree = read_strict_json_file(&root.join(".search/tree.json"))?;
                Some(read_list(&tree["events"])?.len() as u64)
            } else {
                None
            };
            execute_search_command(
                &root,
                &SearchCommandRequest {
                    command,
                    target,
                    spec,
                    request_id: Some(command),
                    expected_revision,
                    workspace_root: Some(ws.path()),
                    is_check: false,
                },
            )
        };
        let template: Value =
            serde_json::from_slice(include_bytes!("../../tests/fixtures/v0952/disposed.json"))?;
        let mut contract = template["contract"].clone();
        contract["root_attack_slug"] = json!("sample");
        contract["original_claim"]["scope"] = make_contract()["domain"].clone();
        execute("init", None, contract.clone())?;
        let mut proposal = template["events"][1]["payload"]["spec"].clone();
        proposal["claim"] = contract["original_claim"].clone();
        proposal["slug"] = json!("sample");
        proposal["computation"] = make_contract();
        for key in ["author", "task", "contribution"] {
            proposal[key] = make_node()?["admission"][key].clone();
        }
        proposal["contribution"]["necessity"]["obligation_id"] = json!("obligation-000001");
        let demo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../exactory-cli/tests/fixtures/v0952/native-only/workspace/attack/demo");
        let sample = root.join("sample");
        for file in [
            "problem.json",
            "study/problem.md",
            "study/prove-the-barrier-first.md",
            "preconditions.json",
            "ranking.json",
        ] {
            fs::copy(demo.join(file), sample.join(file))?;
        }
        fs::copy(demo.join("novelty.md"), sample.join("study/novelty.md"))?;
        plan_attack(&root, "sample")?;
        execute("propose", None, proposal)?;
        let pid = "proposal-000001";
        let packet = execute("review-packet", Some(pid), json!({}))?;
        let mut review = template["events"][2]["payload"]["spec"].clone();
        let bytes = serde_json::to_vec(
            &json!({"target_id":pid,"decision":"approve","packet_sha256":packet["packet_sha256"],
            "objective_id":packet["objective_id"],"contract_digest":packet["contract_digest"],"reviewer_id":"reader",
            "subagent_id":"review-session","blocking_objections":[],"findings":review["findings"]}),
        )?;
        fs::create_dir_all(ws.path().join("work"))?;
        fs::write(ws.path().join("work/approval.json"), &bytes)?;
        let reviewer = &mut review["reviewer"]["isolated_subagent"];
        reviewer["blind_packet_sha256"] = packet["packet_sha256"].clone();
        reviewer["artifact_sha256"] = json!(compute_sha256_hex(&bytes));
        execute("review", None, review)?;
        execute("admit", Some(pid), json!({}))?;
        let node = Some("node-000001");
        execute("begin", node, json!({"author_id":"writer","move":1}))?;
        let spec = make_project(&root, "exit 9")?;
        let receipt = execute("run", node, spec.clone())?;
        assert_eq!(receipt["result"]["success"], false);
        assert_eq!(receipt["result"]["proof_credit"], false);
        assert_eq!(execute("run", node, spec)?, receipt);
        let status = execute("status", None, json!({}))?;
        assert_eq!(status["used_runs"], receipt["result"]["charged_units"]);
        assert_eq!(
            status["accounts"]["account-000001"]["used_runs"],
            status["used_runs"]
        );
        if receipt["result"]["status"] == "terminal" {
            assert_eq!(status["next"]["action"], "interpret_run");
            let run = &receipt["result"];
            let target = run["run_id"].as_str();
            // Simulate interruption between reservation and receipt commit.
            let tree = root.join(".search/tree.json");
            let mut doc = read_strict_json_file(&tree)?;
            doc["events"].as_array_mut().ok_or("events")?.pop();
            write_canonical_file(&tree, &doc, false)?;
            let terminal = root.join(".search/runs/run-000001/terminal.json");
            let bytes = fs::read(&terminal)?;
            fs::remove_file(&terminal)?;
            let uncertain = execute("reconcile", None, json!({}))?;
            assert_eq!(
                uncertain["result"]["run_receipts"][0]["status"],
                "indeterminate"
            );
            assert_eq!(execute("status", None, json!({}))?["used_runs"], 1);
            fs::write(&terminal, bytes)?;
            let recovered = execute_search_command(
                &root,
                &SearchCommandRequest {
                    command: "reconcile",
                    target: None,
                    spec: json!({}),
                    request_id: Some("recover"),
                    expected_revision: None,
                    workspace_root: Some(ws.path()),
                    is_check: false,
                },
            )?;
            assert_eq!(recovered["result"]["run_receipts"][0], *run);
            assert_eq!(
                execute("status", None, json!({}))?["used_runs"],
                run["charged_units"]
            );
            let mut spec = json!({"result_digest":run["result_digest"],"computation_digest":run["computation_digest"],
                "outcome":"yes","inconclusive_reason":null,"classification":"proof_candidate",
                "root_decision":{"kind":"undecided","reason":"No successful computation"},
                "remaining_obligation_ids":["obligation-000001"],"next_action":"check"});
            assert!(execute("interpret", target, spec.clone()).is_err());
            spec["classification"] = json!("undecided");
            spec["outcome"] = Value::Null;
            spec["inconclusive_reason"] = json!("No successful computation");
            execute("interpret", target, spec)?;
            // Interpreting the run leaves its move reserved until the journal records it.
            let mut row = read_strict_json_file(&demo.join("journal.jsonl"))?;
            row.as_object_mut()
                .ok_or("journal row")?
                .remove("problem_digest");
            row["action"] = json!("Run the finite check");
            row["output"] = json!("No successful computation");
            row["failure_signal_fired"] = json!(true);
            add_journal_move(&root, "sample", row)?;
            fs::remove_file(root.join(".search/runs/run-000001/terminal.json"))?;
            let replay = execute("status", None, json!({}))?;
            assert_eq!(replay["acceptances"], 0);
            assert_eq!(replay["next"]["action"], "reassess_strategies");
            assert_eq!(execute("audit", None, json!({}))?["ok"], false);
        } else {
            assert_eq!(status["next"]["action"], "reconcile_run");
        }
        Ok(())
    }

    #[test]
    fn preflight_refuses_untrusted_paths_environment_and_missing_inputs() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let base = make_project(root, "exit 0")?;
        let node = make_node()?;
        let invalid =
            |s: &Value| validate_run_spec_and_prepare_snapshot(root, &node, s, "r").is_err();
        for name in [
            "SECRET_KEY",
            "GITHUB_TOKEN",
            "PASSWORD",
            "API_KEY",
            "LD_LIBRARY_PATH",
            "DYLD_ROOT",
            "PYTHONPATH",
            "PYTHONSTARTUP",
            "OMP_NUM_THREADS",
            "RAYON_NUM_THREADS",
            "EXACTORY_OUTPUT_DIR",
            "BASH_ENV",
        ] {
            let mut spec = base.clone();
            spec["environment"][name] = json!("test");
            assert!(invalid(&spec), "{name}");
        }
        for (key, value) in [
            ("environment", json!({"NAME":"a\0b"})),
            ("timeout_seconds", json!(5)),
            ("step_dir", json!("..")),
            ("expected_outputs", json!(["../data"])),
            ("expected_outputs", json!(["a", "a"])),
            (
                "artifacts",
                json!([base["artifacts"][0], base["artifacts"][0]]),
            ),
            ("artifacts", json!([])),
            (
                "external_dependencies",
                json!([{"path":"relative","digest":"b".repeat(64)}]),
            ),
        ] {
            let mut spec = base.clone();
            spec[key] = value;
            assert!(invalid(&spec), "{key}");
        }
        let mut analytical = node.clone();
        analytical["admission"]["task"]["kind"] = json!("proof");
        assert!(validate_run_spec_and_prepare_snapshot(root, &analytical, &base, "r").is_err());
        let mut spec = base.clone();
        spec["artifacts"][0]["role"] = json!("untrusted");
        assert!(invalid(&spec));
        assert!(validate_run_spec_and_prepare_snapshot(root, &node, &base, "../r").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("work.sh", root.join("sample/deterministic/check/link"))?;
            assert!(invalid(&base));
        }
        assert!(!root.join(".search/runs/r").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn frozen_project_and_launch_are_immutable() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let spec = make_project(root, "exit 0")?;
        let node = make_node()?;
        let mut prepared = validate_run_spec_and_prepare_snapshot(root, &node, &spec, "r")?;
        assert!(!root.join(".search/runs/r").exists());
        prepared.promote()?;
        assert!(validate_run_spec_and_prepare_snapshot(root, &node, &spec, "r").is_err());
        let input = root.join(".search/runs/r/input/sample/deterministic/check/work.sh");
        assert_eq!(fs::read(&input)?, b"exit 0");
        fs::write(root.join("sample/deterministic/check/work.sh"), "exit 1")?;
        let receipt = execute_prepared_run(prepared)?;
        assert_eq!(receipt.started_units, 0);
        assert_eq!(receipt.charged_units, 0);
        assert_eq!(receipt.termination, "never_started");
        assert_eq!(fs::read(input)?, b"exit 0");
        Ok(())
    }

    #[test]
    fn orphan_recovery_skips_active_staging_and_committed_runs() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let runs = root.join(".search/runs");
        let spec = make_project(root, "exit 0")?;
        let prepare =
            || validate_run_spec_and_prepare_snapshot(root, &make_node()?, &spec, "run-000001");
        let mut failed = prepare()?;
        let orphan = failed
            .staging
            .as_ref()
            .ok_or("Missing staging directory")?
            .path
            .clone();
        assert!(cleanup_orphan_staging_dirs(&runs)?.is_empty());
        fs::write(
            orphan.join("build/sample/deterministic/check/work.sh"),
            b"changed",
        )?;
        assert!(failed.promote().is_err());
        drop(failed);
        assert!(!runs.join("run-000001").exists());
        assert_eq!(cleanup_orphan_staging_dirs(&runs)?.len(), 1);
        assert!(!orphan.exists());
        let mut retry = prepare()?;
        retry.promote()?;
        let receipt = runs.join("run-000001/terminal.json");
        fs::write(&receipt, b"committed")?;
        let suspicious = runs.join(".staging-run-000002-1234567890123456");
        fs::create_dir(&suspicious)?;
        fs::write(suspicious.join("started.json"), b"launched")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            runs.join("run-000001"),
            runs.join(".staging-run-000003-1234567890123456"),
        )?;
        assert!(cleanup_orphan_staging_dirs(&runs)?.is_empty());
        assert_eq!(fs::read(receipt)?, b"committed");
        assert!(suspicious.join("started.json").exists());
        Ok(())
    }

    // Exercise the metering and receipt protocol with fixed test programs.
    // Production launch also requires a working OS sandbox.
    #[cfg(unix)]
    fn run_fixture(
        root: &Path,
        script: &str,
        output: bool,
    ) -> Result<RunExecutionReceipt, Box<dyn Error>> {
        let mut spec = make_project(root, script)?;
        if output {
            spec["expected_outputs"] = json!(["out"]);
        }
        let prepared = validate_run_spec_and_prepare_snapshot(root, &make_node()?, &spec, "r")?;
        Ok(execute_with_launcher(
            prepared,
            |_, argv| Ok(argv.to_vec()),
            |_, _, release| release(),
        )?)
    }

    #[cfg(unix)]
    #[test]
    fn timeout_nonzero_overflow_and_missing_output_are_charged_failures() -> TestResult {
        for (script, expected) in [
            ("echo proof; exit 9", "nonzero_exit"),
            ("sleep 10", "timeout"),
            ("yes x", "output_limit"),
            ("exit 0", "missing_output"),
            (
                "ln -s work.sh \"$EXACTORY_OUTPUT_DIR/out\"",
                "invalid_output",
            ),
        ] {
            let tmp = tempfile::tempdir()?;
            let receipt = run_fixture(tmp.path(), script, true)?;
            assert_eq!(receipt.termination, expected);
            assert_eq!(receipt.status, "terminal");
            assert_eq!((receipt.started_units, receipt.charged_units), (1, 1));
            assert!(!receipt.success);
            let dir = tmp.path().join(".search/runs/r");
            assert!(dir.join("launcher.json").is_file());
            assert_eq!(
                read_strict_json_file(&dir.join("terminal.json"))?["result_digest"],
                receipt.result_digest
            );
            assert!(fs::metadata(dir.join("0.stdout"))?.len() <= OUTPUT_LIMIT_BYTES);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn successful_frozen_run_clears_environment_and_interprets_only_once() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let script = r#"test -z "$HOME" && test "$OMP_NUM_THREADS" = 1 || exit 2
printf yes > "$EXACTORY_OUTPUT_DIR/out"
printf changed > work.sh"#;
        let receipt = run_fixture(tmp.path(), script, true)?;
        assert!(receipt.success);
        assert_eq!(receipt.outputs[0]["digest"], compute_sha256_hex(b"yes"));
        assert_eq!(
            fs::read_to_string(tmp.path().join("sample/deterministic/check/work.sh"))?,
            script
        );
        let run = json!(receipt);
        let node = make_node()?;
        let c = make_contract();
        let spec = json!({"result_digest":run["result_digest"],"computation_digest":run["computation_digest"],
            "outcome":"yes","inconclusive_reason":null,"classification":"proof_candidate","root_decision":{"kind":"proof_candidate",
            "reason":"all cases checked"},"remaining_obligation_ids":["o"],"next_action":"check"});
        let obligations = vec!["o".into()];
        let mut interpretations = BTreeMap::new();
        let event = validate_and_apply_interpret(
            &run,
            &c,
            &node,
            &obligations,
            &spec,
            &mut interpretations,
        )?;
        assert_eq!(event["interpretation"]["run_id"], "r");
        assert!(
            validate_and_apply_interpret(
                &run,
                &c,
                &node,
                &obligations,
                &spec,
                &mut interpretations
            )
            .is_err()
        );
        for (field, bad) in [
            ("result_digest", json!("a".repeat(64))),
            ("outcome", json!("UNKNOWN")),
            ("inconclusive_reason", json!("uncertain")),
            ("classification", json!("counterexample_candidate")),
            ("next_action", json!("wrong")),
            ("remaining_obligation_ids", json!(["o", "o"])),
        ] {
            let mut changed = spec.clone();
            changed[field] = bad;
            assert!(
                validate_interpret_spec(&run, &c, &node, &obligations, &changed).is_err(),
                "{field}"
            );
        }
        for (field, bad) in [
            ("status", json!("indeterminate")),
            ("termination", json!("timeout")),
            ("computation_digest", Value::Null),
            ("interpretation", json!({})),
            ("success", json!(false)),
        ] {
            let mut changed = run.clone();
            changed[field] = bad;
            assert!(
                validate_interpret_spec(&changed, &c, &node, &obligations, &spec).is_err(),
                "{field}"
            );
        }
        fs::write(tmp.path().join(".search/runs/r/output/out"), "changed")?;
        assert!(validate_interpret_spec(&run, &c, &node, &obligations, &spec).is_err());
        Ok(())
    }

    #[test]
    fn historical_decoder_distinguishes_rust_and_checks_internal_operation_batches() -> TestResult {
        let claim = make_node()?["claim"].clone();
        let mut tree = json!({"schema_version":1,"objective_id":"o","contract":{"original_claim":claim},
            "events":[{"sequence":1,"kind":"service_operation","request_id":"req","payload":{"command":"begin",
            "target":"n","spec_digest":"a".repeat(64),"operations":[{"kind":"move_reserved","payload":{"reservation":{"id":"m"}}}],
            "effects":[]}}]});
        let before = tree.clone();
        let summary = decode_historical_python_tree(&tree)?.ok_or("Missing decoded tree")?;
        assert_eq!((summary.revision, summary.reserved_moves), (1, 1));
        assert_eq!(tree, before);
        tree["events"][0]["payload"]["command"] = json!("render");
        assert!(decode_historical_python_tree(&tree).is_err());
        tree["events"][0]["sequence"] = json!(2);
        assert!(decode_historical_python_tree(&tree).is_err());
        tree["contract"]["original_claim"]["quantifiers"] = json!(["all"]);
        assert!(decode_historical_python_tree(&tree)?.is_none());
        Ok(())
    }

    const COMPLETED_RUN: &[u8] =
        include_bytes!("../../tests/fixtures/historical/historical-v1-completed-run.json");
    const RELEASE: &[u8] =
        include_bytes!("../../tests/fixtures/historical/standalone-release-replay.json");
    const DRAFT: &[u8] =
        include_bytes!("../../tests/fixtures/historical/standalone-draft-replay.json");

    fn historical_fixture(raw: &[u8]) -> Result<(Value, Value), Box<dyn Error>> {
        let fixture: Value = serde_json::from_slice(raw)?;
        let Some(encoded) = fixture["tree_base64"].as_str() else {
            return Ok((
                fixture["document"].clone(),
                fixture["document_digest"].clone(),
            ));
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
        assert_eq!(compute_sha256_hex(&bytes), fixture["tree_sha256"]);
        Ok((
            serde_json::from_slice(&bytes)?,
            fixture["tree_sha256"].clone(),
        ))
    }

    #[test]
    fn historical_invalidation_revokes_direct_and_transitive_closure() -> TestResult {
        for (extra, invalidation) in [
            (false, json!({"acceptance_id":"acceptance-000001"})),
            (true, json!({"acceptance_ids":["acceptance-000001"]})),
            (true, json!({"route_id":"route-1"})),
            (true, json!({"unknown":"untraceable"})),
        ] {
            let (mut tree, _) = historical_fixture(RELEASE)?;
            let events = tree["events"].as_array_mut().ok_or("Missing events")?;
            let mut completion = events.pop().ok_or("Missing completion")?;
            if extra {
                let mut next = events.last().ok_or("Missing acceptance")?.clone();
                next["sequence"] = json!(11);
                next["request_id"] = json!("second-acceptance");
                let p = &mut next["payload"];
                p["acceptance"]["dependency_ids"] = json!(["acceptance-000001"]);
                p["acceptance"]["route_bindings"] = json!([{"route_id":"route-1"}]);
                p["digest"] = json!(compute_canonical_digest(&p["acceptance"])?);
                events.push(next);
                completion["sequence"] = json!(12);
                let p = &mut completion["payload"];
                for field in ["subject", "audit"] {
                    p["closure"][field]["acceptance_ids"] = json!(["acceptance-000002"]);
                }
                p["digest"] = json!(compute_canonical_digest(&p["closure"])?);
            }
            events.push(completion);
            assert_eq!(
                decode_historical_python_tree(&tree)?
                    .ok_or("Missing projection")?
                    .proof_status,
                "proved"
            );
            let events = tree["events"].as_array_mut().ok_or("Missing events")?;
            events.push(json!({"sequence":events.len()+1,"request_id":"invalidate","kind":"evidence_invalidated","payload":invalidation}));
            assert_eq!(
                decode_historical_python_tree(&tree)?
                    .ok_or("Missing projection")?
                    .proof_status,
                "invalidated"
            );
        }
        Ok(())
    }

    #[test]
    fn historical_route_invalidation_survives_later_acceptance_and_completion() -> TestResult {
        let (mut tree, _) = historical_fixture(RELEASE)?;
        let events = tree["events"].as_array_mut().ok_or("Missing events")?;
        let mut completion = events.pop().ok_or("Missing completion")?;
        let mut accepted = events.pop().ok_or("Missing acceptance")?;
        events.push(
            json!({"sequence":10,"request_id":"audit","kind":"service_operation","payload":{
            "command":"audit","target":null,"spec_digest":"b".repeat(64),"operations":[
                {"kind":"evidence_invalidated","payload":{"route_id":"old-route"}}],"effects":[]}}),
        );
        accepted["sequence"] = json!(11);
        accepted["payload"]["acceptance"]["route_bindings"] = json!([{"route_id":"old-route"}]);
        accepted["payload"]["digest"] = json!(compute_canonical_digest(
            &accepted["payload"]["acceptance"]
        )?);
        events.push(accepted);
        completion["sequence"] = json!(12);
        events.push(completion);
        let history = decode_historical_python_tree(&tree)?.ok_or("Missing history")?;
        assert_eq!(history.proof_status, "invalidated");
        assert!(
            history
                .invalidated_acceptance_ids
                .contains("acceptance-000001")
        );
        Ok(())
    }

    #[test]
    fn decodes_committed_python_release_fixtures() -> TestResult {
        for raw in [COMPLETED_RUN, RELEASE, DRAFT] {
            let (tree, digest) = historical_fixture(raw)?;
            let summary =
                decode_historical_python_tree(&tree)?.ok_or("Missing Python projection")?;
            assert_eq!(digest, summary.document_digest);
            if raw == COMPLETED_RUN {
                assert_eq!(
                    (summary.revision, summary.used_runs, summary.reserved_moves),
                    (10, 1, 1)
                );
                assert_eq!(summary.proof_status, "open");
                assert!(summary.runs["run-000001"]["computation_digest"].is_null());
            } else {
                assert_eq!((summary.revision, summary.used_moves), (11, 1));
                assert_eq!(summary.proof_status, "proved");
            }
        }
        Ok(())
    }

    #[test]
    fn finite_scope_requires_finite_root_and_audited_transitive_dependencies() -> TestResult {
        let mut node = make_node()?;
        if let Some(obj) = node.as_object_mut() {
            obj.remove("computation");
        }
        let mut c = make_contract();
        let amend = |node: &Value, c: &Value| -> CoreResult<Value> {
            let subject =
                json!({"node_id":"n","proposal_digest":node["proposal_digest"],"computation":c});
            let spec = json!({"proposal_digest":node["proposal_digest"],"computation":c,"inputs":[],
                "review":make_review(&subject,&node["claim"])?});
            validate_and_apply_amend_computation_verified(
                node,
                &spec,
                &node["admission"],
                &mut BTreeMap::new(),
                &authority(
                    Path::new("."),
                    &review_context(node)?,
                    &TestVerifier::default(),
                ),
            )
        };
        node["basis_context"] =
            json!({"contract":{"original_claim":{"scope":{"kind":"named","name":"all"}}}});
        assert!(amend(&node, &c).is_err());
        let cp = json!({"claim":node["claim"]});
        let dep = json!({"status":"accepted","outcome":"proof","standard":"reviewed","classification":"analytical",
            "checkpoint_id":"cp","checkpoint_digest":compute_canonical_digest(&cp)?,"dependency_ids":[],"obligation_id":"support"});
        let mut parent = dep.clone();
        parent["dependency_ids"] = json!(["dep"]);
        node["basis_context"] = json!({"contract":{"original_claim":node["claim"]},"checkpoints":{"cp":cp},
            "acceptances":{"dep":dep,"parent":parent},"audited_acceptance_ids":["parent","dep"]});
        c["basis"]["dependencies"] = json!([{"acceptance_id":"parent","acceptance_digest":compute_canonical_digest(&parent)?,
            "claim_digest":node["claim_digest"]}]);
        amend(&node, &c)?;
        node["basis_context"]["audited_acceptance_ids"] = json!(["parent"]);
        assert!(amend(&node, &c).is_err());
        node["basis_context"]["audited_acceptance_ids"] = json!(["parent", "dep"]);
        node["basis_context"]["acceptances"]["dep"]["status"] = json!("invalidated");
        assert!(amend(&node, &c).is_err());
        node["basis_context"]["acceptances"]["dep"] = dep;
        let mut stronger = cp.clone();
        stronger["claim"]["assumption_ids"] = json!(["extra"]);
        node["basis_context"]["checkpoints"]["extra"] = stronger.clone();
        node["basis_context"]["acceptances"]["dep"]["checkpoint_id"] = json!("extra");
        node["basis_context"]["acceptances"]["dep"]["checkpoint_digest"] =
            json!(compute_canonical_digest(&stronger)?);
        assert!(amend(&node, &c).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn verification_review_pins_input_modes_checker_and_environment() -> TestResult {
        let root = tempfile::tempdir()?;
        let node = make_node()?;
        let step = root.path().join("sample/deterministic/check");
        fs::create_dir_all(&step)?;
        let file = step.join("check.sh");
        fs::write(&file, b"exit 0")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700))?;
        let sh = fs::canonicalize("/bin/sh")?;
        let path = "sample/deterministic/check/check.sh";
        let mut spec = json!({"kind":"certificate","step_dir":"check","artifacts":[{"path":path,"role":"checker",
            "digest":compute_sha256_hex(b"exit 0")}],"environment":{"PATH":"/usr/bin:/bin"},"input_modes":[{"path":path,"mode":448}],
            "expected_outputs":[],"dependency_enumeration":"shell","timeout_seconds":2,
            "external_dependencies":[{"path":sh,"digest":compute_file_hashes(&sh)?.sha256_hex}]});
        let subject = json!({"node_id":"n","task":node["admission"]["task"],"spec_without_input_review":spec});
        spec["input_review"] = make_review(&subject, &node["claim"])?;
        let mut bad = spec.clone();
        bad["environment"]["LANG"] = json!("C");
        assert!(validate_run_spec_and_prepare_snapshot(root.path(), &node, &bad, "r").is_err());
        assert!(validate_run_spec_and_prepare_snapshot(root.path(), &node, &spec, "r").is_err());
        let prepared = validate_run_spec_and_prepare_snapshot_verified(
            root.path(),
            &node,
            &spec,
            "r",
            &authority(
                root.path(),
                &review_context(&node)?,
                &TestVerifier::default(),
            ),
        )?;
        assert_eq!(
            prepared.reservation()["input_review_standing"]["standing"],
            "verified_assignment"
        );
        assert_eq!(
            prepared.reservation()["commands"],
            json!([[sh, "check.sh"]])
        );
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
        let receipt = execute_prepared_run(prepared)?;
        assert_eq!(receipt.charged_units, 0);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn controlled_run_waits_for_authorization_to_return_before_launch() -> TestResult {
        for approved in [false, true] {
            let tmp = tempfile::tempdir()?;
            let spec = make_project(tmp.path(), "exit 0")?;
            let prepared =
                validate_run_spec_and_prepare_snapshot(tmp.path(), &make_node()?, &spec, "r")?;
            let mut called = false;
            let receipt = execute_controlled_run(prepared, |run, identity, commit| {
                called = true;
                assert_eq!(run["token"], identity["token"]);
                if approved {
                    commit()?;
                }
                assert!(!tmp.path().join(".search/runs/r/started.json").exists());
                Err(CoreError::Validation("authorization interrupted".into()))
            })?;
            assert!(called);
            assert_eq!(receipt["started_units"], 0);
            assert_eq!(receipt["charged_units"], 0);
            assert_eq!(receipt["termination"], "never_started");
            assert!(!tmp.path().join(".search/runs/r/started.json").exists());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reviewed_historical_migration_preserves_usage_and_charges_one_new_run() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let (tree, digest) = historical_fixture(COMPLETED_RUN)?;
        let history = decode_historical_python_tree(&tree)?.ok_or("Missing history")?;
        let proposal = &history.proposals["proposal-000001"];
        let p = &proposal["record"];
        let subject = json!({"proposal_id":"proposal-000001","proposal_digest":proposal["digest"],
            "snapshot_digest":digest,"claim":p["claim"]});
        let migration =
            json!({"subject":subject,"review":make_review(&subject,&p["claim"])?,"inputs":[]});
        let ctx = build_strategy_context_data(&StrategyContextSummary {
            objective_id: history.objective_id.clone(),
            contract_digest: history.contract_digest.clone(),
            ..Default::default()
        })?;
        let verifier = TestVerifier::default();
        let auth = authority(root, &ctx, &verifier);
        assert!(
            validate_and_apply_historical_migration(&tree, &migration, &unverified(root)).is_err()
        );
        let migrated = validate_and_apply_historical_migration(&tree, &migration, &auth)?;
        let mut node = migrated["node"].clone();
        assert_eq!(
            node["historical_reserved_move_ids"],
            json!(["move-node-000001-1"])
        );
        assert_eq!(migrated["history"]["document_digest"], digest);
        assert_eq!(
            migrated["history"]["runs"]["run-000001"],
            history.runs["run-000001"]
        );
        assert_eq!(migrated["accounts"]["account-000001"]["used_runs"], 1);
        assert_eq!(node["remaining_runs"], 23);
        assert_eq!(node["proposal_digest"], proposal["digest"]);
        let mut computation = make_contract();
        computation["basis"]["kind"] = json!("diagnostic");
        let amendment = json!({"node_id":node["id"],"proposal_digest":node["proposal_digest"],"computation":computation});
        let mut review = make_review(&amendment, &p["claim"])?;
        review["reviewer"]["attestation_id"] = json!("review-assignment:new");
        let spec = json!({"proposal_digest":proposal["digest"],"computation":computation,"review":review,"inputs":[]});
        let job = make_project(root, "exit 0")?;
        assert!(validate_run_spec_and_prepare_snapshot(root, &node, &job, "run-000002").is_err());
        let mut current = StrategyContextSummary {
            objective_id: history.objective_id,
            contract_digest: history.contract_digest,
            ..Default::default()
        };
        current.nodes.insert("node-000001".into(), node.clone());
        let event = validate_and_apply_amend_computation_verified(
            &node,
            &spec,
            proposal,
            &mut BTreeMap::new(),
            &authority(root, &build_strategy_context_data(&current)?, &verifier),
        )?;
        node["computation"] = event["subject"]["computation"].clone();
        assert!(validate_run_spec_and_prepare_snapshot(root, &node, &job, "run-000002").is_err());
        node["reservation_id"] = json!("move-node-000001-1");
        assert!(validate_run_spec_and_prepare_snapshot(root, &node, &job, "run-000002").is_err());
        node["reservation_id"] = json!("move-node-000001-2");
        let prepared = validate_run_spec_and_prepare_snapshot(root, &node, &job, "run-000002")?;
        let receipt = execute_with_launcher(
            prepared,
            |_, argv| Ok(argv.to_vec()),
            |_, _, permit| permit(),
        )?;
        assert!(receipt.success);
        assert_eq!(receipt.reservation["account_id"], "account-000001");
        assert_eq!(receipt.charged_units, 1);
        assert_eq!(
            migrated["history"]["used_runs"]
                .as_u64()
                .ok_or("Missing usage")?
                + receipt.charged_units,
            2
        );
        Ok(())
    }

    #[test]
    fn indeterminate_refinement_replaces_the_original_charge() -> TestResult {
        let reservation = json!({"id":"r","token":"token","reserved_units":2});
        let original = json!({"run_id":"r","token":"token","status":"indeterminate","reservation":reservation,"charged_units":2});
        let mut terminal = json!({"run_id":"r","token":"token","status":"terminal","reservation":reservation,"charged_units":1,"started_units":1});
        assert_eq!(settled_run_usage(7, &original, &terminal)?, 6);
        let mut conflict = original.clone();
        conflict["token"] = json!("different");
        assert!(settled_run_usage(7, &conflict, &terminal).is_err());
        assert!(settled_run_usage(7, &terminal, &terminal).is_err());
        terminal["token"] = json!("other");
        assert!(settled_run_usage(7, &original, &terminal).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn controlled_settlement_observes_receipt_after_authorization_unlocks() -> TestResult {
        let root = tempfile::tempdir()?;
        let spec = make_project(root.path(), "exit 0")?;
        let prepared = validate_run_spec_and_prepare_snapshot(
            root.path(),
            &make_node()?,
            &spec,
            "run-000001",
        )?;
        let writer = std::sync::Mutex::new(0u8);
        let path = prepared.dir.clone();
        let receipt = execute_controlled_run_with_settlement(
            prepared,
            |run, _, commit| {
                let mut locked = writer
                    .try_lock()
                    .map_err(|_| CoreError::Validation("Busy controller".into()))?;
                commit()?;
                assert!(!path.join("started.json").exists());
                *locked = 1;
                Ok(read_text(&run["token"])?.into())
            },
            |receipt| {
                let mut locked = writer
                    .try_lock()
                    .map_err(|_| CoreError::Validation("Busy controller".into()))?;
                assert_eq!(*locked, 1);
                assert_eq!(
                    read_strict_json_file(&path.join("terminal.json"))?,
                    *receipt
                );
                *locked = 2;
                Ok(())
            },
        )?;
        assert_eq!(receipt["charged_units"], 1);
        assert_eq!(
            writer
                .into_inner()
                .map_err(|_| "Poisoned controller lock")?,
            2
        );
        Ok(())
    }

    #[test]
    fn live_lean_inventory_binds_project_metadata() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let project = root.join("sample/deterministic/check");
        fs::create_dir_all(&project)?;
        fs::write(project.join("lean-toolchain"), "leanprover/lean4:v4.19.0")?;
        fs::write(project.join("lakefile.toml"), "name = 'demo'")?;
        let inventory = resolve_live_lean_toolchain_inventory(root, "sample")?;
        let pin = json!(compute_canonical_digest(&inventory)?);
        let mut reservation = json!({"toolchain_inventory_digest":pin});
        bind_lean_inventory(&mut reservation, &inventory)?;
        assert_eq!(reservation["toolchain_inventory"], inventory);
        assert_eq!(read_list(&inventory["files"])?.len(), 2);
        fs::write(project.join("lakefile.toml"), "name = 'other'")?;
        let changed = resolve_live_lean_toolchain_inventory(root, "sample")?;
        assert!(bind_lean_inventory(&mut reservation, &changed).is_err());
        fs::write(project.join("lean-toolchain"), "")?;
        assert!(resolve_live_lean_toolchain_inventory(root, "sample").is_err());
        assert!(resolve_live_lean_toolchain_inventory(root, "../sample").is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn failed_run_accepts_inconclusive_interpretation_only_as_non_candidate() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let receipt = run_fixture(tmp.path(), "echo yes; exit 1", false)?;
        let run = json!(receipt);
        let mut spec = json!({"result_digest":run["result_digest"],"computation_digest":run["computation_digest"],
            "outcome":"yes","inconclusive_reason":null,"classification":"proof_candidate",
            "root_decision":{"kind":"undecided","reason":"check failed"},"remaining_obligation_ids":[],"next_action":"check"});
        let node = make_node()?;
        assert!(validate_interpret_spec(&run, &make_contract(), &node, &[], &spec).is_err());
        spec["outcome"] = Value::Null;
        spec["inconclusive_reason"] = json!("nonzero");
        spec["classification"] = json!("undecided");
        let event = validate_interpret_spec(&run, &make_contract(), &node, &[], &spec)?;
        assert_eq!(event["interpretation"]["classification"], "undecided");
        Ok(())
    }

    #[test]
    fn reduction_requires_pinned_route_and_no_unresolved_unbounded_tail() -> TestResult {
        let mut node = make_node()?;
        node["claim"]["quantifiers"] = json!(["all"]);
        let claim = &node["claim"];
        let mut root_claim = claim.clone();
        root_claim["statement"] = json!("Original statement");
        let contract = json!({"original_claim":root_claim,"root_obligation":"root"});
        let route = json!({"id":"r","conclusion":"root","premises":["o","tail"],"status":"established",
            "establishment":{"kind":"reduction_acceptance","acceptance_id":"a","checkpoint_id":"c","review_id":"review"}});
        let implication = super::super::build_canonical_route_review_packet_and_digest(
            "objective",
            &compute_canonical_digest(&contract)?,
            "r",
            &route,
            |id| {
                super::super::compute_claim_identity(if id == "root" { &root_claim } else { claim })
                    .map(Some)
            },
        )?
        .0;
        let cp = json!({"id":"c","claim":root_claim,"verification_status":"verified","obligation_id":"root","kind":"reduction","route_id":"r",
            "result_candidate":{"outcome":"reduction","classification":"analytical","standard":"reviewed","dependency_ids":["dep"],
            "route_id":"r","premise_obligation_ids":["o","tail"],"route_implication_digest":implication,
            "claim_identity":super::super::compute_claim_identity(&root_claim)?}});
        let dep = json!({"id":"dep","status":"accepted","outcome":"proof","classification":"computational","standard":"certificate",
            "obligation_id":"other","checkpoint_id":"other-cp","dependency_ids":[]});
        let acceptance = json!({"id":"a","status":"accepted","outcome":"reduction","classification":"analytical",
            "standard":"reviewed","checkpoint_id":"c","review_id":"review","route_id":"r",
            "verified_analytical_evidence":{"checkpoint_sha256":super::super::compute_checkpoint_canonical_digest(&cp)?},
            "dependency_ids":["dep"],"obligation_id":"root"});
        let support = json!({"id":"other-cp","claim":claim,"kind":"proof","obligation_id":"other"});
        let mut dep = dep;
        dep["review"] = json!({"id":"support-review","target_id":"other-cp","kind":"result","decision":"approve",
            "reviewed_packet_sha256":super::super::compute_checkpoint_canonical_digest(&support)?});
        let graph = json!({"objective_id":"objective","contract":contract,"audited_acceptance_ids":["a","dep"],
            "acceptances":{"a":acceptance,"dep":dep},"checkpoints":{"c":cp,"other-cp":support},"routes":{"r":route},
            "obligations":{"o":{"claim":claim},"tail":{"claim":claim},"root":{"claim":root_claim}}});
        let mut c = make_contract();
        c["basis"]["kind"] = json!("finite_residue");
        c["basis"]["reduction_acceptance_id"] = json!("a");
        c["basis"]["dependencies"] = json!([{"acceptance_id":"a","acceptance_digest":compute_canonical_digest(&acceptance)?,
            "claim_digest":compute_canonical_digest(&root_claim)?}]);
        node["basis_context"] = graph.clone();
        validate_basis_context(&c, &node["admission"], &node)?;
        for (path, bad) in [
            ("/routes/r/status", json!("proposed")),
            ("/routes/r/establishment/acceptance_id", json!("dep")),
            ("/routes/r/premises", json!(["tail", "o"])),
            ("/routes/r/id", json!("other")),
            ("/routes/r/conclusion", json!("tail")),
            ("/acceptances/dep/status", json!("invalidated")),
            (
                "/checkpoints/other-cp/claim/statement",
                json!("changed support"),
            ),
            ("/checkpoints/other-cp/kind", json!("reduction")),
            ("/checkpoints/c/claim/statement", json!("changed")),
            ("/obligations/tail/claim/statement", json!("changed")),
            (
                "/obligations/tail/claim/scope",
                json!({"kind":"named","name":"infinite"}),
            ),
        ] {
            node["basis_context"] = graph.clone();
            *node["basis_context"]
                .pointer_mut(path)
                .ok_or("Missing field")? = bad;
            assert!(
                validate_basis_context(&c, &node["admission"], &node).is_err(),
                "{path}"
            );
        }
        node["basis_context"] = graph;
        node["basis_context"]["routes"]["r"]["establishment"] =
            json!({"kind":"route_review","review_id":"rr"});
        assert!(validate_basis_context(&c, &node["admission"], &node).is_err());
        node["basis_context"]["reviews"]["rr"] = json!({"id":"rr","target_id":"r","decision":"approve","kind":"result",
            "reviewed_packet_sha256":implication,"blocking_objections":[]});
        validate_basis_context(&c, &node["admission"], &node)?;
        Ok(())
    }

    #[test]
    fn standalone_basis_needs_two_distinct_approvers() -> TestResult {
        let mut node = make_node()?;
        let mut c = make_contract();
        c["basis"]["kind"] = json!("standalone");
        let first = json!({"actor_id":"b","attestation_id":"b1"});
        let second = json!({"actor_id":"c","attestation_id":"c1"});
        for approvers in [json!([first]), json!([first, first])] {
            node["basis_context"]["independent_approvers"] = approvers;
            assert!(validate_basis_context(&c, &node["admission"], &node).is_err());
        }
        node["basis_context"]["independent_approvers"] = json!([first, second]);
        validate_basis_context(&c, &node["admission"], &node)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn existing_terminal_receipt_is_never_overwritten() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let spec = make_project(tmp.path(), "exit 0")?;
        let prepared =
            validate_run_spec_and_prepare_snapshot(tmp.path(), &make_node()?, &spec, "r")?;
        let mut prepared = prepared;
        prepared.promote()?;
        let receipt = tmp.path().join(".search/runs/r/terminal.json");
        fs::write(&receipt, b"existing")?;
        assert!(execute_prepared_run(prepared).is_err());
        assert_eq!(fs::read(receipt)?, b"existing");
        Ok(())
    }

    #[test]
    fn fresh_verification_requires_exact_foundation_and_admission_digest() -> TestResult {
        let mut node = make_node()?;
        node["admission"]["role"] = json!("verification");
        node["admission"]["proposal_digest"] = json!("a".repeat(64));
        let f = json!({"schema_version":1,"workspace":".","profile":"verification","revision":3,
            "snapshot_digest":"b".repeat(64),"preparation_digest":"c".repeat(64),
            "claim_binding":{"root_claim_digest":"a".repeat(64),"claim_digest":node["claim_digest"],"evidence":[{}],"reason":"bound"}});
        assert!(validate_foundation(&f, &node).is_err());
        let mut empty = f.clone();
        empty["claim_binding"]["root_claim_digest"] = node["claim_digest"].clone();
        assert!(validate_foundation(&empty, &node).is_err());
        empty["claim_binding"]["evidence"] =
            json!([{"record_id":"reading-1","digest":"a".repeat(64)}]);
        validate_foundation(&empty, &node)?;
        let digest = compute_sha256_hex(b"Source passage.");
        empty["claim_binding"]["evidence"] = json!([{"version_id":"version-1","source_id":"source-1",
            "artifact":{"path":format!("research/sources/objects/{digest}"),"size":15,"sha256":digest,"media_type":"text/plain"},
            "locator":{"kind":"span","start":0,"end":15,"sha256":digest,"excerpt":"Source passage."}}]);
        let verifier = TestVerifier {
            foundation: Some(empty.clone()),
            ..Default::default()
        };
        let context = review_context(&node)?;
        let auth = authority(Path::new("."), &context, &verifier);
        verify_foundation_against_store(&empty, &node, &auth)?;
        empty["claim_binding"]["evidence"][0]["source_id"] = json!("different-source");
        assert!(verify_foundation_against_store(&empty, &node, &auth).is_err());
        let mut subject = json!({"node_id":"n","proposal_digest":node["proposal_digest"],"previous_snapshot_digest":null,
            "reason":"recheck","foundation":f});
        subject["foundation"]["claim_binding"]["root_claim_digest"] = node["claim_digest"].clone();
        let spec =
            json!({"subject":subject,"inputs":[],"review":make_review(&subject,&node["claim"])?});
        assert!(validate_amend_foundation_spec(&node, &spec, None).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn two_command_reservation_charges_only_started_commands() -> TestResult {
        // Exercise the two-command meter with deterministic programs. No
        // installed Lean toolchain or authenticated theorem credit is involved.
        for (first, units) in [("exit 1", 1), ("exit 0", 2)] {
            let tmp = tempfile::tempdir()?;
            let spec = make_project(tmp.path(), first)?;
            let mut prepared =
                validate_run_spec_and_prepare_snapshot(tmp.path(), &make_node()?, &spec, "r")?;
            prepared
                .commands
                .push(vec!["/bin/sh".into(), "-c".into(), "exit 0".into()]);
            prepared.promote()?;
            prepared.run["commands"] = json!(prepared.commands);
            prepared.run["reserved_units"] = json!(2);
            write_canonical_file(
                &prepared.dir.join("config.json"),
                &json!({"run":prepared.run,"inputs":prepared.manifest,"toolchain_inventory":null}),
                false,
            )?;
            let receipt = execute_with_launcher(
                prepared,
                |_, argv| Ok(argv.to_vec()),
                |_, _, release| release(),
            )?;
            assert_eq!(
                (receipt.started_units, receipt.charged_units),
                (units, units)
            );
            assert_eq!(receipt.success, units == 2);
            assert!(!receipt.proof_credit);
        }
        Ok(())
    }

    #[test]
    fn lean_inspection_source_must_match_reviewed_type_and_declaration() -> TestResult {
        let file = |contents: &str| FrozenFile {
            bytes: contents.as_bytes().to_vec(),
            mode: 0o600,
        };
        let inputs = BTreeMap::from([
            (
                "step/step.json".into(),
                file(r#"{"theorem":"Demo.result"}"#),
            ),
            ("step/Main.lean".into(), file("namespace Demo")),
            ("step/lean-toolchain".into(), file("pinned")),
        ]);
        let source = "import Main\n#eval IO.println \"EXACTORY_TYPE_BEGIN\"\n#check @Demo.result\n#eval IO.println \"EXACTORY_TYPE_END\"\ntheorem exactory_correspondence : True := @Demo.result\n#print axioms Demo.result\n#print axioms exactory_correspondence\n";
        let mut spec = json!({"requested_declaration":"Demo.result","requested_type":"True",
            "inspection_source_digest":compute_sha256_hex(source.as_bytes())});
        assert_eq!(build_lean_inspection(&spec, &inputs, "step")?, source);
        spec["requested_type"] = json!("False");
        assert!(build_lean_inspection(&spec, &inputs, "step").is_err());
        spec["requested_type"] = json!("True");
        spec["requested_declaration"] = json!("Other.result");
        assert!(build_lean_inspection(&spec, &inputs, "step").is_err());
        Ok(())
    }
}
