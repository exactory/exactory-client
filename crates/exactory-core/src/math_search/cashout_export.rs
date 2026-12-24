//! Read-only solver cashout exporter projecting `exactory-lean-cashout-bundle-v1`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use serde_json::Value;

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::compute_sha256_hex;
use crate::lean_cashout::{
    CashoutAxiomStatus, CashoutDeclarationMaterial, CashoutKernel, CashoutLeanFile, CashoutOrigin,
    CashoutSemanticCorrespondenceStanding, CashoutTheoremEvidence, CashoutTheoremOutcome,
    CashoutUnitKind, CashoutVerificationStanding, LeanCashoutBundle, LeanCashoutEntry,
    LeanCashoutSource, build_lean_cashout_entry, compute_attack_root_digest,
    finalize_lean_cashout_bundle,
};
use crate::math_search::lean_declaration::load_authenticated_declaration_receipts_for_attack;
use crate::math_search::unit_evidence::{
    UnitCashoutProposal, UnitStampStanding, parse_unit_lean_cashout_metadata,
    verify_unit_stamp_and_read_metadata_read_only,
};
use crate::math_search::{
    FORMAL_CORRESPONDENCE_DIRECT, STEP_VERIFICATION_RECEIPT_FILE_NAME,
    STEP_VERIFIER_STANDING_PRODUCTION, VerifiedStepOutcome, canonicalize_confined_step_dir,
    canonicalize_deterministic_root, is_regular_dir, read_confined_regular_file, validate_slug,
    validate_step_evidence_against_policy, verify_confined_step_evidence_with_results,
};
use crate::store::compute_canonical_digest;
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

type DeclKey = (String, String, String);

fn build_material_from_receipt(rec: &Value) -> CoreResult<CashoutDeclarationMaterial> {
    let get_str = |ptr: &str, label: &str| -> CoreResult<String> {
        rec.pointer(ptr)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                CoreError::Validation(format!("declaration_receipt_invalid: missing {label}"))
            })
    };
    let get_str_vec = |ptr: &str, label: &str| -> CoreResult<Vec<String>> {
        let arr = rec.pointer(ptr).and_then(Value::as_array).ok_or_else(|| {
            CoreError::Validation(format!("declaration_receipt_invalid: missing {label}"))
        })?;
        arr.iter()
            .map(|v| {
                v.as_str().map(str::to_string).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "declaration_receipt_invalid: {label} element must be string"
                    ))
                })
            })
            .collect()
    };
    let mathlib_commit = match rec.get("mathlib_commit") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) | None => None,
        Some(_) => {
            return Err(CoreError::Validation(
                "declaration_receipt_invalid: mathlib_commit must be string or null".into(),
            ));
        }
    };
    Ok(CashoutDeclarationMaterial {
        declaration_receipt_sha256: get_str("/receipt_sha256", "receipt_sha256")?,
        lean_file: CashoutLeanFile {
            path: get_str("/lean_file/path", "lean_file.path")?,
            sha256: get_str("/lean_file/sha256", "lean_file.sha256")?,
        },
        type_digest: get_str("/type_digest", "type_digest")?,
        value_digest: get_str("/value_digest", "value_digest")?,
        dependency_closure_digest: get_str(
            "/dependency_closure_digest",
            "dependency_closure_digest",
        )?,
        environment_digest: get_str("/environment_digest", "environment_digest")?,
        mathlib_commit,
        mathlib_imports: get_str_vec("/mathlib_imports", "mathlib_imports")?,
        dependency_declarations: get_str_vec(
            "/dependency_declarations",
            "dependency_declarations",
        )?,
    })
}

fn map_outcome(raw: &str) -> CashoutTheoremOutcome {
    match raw {
        "counterexample" => CashoutTheoremOutcome::Counterexample,
        "reduction" => CashoutTheoremOutcome::Reduction,
        "obstruction" => CashoutTheoremOutcome::Obstruction,
        _ => CashoutTheoremOutcome::Proof,
    }
}

fn map_unit_kind_from_outcome(outcome: CashoutTheoremOutcome) -> CashoutUnitKind {
    match outcome {
        CashoutTheoremOutcome::Counterexample => CashoutUnitKind::Counterexample,
        CashoutTheoremOutcome::Reduction => CashoutUnitKind::Reduction,
        CashoutTheoremOutcome::Obstruction => CashoutUnitKind::ScopedObstruction,
        CashoutTheoremOutcome::Proof => CashoutUnitKind::Theorem,
    }
}

fn matches_theorem_declaration_receipt(
    decl: &Value,
    step_reg: &Value,
    canonical_inner_receipt_sha: &str,
) -> bool {
    if decl.get("decl_kind").and_then(Value::as_str) != Some("theorem") {
        return false;
    }
    if decl.get("module").and_then(Value::as_str)
        != step_reg
            .pointer("/formal_target/module")
            .and_then(Value::as_str)
        || decl.get("declaration_name").and_then(Value::as_str)
            != step_reg
                .pointer("/formal_target/declaration")
                .and_then(Value::as_str)
    {
        return false;
    }
    let linked_sha = decl.get("theorem_receipt_sha256").and_then(Value::as_str);
    if let Some(r) = linked_sha
        && r != canonical_inner_receipt_sha
    {
        return false;
    }
    // Always verify exact source, binary, and toolchain agreement (especially when theorem_receipt_sha256 is null).
    let (Some(lean_file_path), Some(lean_file_sha)) = (
        decl.pointer("/lean_file/path").and_then(Value::as_str),
        decl.pointer("/lean_file/sha256").and_then(Value::as_str),
    ) else {
        return false;
    };
    let source_matches = step_reg
        .get("lean_source_digests")
        .and_then(Value::as_object)
        .and_then(|m| m.get(lean_file_path))
        .and_then(Value::as_str)
        == Some(lean_file_sha);
    if !source_matches {
        return false;
    }
    let (Some(decl_prog_sha), Some(step_prog_sha)) = (
        decl.get("lean_program_sha256").and_then(Value::as_str),
        step_reg
            .pointer("/toolchain/lean_program_sha256")
            .and_then(Value::as_str),
    ) else {
        return false;
    };
    if decl_prog_sha != step_prog_sha {
        return false;
    }
    let decl_tc = decl.get("lean_toolchain").and_then(Value::as_str);
    let step_tc = step_reg
        .pointer("/toolchain/lean_toolchain")
        .and_then(Value::as_str)
        .or_else(|| {
            step_reg
                .pointer("/toolchain/lean_version")
                .and_then(Value::as_str)
        });
    if let (Some(dtc), Some(stc)) = (decl_tc, step_tc)
        && dtc != stc
    {
        return false;
    }
    true
}

fn build_theorem_kernel_from_outcome(
    step_dir: &str,
    result_sha256: &str,
    receipt_sha256: &str,
    outcome: &VerifiedStepOutcome,
    decl_receipt_opt: Option<&Value>,
) -> CoreResult<(
    CashoutKernel,
    CashoutTheoremOutcome,
    CashoutSemanticCorrespondenceStanding,
)> {
    let reg = outcome.registry_record.as_ref().ok_or_else(|| {
        CoreError::Validation(format!(
            "evidence_verifier_record_missing: step '{step_dir}' missing authenticated registry record"
        ))
    })?;
    let ft = reg.get("formal_target").ok_or_else(|| {
        CoreError::Validation(format!(
            "evidence_formal_target_missing: step '{step_dir}' missing formal_target"
        ))
    })?;
    let module = ft
        .get("module")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation("evidence_formal_target_invalid: missing module".into())
        })?
        .to_string();
    let declaration_name = ft
        .get("declaration")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation("evidence_formal_target_invalid: missing declaration".into())
        })?
        .to_string();
    let formal_target_digest = ft
        .get("formal_target_digest")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_target_invalid: missing formal_target_digest".into(),
            )
        })?
        .to_string();
    let formal_obligation_expression = ft
        .get("formal_obligation_expression")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "evidence_formal_target_invalid: missing formal_obligation_expression".into(),
            )
        })?
        .to_string();
    let outcome_kind = map_outcome(ft.get("outcome").and_then(Value::as_str).unwrap_or("proof"));
    let formal_semantics = reg.get("formal_semantics").filter(|v| !v.is_null()).ok_or_else(|| {
        CoreError::Validation(format!(
            "evidence_formal_semantics_missing: step '{step_dir}' missing authenticated formal_semantics"
        ))
    })?;
    let formal_semantics_digest = compute_canonical_digest(formal_semantics)?;
    let lean_program_sha256 = reg
        .pointer("/toolchain/lean_program_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_verifier_record_invalid: step '{step_dir}' missing toolchain.lean_program_sha256"
            ))
        })?
        .to_string();
    let lean_toolchain = reg
        .pointer("/toolchain/lean_toolchain")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            reg.pointer("/toolchain/lean_version")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| {
            decl_receipt_opt
                .and_then(|d| d.get("lean_toolchain"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let material = match decl_receipt_opt {
        Some(d) => Some(build_material_from_receipt(d)?),
        None => None,
    };
    let corr_standing = if ft.get("correspondence_standing").and_then(Value::as_str)
        == Some(FORMAL_CORRESPONDENCE_DIRECT)
    {
        CashoutSemanticCorrespondenceStanding::Direct
    } else {
        CashoutSemanticCorrespondenceStanding::RequiresReview
    };
    Ok((
        CashoutKernel {
            module,
            declaration_name,
            lean_toolchain,
            lean_program_sha256,
            theorem: Some(CashoutTheoremEvidence {
                step_dir: step_dir.to_string(),
                result_sha256: result_sha256.to_string(),
                receipt_sha256: receipt_sha256.to_string(),
                formal_target_digest,
                formal_semantics_digest,
                formal_obligation_expression,
                outcome: outcome_kind,
            }),
            material,
        },
        outcome_kind,
        corr_standing,
    ))
}

fn verify_step_for_cashout(
    attack_root: &Path,
    attack_dir: &Path,
    step_dir: &str,
    expected_result_sha: &str,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<(String, String, VerifiedStepOutcome)> {
    let (verified, outcomes) = verify_confined_step_evidence_with_results(
        Some(attack_root),
        attack_dir,
        std::slice::from_ref(&expected_result_sha.to_string()),
        None,
        verifier_dir_opt,
    )?;
    let idx = verified
        .entries
        .iter()
        .position(|p| p.step_dir == step_dir && p.result_sha256 == expected_result_sha)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "cashout_step_unverified: step '{step_dir}' did not resolve to result digest '{expected_result_sha}'"
            ))
        })?;
    let ptr = &verified.entries[idx];
    let outcome = &outcomes[idx];
    let receipt_sha = ptr.receipt_sha256.clone().ok_or_else(|| {
        CoreError::Validation(format!(
            "cashout_receipt_missing: step '{step_dir}' lacks canonical verification receipt digest"
        ))
    })?;
    let reg = outcome.registry_record.as_ref().ok_or_else(|| {
        CoreError::Validation(format!(
            "evidence_verifier_record_missing: step '{step_dir}' lacks authenticated verifier record"
        ))
    })?;
    if reg.get("verifier_standing").and_then(Value::as_str)
        != Some(STEP_VERIFIER_STANDING_PRODUCTION)
    {
        return Err(CoreError::Validation(format!(
            "evidence_verifier_non_production: step '{step_dir}' is not production verified"
        )));
    }
    let expected_ft = reg.get("formal_target");
    let _axiom = validate_step_evidence_against_policy(
        std::slice::from_ref(outcome),
        "lean-kernel",
        "lean-kernel",
        true,
        expected_ft,
    )?;
    Ok((ptr.result_sha256.clone(), receipt_sha, outcome.clone()))
}

struct UnitProposalContext<'a> {
    attack_root: &'a Path,
    attack_dir: &'a Path,
    unit_num: u64,
    unit_sha256: &'a str,
    evidence_sha256: &'a str,
    manifest_by_path: &'a BTreeMap<&'a str, &'a str>,
    decl_by_key: &'a BTreeMap<DeclKey, Value>,
    verifier_dir_opt: Option<&'a Path>,
}

fn build_unit_cashout_entries(
    attack_root: &Path,
    attack_dir: &Path,
    unit_num: u64,
    decl_by_key: &BTreeMap<DeclKey, Value>,
    emitted_keys: &mut BTreeSet<DeclKey>,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Vec<LeanCashoutEntry>> {
    let (stamp, unit_doc) =
        verify_unit_stamp_and_read_metadata_read_only(attack_dir, unit_num, true)?;
    let Some(cashout_meta) = parse_unit_lean_cashout_metadata(&unit_doc)? else {
        // Units without `lean_cashout` preserve legacy metadata-only standing without implicit upgrade.
        return Ok(Vec::new());
    };
    if stamp.standing != UnitStampStanding::EvidenceBound {
        return Err(CoreError::Validation(format!(
            "cashout_legacy_stamp_insufficient: units/{unit_num} has lean_cashout metadata but check-unit.json is not EvidenceBound"
        )));
    }
    let manifest_by_path: BTreeMap<&str, &str> = stamp
        .evidence_manifest
        .iter()
        .map(|f| (f.path.as_str(), f.sha256.as_str()))
        .collect();
    let ctx = UnitProposalContext {
        attack_root,
        attack_dir,
        unit_num,
        unit_sha256: &stamp.unit_sha256,
        evidence_sha256: &stamp.evidence_sha256,
        manifest_by_path: &manifest_by_path,
        decl_by_key,
        verifier_dir_opt,
    };
    let mut out = Vec::with_capacity(cashout_meta.entries.len());
    for proposal in cashout_meta.entries {
        out.push(build_single_unit_proposal_entry(
            &ctx,
            proposal,
            emitted_keys,
        )?);
    }
    Ok(out)
}

fn build_single_unit_proposal_entry(
    ctx: &UnitProposalContext<'_>,
    proposal: UnitCashoutProposal,
    emitted_keys: &mut BTreeSet<DeclKey>,
) -> CoreResult<LeanCashoutEntry> {
    let attack_root = ctx.attack_root;
    let attack_dir = ctx.attack_dir;
    let unit_num = ctx.unit_num;
    let unit_sha256 = ctx.unit_sha256;
    let evidence_sha256 = ctx.evidence_sha256;
    let manifest_by_path = ctx.manifest_by_path;
    let decl_by_key = ctx.decl_by_key;
    let verifier_dir_opt = ctx.verifier_dir_opt;
    let unit_origin = CashoutOrigin::Unit {
        unit_number: unit_num,
        unit_sha256: unit_sha256.to_string(),
        evidence_sha256: evidence_sha256.to_string(),
    };
    if let Some(reason) = proposal.unformalized_reason {
        if proposal.expected_verified == Some(true) {
            return Err(CoreError::Validation(format!(
                "cashout_contradictory_proposal: units/{unit_num} marks entry unformalized_frontier with expected_verified=true"
            )));
        }
        return build_lean_cashout_entry(LeanCashoutEntry {
            cashout_id: String::new(),
            origins: vec![unit_origin],
            lineage_ids: proposal.lineage_ids,
            unit_kind: proposal.unit_kind,
            statement_summary: proposal.statement_summary,
            verification_standing: CashoutVerificationStanding::UnformalizedFrontier,
            axiom_status: None,
            semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::RequiresReview,
            correspondence_attestation_digest: None,
            kernel: None,
            compression_rationale: proposal.compression_rationale,
            upstream_readiness: proposal.upstream_readiness,
            unformalized_reason: Some(reason),
        });
    }
    let Some(step_dir) = proposal.step_dir else {
        if proposal.expected_verified == Some(true) {
            return Err(CoreError::Validation(format!(
                "cashout_verification_missing: units/{unit_num} expects verified standing without step_dir"
            )));
        }
        return build_lean_cashout_entry(LeanCashoutEntry {
            cashout_id: String::new(),
            origins: vec![unit_origin],
            lineage_ids: proposal.lineage_ids,
            unit_kind: proposal.unit_kind,
            statement_summary: proposal.statement_summary,
            verification_standing: CashoutVerificationStanding::PendingVerification,
            axiom_status: None,
            semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::RequiresReview,
            correspondence_attestation_digest: None,
            kernel: None,
            compression_rationale: proposal.compression_rationale,
            upstream_readiness: proposal.upstream_readiness,
            unformalized_reason: None,
        });
    };

    if proposal.unit_kind == CashoutUnitKind::Definition {
        let res_path = format!("deterministic/{step_dir}/result.json");
        let bound_res_sha = manifest_by_path.get(res_path.as_str()).ok_or_else(|| {
            CoreError::Validation(format!(
                "cashout_manifest_missing_step: units/{unit_num} evidence_manifest does not bind '{res_path}'"
            ))
        })?;
        let (Some(module), Some(decl)) = (
            proposal.module.as_deref(),
            proposal.declaration_name.as_deref(),
        ) else {
            if proposal.expected_verified == Some(true) {
                return Err(CoreError::Validation(format!(
                    "cashout_definition_incomplete: units/{unit_num} definition requires module and declaration_name"
                )));
            }
            return build_lean_cashout_entry(LeanCashoutEntry {
                cashout_id: String::new(),
                origins: vec![unit_origin],
                lineage_ids: proposal.lineage_ids,
                unit_kind: CashoutUnitKind::Definition,
                statement_summary: proposal.statement_summary,
                verification_standing: CashoutVerificationStanding::PendingVerification,
                axiom_status: None,
                semantic_correspondence_standing:
                    CashoutSemanticCorrespondenceStanding::RequiresReview,
                correspondence_attestation_digest: None,
                kernel: None,
                compression_rationale: proposal.compression_rationale,
                upstream_readiness: proposal.upstream_readiness,
                unformalized_reason: None,
            });
        };
        let key = (step_dir.clone(), module.to_string(), decl.to_string());
        let Some(decl_rec) = decl_by_key.get(&key) else {
            if proposal.expected_verified == Some(true) {
                return Err(CoreError::Validation(format!(
                    "cashout_declaration_receipt_missing: units/{unit_num} definition '{module}.{decl}' lacks authenticated declaration receipt"
                )));
            }
            return build_lean_cashout_entry(LeanCashoutEntry {
                cashout_id: String::new(),
                origins: vec![unit_origin],
                lineage_ids: proposal.lineage_ids,
                unit_kind: CashoutUnitKind::Definition,
                statement_summary: proposal.statement_summary,
                verification_standing: CashoutVerificationStanding::PendingVerification,
                axiom_status: None,
                semantic_correspondence_standing:
                    CashoutSemanticCorrespondenceStanding::RequiresReview,
                correspondence_attestation_digest: None,
                kernel: None,
                compression_rationale: proposal.compression_rationale,
                upstream_readiness: proposal.upstream_readiness,
                unformalized_reason: None,
            });
        };
        if decl_rec.get("decl_kind").and_then(Value::as_str) != Some("definition") {
            return Err(CoreError::Validation(format!(
                "cashout_declaration_kind_mismatch: units/{unit_num} definition references non-definition receipt '{module}.{decl}'"
            )));
        }
        let mat = build_material_from_receipt(decl_rec)?;
        let lean_toolchain = decl_rec
            .get("lean_toolchain")
            .and_then(Value::as_str)
            .map(str::to_string);
        let lean_program_sha256 = decl_rec
            .get("lean_program_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(
                    "declaration_receipt_invalid: missing lean_program_sha256".into(),
                )
            })?
            .to_string();
        emitted_keys.insert(key);
        let origins = vec![
            unit_origin,
            CashoutOrigin::Declaration {
                receipt_sha256: mat.declaration_receipt_sha256.clone(),
            },
            CashoutOrigin::Step {
                step_dir,
                result_sha256: (*bound_res_sha).to_string(),
            },
        ];
        return build_lean_cashout_entry(LeanCashoutEntry {
            cashout_id: String::new(),
            origins,
            lineage_ids: proposal.lineage_ids,
            unit_kind: CashoutUnitKind::Definition,
            statement_summary: proposal.statement_summary,
            verification_standing: CashoutVerificationStanding::LeanKernelVerified,
            axiom_status: Some(CashoutAxiomStatus::StandardOnly),
            semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::RequiresReview,
            correspondence_attestation_digest: None,
            kernel: Some(CashoutKernel {
                module: module.to_string(),
                declaration_name: decl.to_string(),
                lean_toolchain,
                lean_program_sha256,
                theorem: None,
                material: Some(mat),
            }),
            compression_rationale: proposal.compression_rationale,
            upstream_readiness: proposal.upstream_readiness,
            unformalized_reason: None,
        });
    }

    // Non-definition: resolve through validated evidence_manifest (preserving raw receipt file sha256 vs canonical inner receipt_sha256).
    let res_path = format!("deterministic/{step_dir}/result.json");
    let rec_path = format!("deterministic/{step_dir}/{STEP_VERIFICATION_RECEIPT_FILE_NAME}");
    let expected_result_sha = manifest_by_path.get(res_path.as_str()).ok_or_else(|| {
        CoreError::Validation(format!(
            "cashout_manifest_missing_step: units/{unit_num} evidence_manifest does not bind '{res_path}'"
        ))
    })?;
    let expected_raw_receipt_sha = manifest_by_path.get(rec_path.as_str()).ok_or_else(|| {
        CoreError::Validation(format!(
            "cashout_manifest_missing_receipt: units/{unit_num} evidence_manifest does not bind '{rec_path}'"
        ))
    })?;
    let canon_det_root = canonicalize_deterministic_root(attack_dir)?;
    let canon_step = canonicalize_confined_step_dir(&canon_det_root, &step_dir)?;
    let live_raw_receipt_bytes = read_confined_regular_file(
        &canon_step,
        &canon_step.join(STEP_VERIFICATION_RECEIPT_FILE_NAME),
        STEP_VERIFICATION_RECEIPT_FILE_NAME,
    )?;
    if compute_sha256_hex(&live_raw_receipt_bytes) != *expected_raw_receipt_sha {
        return Err(CoreError::Validation(format!(
            "cashout_receipt_file_drift: units/{unit_num} raw '{rec_path}' digest changed"
        )));
    }
    let (result_sha256, canonical_inner_receipt_sha, outcome) = verify_step_for_cashout(
        attack_root,
        attack_dir,
        &step_dir,
        expected_result_sha,
        verifier_dir_opt,
    )?;
    let ft = outcome
        .registry_record
        .as_ref()
        .and_then(|r| r.get("formal_target"))
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "evidence_formal_target_missing: step '{step_dir}' missing formal_target"
            ))
        })?;
    let ft_mod = ft.get("module").and_then(Value::as_str).unwrap_or("");
    let ft_decl = ft.get("declaration").and_then(Value::as_str).unwrap_or("");
    if let Some(ref req_mod) = proposal.module
        && req_mod != ft_mod
    {
        return Err(CoreError::Validation(format!(
            "cashout_module_mismatch: units/{unit_num} declares module '{req_mod}' but authenticated step '{step_dir}' verified '{ft_mod}'"
        )));
    }
    if let Some(ref req_decl) = proposal.declaration_name
        && req_decl != ft_decl
    {
        return Err(CoreError::Validation(format!(
            "cashout_declaration_mismatch: units/{unit_num} declares '{req_decl}' but authenticated step '{step_dir}' verified '{ft_decl}'"
        )));
    }
    let decl_key = (step_dir.clone(), ft_mod.to_string(), ft_decl.to_string());
    let decl_opt = outcome.registry_record.as_ref().and_then(|step_reg| {
        decl_by_key.get(&decl_key).filter(|d| {
            matches_theorem_declaration_receipt(d, step_reg, &canonical_inner_receipt_sha)
        })
    });
    let (kernel, _outcome_kind, corr_standing) = build_theorem_kernel_from_outcome(
        &step_dir,
        &result_sha256,
        &canonical_inner_receipt_sha,
        &outcome,
        decl_opt,
    )?;
    emitted_keys.insert(decl_key);
    let mut origins = vec![
        unit_origin,
        CashoutOrigin::Step {
            step_dir,
            result_sha256,
        },
    ];
    if let Some(ref mat) = kernel.material {
        origins.push(CashoutOrigin::Declaration {
            receipt_sha256: mat.declaration_receipt_sha256.clone(),
        });
    }
    build_lean_cashout_entry(LeanCashoutEntry {
        cashout_id: String::new(),
        origins,
        lineage_ids: proposal.lineage_ids,
        unit_kind: proposal.unit_kind,
        statement_summary: proposal.statement_summary,
        verification_standing: CashoutVerificationStanding::LeanKernelVerified,
        axiom_status: Some(CashoutAxiomStatus::StandardOnly),
        semantic_correspondence_standing: corr_standing,
        correspondence_attestation_digest: None,
        kernel: Some(kernel),
        compression_rationale: proposal.compression_rationale,
        upstream_readiness: proposal.upstream_readiness,
        unformalized_reason: None,
    })
}

pub fn export_math_cashout_bundle(attack_root: &Path, slug: &str) -> CoreResult<LeanCashoutBundle> {
    export_math_cashout_bundle_in_verifier_dir(attack_root, slug, None)
}

pub fn export_math_cashout_bundle_in_verifier_dir(
    attack_root: &Path,
    slug: &str,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<LeanCashoutBundle> {
    validate_slug(slug)?;
    let attack_dir = attack_root.join(slug);
    if !is_regular_dir(&attack_dir) {
        return Err(CoreError::Usage(format!(
            "attack directory does not exist: {}",
            attack_dir.display()
        )));
    }
    let attack_root_digest = compute_attack_root_digest(attack_root)?;
    let decl_records =
        load_authenticated_declaration_receipts_for_attack(attack_root, slug, verifier_dir_opt)?;
    let mut decl_by_key: BTreeMap<DeclKey, Value> = BTreeMap::new();
    for rec in decl_records {
        let step = rec.get("step").and_then(Value::as_str).unwrap_or("");
        let module = rec.get("module").and_then(Value::as_str).unwrap_or("");
        let decl = rec
            .get("declaration_name")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !step.is_empty() && !module.is_empty() && !decl.is_empty() {
            decl_by_key.insert(
                (step.to_string(), module.to_string(), decl.to_string()),
                rec,
            );
        }
    }

    let mut entries = Vec::new();
    let mut emitted_keys: BTreeSet<DeclKey> = BTreeSet::new();

    // 1. Unit-derived entries.
    let units_dir = attack_dir.join("units");
    if let Ok(meta) = fs::symlink_metadata(&units_dir)
        && !meta.file_type().is_symlink()
        && meta.is_dir()
    {
        let mut unit_nums = Vec::new();
        for entry in fs::read_dir(&units_dir).map_err(|e| CoreError::format_io(&units_dir, e))? {
            let entry = entry.map_err(|e| CoreError::format_io(&units_dir, e))?;
            if let Some(n) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&n| n >= 1)
            {
                unit_nums.push(n);
            }
        }
        unit_nums.sort();
        for unit_num in unit_nums {
            entries.extend(build_unit_cashout_entries(
                attack_root,
                &attack_dir,
                unit_num,
                &decl_by_key,
                &mut emitted_keys,
                verifier_dir_opt,
            )?);
        }
    }

    // 2. Standalone authenticated Lean steps outside units/.
    let det_dir = attack_dir.join("deterministic");
    match fs::symlink_metadata(&det_dir) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {
            let canon_det_root = canonicalize_deterministic_root(&attack_dir)?;
            let mut step_names = Vec::new();
            for entry in fs::read_dir(&canon_det_root)
                .map_err(|e| CoreError::format_io(&canon_det_root, e))?
            {
                let entry = entry.map_err(|e| CoreError::format_io(&canon_det_root, e))?;
                let ft = entry
                    .file_type()
                    .map_err(|e| CoreError::format_io(&entry.path(), e))?;
                if ft.is_dir()
                    && !ft.is_symlink()
                    && let Some(name) = entry.file_name().to_str()
                {
                    step_names.push(name.to_string());
                }
            }
            step_names.sort();
            for step_name in step_names {
                let canon_step = canonicalize_confined_step_dir(&canon_det_root, &step_name)?;
                let receipt_file = canon_step.join(STEP_VERIFICATION_RECEIPT_FILE_NAME);
                if fs::symlink_metadata(&receipt_file).is_err() {
                    continue;
                }
                let result_bytes = read_confined_regular_file(
                    &canon_step,
                    &canon_step.join("result.json"),
                    "result.json",
                )?;
                let result_text = String::from_utf8(result_bytes).map_err(|e| {
                    CoreError::Validation(format!(
                        "evidence_invalid_json: step '{step_name}' result.json invalid UTF-8: {e}"
                    ))
                })?;
                let result_val = parse_strict_json(&result_text, DEFAULT_JSON_MAX_DEPTH)?;
                if result_val.get("kind").and_then(Value::as_str) != Some("lean")
                    || result_val.get("status").and_then(Value::as_str) != Some("pass")
                    || result_val.get("verifier_standing").and_then(Value::as_str)
                        != Some(STEP_VERIFIER_STANDING_PRODUCTION)
                {
                    continue;
                }
                let result_sha = compute_sha256_hex(result_text.as_bytes());
                let (verified_res_sha, canonical_inner_receipt_sha, outcome) =
                    verify_step_for_cashout(
                        attack_root,
                        &attack_dir,
                        &step_name,
                        &result_sha,
                        verifier_dir_opt,
                    )?;
                let ft = outcome
                    .registry_record
                    .as_ref()
                    .and_then(|r| r.get("formal_target"))
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "evidence_formal_target_missing: step '{step_name}' missing formal_target"
                        ))
                    })?;
                let ft_mod = ft.get("module").and_then(Value::as_str).unwrap_or("");
                let ft_decl = ft.get("declaration").and_then(Value::as_str).unwrap_or("");
                let key = (step_name.clone(), ft_mod.to_string(), ft_decl.to_string());
                if emitted_keys.contains(&key) {
                    continue;
                }
                let decl_opt = outcome.registry_record.as_ref().and_then(|step_reg| {
                    decl_by_key.get(&key).filter(|d| {
                        matches_theorem_declaration_receipt(
                            d,
                            step_reg,
                            &canonical_inner_receipt_sha,
                        )
                    })
                });
                let (kernel, outcome_kind, corr_standing) = build_theorem_kernel_from_outcome(
                    &step_name,
                    &verified_res_sha,
                    &canonical_inner_receipt_sha,
                    &outcome,
                    decl_opt,
                )?;
                let summary = ft
                    .get("claim_statement")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{ft_mod}.{ft_decl}"));
                let mut origins = vec![CashoutOrigin::Step {
                    step_dir: step_name,
                    result_sha256: verified_res_sha,
                }];
                if let Some(ref mat) = kernel.material {
                    origins.push(CashoutOrigin::Declaration {
                        receipt_sha256: mat.declaration_receipt_sha256.clone(),
                    });
                }
                emitted_keys.insert(key);
                entries.push(build_lean_cashout_entry(LeanCashoutEntry {
                    cashout_id: String::new(),
                    origins,
                    lineage_ids: Vec::new(),
                    unit_kind: map_unit_kind_from_outcome(outcome_kind),
                    statement_summary: summary,
                    verification_standing: CashoutVerificationStanding::LeanKernelVerified,
                    axiom_status: Some(CashoutAxiomStatus::StandardOnly),
                    semantic_correspondence_standing: corr_standing,
                    correspondence_attestation_digest: None,
                    kernel: Some(kernel),
                    compression_rationale: None,
                    upstream_readiness: None,
                    unformalized_reason: None,
                })?);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        _ => {
            return Err(CoreError::Validation(
                "invalid_evidence_path: deterministic directory is not a regular directory".into(),
            ));
        }
    }

    // 3. Standalone authenticated declaration receipts not already attached above.
    for (key, rec) in &decl_by_key {
        if emitted_keys.contains(key) {
            continue;
        }
        let (step_name, module, decl) = key;
        let decl_kind = rec.get("decl_kind").and_then(Value::as_str).unwrap_or("");
        let mat = build_material_from_receipt(rec)?;
        if decl_kind == "definition" {
            let lean_toolchain = rec
                .get("lean_toolchain")
                .and_then(Value::as_str)
                .map(str::to_string);
            let lean_program_sha256 = rec
                .get("lean_program_sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Validation(
                        "declaration_receipt_invalid: missing lean_program_sha256".into(),
                    )
                })?
                .to_string();
            entries.push(build_lean_cashout_entry(LeanCashoutEntry {
                cashout_id: String::new(),
                origins: vec![CashoutOrigin::Declaration {
                    receipt_sha256: mat.declaration_receipt_sha256.clone(),
                }],
                lineage_ids: Vec::new(),
                unit_kind: CashoutUnitKind::Definition,
                statement_summary: format!("Definition {module}.{decl}"),
                verification_standing: CashoutVerificationStanding::LeanKernelVerified,
                axiom_status: Some(CashoutAxiomStatus::StandardOnly),
                semantic_correspondence_standing:
                    CashoutSemanticCorrespondenceStanding::RequiresReview,
                correspondence_attestation_digest: None,
                kernel: Some(CashoutKernel {
                    module: module.clone(),
                    declaration_name: decl.clone(),
                    lean_toolchain,
                    lean_program_sha256,
                    theorem: None,
                    material: Some(mat),
                }),
                compression_rationale: None,
                upstream_readiness: None,
                unformalized_reason: None,
            })?);
        } else {
            // Theorem declaration receipt without a linked theorem step receipt stays pending_verification.
            entries.push(build_lean_cashout_entry(LeanCashoutEntry {
                cashout_id: String::new(),
                origins: vec![CashoutOrigin::Declaration {
                    receipt_sha256: mat.declaration_receipt_sha256,
                }],
                lineage_ids: Vec::new(),
                unit_kind: CashoutUnitKind::Theorem,
                statement_summary: format!("Theorem {module}.{decl} (step {step_name})"),
                verification_standing: CashoutVerificationStanding::PendingVerification,
                axiom_status: None,
                semantic_correspondence_standing:
                    CashoutSemanticCorrespondenceStanding::RequiresReview,
                correspondence_attestation_digest: None,
                kernel: None,
                compression_rationale: None,
                upstream_readiness: None,
                unformalized_reason: None,
            })?);
        }
    }

    finalize_lean_cashout_bundle(
        LeanCashoutSource::MathSolver {
            slug: slug.to_string(),
            attack_root_digest,
        },
        entries,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const SHA_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn sample_step_reg() -> Value {
        json!({
            "formal_target": {
                "module": "Main",
                "declaration": "thm"
            },
            "lean_source_digests": {
                "Main.lean": SHA_A
            },
            "toolchain": {
                "lean_program_sha256": SHA_B,
                "lean_toolchain": "leanprover/lean4:v4.37.1"
            }
        })
    }

    fn sample_null_linked_decl() -> Value {
        json!({
            "decl_kind": "theorem",
            "module": "Main",
            "declaration_name": "thm",
            "theorem_receipt_sha256": null,
            "lean_file": { "path": "Main.lean", "sha256": SHA_A },
            "lean_program_sha256": SHA_B,
            "lean_toolchain": "leanprover/lean4:v4.37.1"
        })
    }

    #[test]
    fn matches_null_linked_theorem_receipt_strictly_by_metadata() {
        let reg = sample_step_reg();
        let ok_decl = sample_null_linked_decl();
        assert!(matches_theorem_declaration_receipt(&ok_decl, &reg, SHA_C));

        let mut bad_source = ok_decl.clone();
        bad_source["lean_file"]["sha256"] = json!(SHA_C);
        assert!(!matches_theorem_declaration_receipt(
            &bad_source,
            &reg,
            SHA_C
        ));

        let mut bad_prog = ok_decl.clone();
        bad_prog["lean_program_sha256"] = json!(SHA_C);
        assert!(!matches_theorem_declaration_receipt(&bad_prog, &reg, SHA_C));

        let mut bad_tc = ok_decl.clone();
        bad_tc["lean_toolchain"] = json!("leanprover/lean4:v4.36.0");
        assert!(!matches_theorem_declaration_receipt(&bad_tc, &reg, SHA_C));

        let mut wrong_link = ok_decl;
        wrong_link["theorem_receipt_sha256"] = json!(SHA_A);
        assert!(!matches_theorem_declaration_receipt(
            &wrong_link,
            &reg,
            SHA_C
        ));
    }
}
