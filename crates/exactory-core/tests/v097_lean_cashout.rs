use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::lean_cashout::{
    CashoutAxiomStatus, CashoutDeclarationMaterial, CashoutKernel, CashoutLeanFile, CashoutOrigin,
    CashoutSemanticCorrespondenceStanding, CashoutTheoremEvidence, CashoutTheoremOutcome,
    CashoutUnitKind, CashoutUpstreamReadiness, CashoutVerificationStanding,
    LEAN_CASHOUT_BUNDLE_SCHEMA_VERSION, LeanCashoutEntry, LeanCashoutSource,
    build_lean_cashout_entry, compute_attack_root_digest, compute_entry_cashout_id,
    compute_event_history_digest, encode_lean_cashout_bundle_canonical,
    finalize_lean_cashout_bundle, parse_lean_cashout_bundle_str,
};
use exactory_core::math_search::cashout_export::export_math_cashout_bundle_in_verifier_dir;
use exactory_core::math_search::lean_declaration::verify_lean_declaration_in_verifier_dir;
use exactory_core::math_search::unit_evidence::{
    UnitStampStanding, format_check_unit_stamp_value, validate_and_hash_unit_evidence,
    verify_unit_stamp_and_read_metadata_read_only, verify_unit_stamp_read_only,
};
use exactory_core::math_search::{
    LEAN_FORMAL_TARGET_FILE_NAME, StepVerifyKind, init_attack, verify_attack_step_in_verifier_dir,
};
use exactory_core::problem::{init_problem_workspace, record_problem_statement};
use exactory_core::problem_lean_cashout::{
    export_problem_cashout_bundle_in_verifier_dir, record_problem_lean_cashout,
    record_problem_lean_first_audit,
};
use exactory_core::problem_v8::PROBLEM_REVIEW_PROTOCOL_V8;
use exactory_core::store::{ResearchStore, encode_canonical_json};
use serde_json::{Value, json};
use tempfile::tempdir;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const HEX_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEX_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HEX_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const HEX_D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const HEX_E: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const HEX_F: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
const HEX_1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const HEX_2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const COMMIT_40: &str = "0123456789abcdef0123456789abcdef01234567";

fn make_private_dir(path: &Path) -> TestResult {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn write_problem_init(ws: &Path) -> TestResult<(String, u64)> {
    let init = init_problem_workspace(
        ws,
        json!({
            "slug": "v097-test-ws",
            "area": "math.NT",
            "field": "Lean-first cashout and arithmetic identities",
            "authors": ["author-1"],
            "review_protocol": PROBLEM_REVIEW_PROTOCOL_V8
        }),
        0,
        "init-1",
    )?;
    let rev = init["revision"].as_u64().ok_or("missing init revision")?;
    let lin = exactory_core::problem_v8::record_problem_lineage(
        ws,
        json!({
            "id": "lin-1",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [],
            "transition_kind": "initial",
            "self_generated_ancestry": true
        }),
        rev,
        "lin-1",
    )?;
    let rev = lin["revision"].as_u64().ok_or("missing lineage revision")?;
    let stmt = record_problem_statement(
        ws,
        json!({
            "id": "stmt-1",
            "title": "Sample statement",
            "area": "math.NT",
            "statement": "For every natural number n >= 0, prove that n + 0 = n holds across the entire inductive domain.",
            "resolution_criteria": "Provide a complete proof establishing n + 0 = n for every natural number n >= 0.",
            "neighbours": [],
            "lineage_id": "lin-1"
        }),
        rev,
        "stmt-1",
    )?;
    let rev = stmt["revision"].as_u64().ok_or("missing stmt revision")?;
    let digest = stmt["result"]["statement_digest"]
        .as_str()
        .ok_or("missing statement_digest")?
        .to_string();
    Ok((digest, rev))
}

#[test]
fn unicode_math_golden_fixture_and_all_six_origins() -> TestResult {
    let def_entry = build_lean_cashout_entry(LeanCashoutEntry {
        cashout_id: String::new(),
        origins: vec![CashoutOrigin::Declaration {
            receipt_sha256: HEX_C.into(),
        }],
        lineage_ids: vec!["lin-alpha".into()],
        unit_kind: CashoutUnitKind::Definition,
        statement_summary: "∀ x ∈ ℝ, α ≤ β\nNote: \"quote\"".into(),
        verification_standing: CashoutVerificationStanding::LeanKernelVerified,
        axiom_status: Some(CashoutAxiomStatus::StandardOnly),
        semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::ReviewAttested,
        correspondence_attestation_digest: Some(HEX_D.into()),
        kernel: Some(CashoutKernel {
            module: "Sample.Defs".into(),
            declaration_name: "Sample.alphaBound".into(),
            lean_toolchain: Some("leanprover/lean4:v4.37.1".into()),
            lean_program_sha256: HEX_E.into(),
            theorem: None,
            material: Some(CashoutDeclarationMaterial {
                declaration_receipt_sha256: HEX_C.into(),
                lean_file: CashoutLeanFile {
                    path: "Sample/Defs.lean".into(),
                    sha256: HEX_F.into(),
                },
                type_digest: HEX_1.into(),
                value_digest: HEX_2.into(),
                dependency_closure_digest: HEX_A.into(),
                environment_digest: HEX_B.into(),
                mathlib_commit: Some(COMMIT_40.into()),
                mathlib_imports: vec!["Mathlib.Data.Real.Basic".into()],
                dependency_declarations: vec!["LE.le".into()],
            }),
        }),
        compression_rationale: Some("Reusable bound predicate.".into()),
        upstream_readiness: Some(CashoutUpstreamReadiness::MathlibCandidate),
        unformalized_reason: None,
    })?;

    let red_entry = build_lean_cashout_entry(LeanCashoutEntry {
        cashout_id: String::new(),
        origins: vec![
            CashoutOrigin::Unit {
                unit_number: 1,
                unit_sha256: HEX_A.into(),
                evidence_sha256: HEX_B.into(),
            },
            CashoutOrigin::Step {
                step_dir: "step-1".into(),
                result_sha256: HEX_C.into(),
            },
        ],
        lineage_ids: vec!["lin-alpha".into()],
        unit_kind: CashoutUnitKind::Reduction,
        statement_summary: "P → Q via \"direct\" reduction".into(),
        verification_standing: CashoutVerificationStanding::LeanKernelVerified,
        axiom_status: Some(CashoutAxiomStatus::StandardOnly),
        semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::Direct,
        correspondence_attestation_digest: None,
        kernel: Some(CashoutKernel {
            module: "Main".into(),
            declaration_name: "reduce_p_to_q".into(),
            lean_toolchain: None,
            lean_program_sha256: HEX_E.into(),
            theorem: Some(CashoutTheoremEvidence {
                step_dir: "step-1".into(),
                result_sha256: HEX_C.into(),
                receipt_sha256: HEX_D.into(),
                formal_target_digest: HEX_1.into(),
                formal_semantics_digest: HEX_2.into(),
                formal_obligation_expression: "∀ n : Nat, n = n → n = n".into(),
                outcome: CashoutTheoremOutcome::Reduction,
            }),
            material: None,
        }),
        compression_rationale: None,
        upstream_readiness: Some(CashoutUpstreamReadiness::LibraryLocal),
        unformalized_reason: None,
    })?;

    let obs_entry = build_lean_cashout_entry(LeanCashoutEntry {
        cashout_id: String::new(),
        origins: vec![
            CashoutOrigin::ProblemLeanCashout {
                record_id: "pc-1".into(),
                record_digest: HEX_A.into(),
            },
            CashoutOrigin::NativeAcceptance {
                attempt_digest: HEX_B.into(),
                acceptance_id: "acc-1".into(),
            },
            CashoutOrigin::AuxiliaryClaim {
                value_id: "val-1".into(),
                value_digest: HEX_C.into(),
                claim_id: "clm-1".into(),
            },
        ],
        lineage_ids: vec![],
        unit_kind: CashoutUnitKind::ScopedObstruction,
        statement_summary: "Method M fails on class C.".into(),
        verification_standing: CashoutVerificationStanding::UnformalizedFrontier,
        axiom_status: None,
        semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::RequiresReview,
        correspondence_attestation_digest: None,
        kernel: None,
        compression_rationale: None,
        upstream_readiness: None,
        unformalized_reason: Some("Pending encoding of method family M.".into()),
    })?;

    let bundle = finalize_lean_cashout_bundle(
        LeanCashoutSource::MathSolver {
            slug: "unicode-golden".into(),
            attack_root_digest: HEX_1.into(),
        },
        vec![def_entry.clone(), red_entry, obs_entry],
    )?;
    let encoded = encode_lean_cashout_bundle_canonical(&bundle)?;
    assert!(encoded.contains("∀ x ∈ ℝ, α ≤ β\\nNote: \\\"quote\\\""));
    assert!(!encoded.contains("\\u2200"));
    assert!(encoded.contains("\"unformalized_reason\":null"));
    assert_eq!(bundle.schema_version, LEAN_CASHOUT_BUNDLE_SCHEMA_VERSION);
    let reparsed = parse_lean_cashout_bundle_str(&encoded)?;
    assert_eq!(reparsed, bundle);
    let recomputed_id = compute_entry_cashout_id(&def_entry)?;
    assert_eq!(recomputed_id, def_entry.cashout_id);
    assert_eq!(recomputed_id.len(), 64);

    // Empty bundle is valid.
    let empty = finalize_lean_cashout_bundle(
        LeanCashoutSource::MathConjecturer {
            workspace_slug: "empty-ws".into(),
            source_revision: 0,
            event_history_digest: compute_event_history_digest(&[])?,
        },
        vec![],
    )?;
    let empty_json = encode_lean_cashout_bundle_canonical(&empty)?;
    assert_eq!(parse_lean_cashout_bundle_str(&empty_json)?, empty);
    Ok(())
}

#[test]
fn strict_parser_rejects_bad_wire_shapes_and_invariants() -> TestResult {
    let valid_entry = build_lean_cashout_entry(LeanCashoutEntry {
        cashout_id: String::new(),
        origins: vec![CashoutOrigin::Step {
            step_dir: "step-1".into(),
            result_sha256: HEX_A.into(),
        }],
        lineage_ids: vec![],
        unit_kind: CashoutUnitKind::Lemma,
        statement_summary: "Pending lemma.".into(),
        verification_standing: CashoutVerificationStanding::PendingVerification,
        axiom_status: None,
        semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::RequiresReview,
        correspondence_attestation_digest: None,
        kernel: None,
        compression_rationale: None,
        upstream_readiness: None,
        unformalized_reason: None,
    })?;
    let valid_bundle = finalize_lean_cashout_bundle(
        LeanCashoutSource::MathSolver {
            slug: "strict".into(),
            attack_root_digest: HEX_A.into(),
        },
        vec![valid_entry],
    )?;
    let valid_str = encode_lean_cashout_bundle_canonical(&valid_bundle)?;

    // Duplicate JSON key rejected.
    let dup = valid_str.replacen('{', "{\"schema_version\":\"x\",", 1);
    assert!(parse_lean_cashout_bundle_str(&dup).is_err());

    // Unknown top-level field rejected.
    let mut with_extra: Value = serde_json::from_str(&valid_str)?;
    if let Some(obj) = with_extra.as_object_mut() {
        obj.insert("extra".into(), json!(true));
    }
    assert!(parse_lean_cashout_bundle_str(&serde_json::to_string(&with_extra)?).is_err());

    // Missing nullable key rejected.
    let mut missing_nullable: Value = serde_json::from_str(&valid_str)?;
    if let Some(entry) = missing_nullable["entries"][0].as_object_mut() {
        entry.remove("unformalized_reason");
    }
    assert!(parse_lean_cashout_bundle_str(&serde_json::to_string(&missing_nullable)?).is_err());

    // Float in source_revision rejected.
    let float_bundle = json!({
        "schema_version": LEAN_CASHOUT_BUNDLE_SCHEMA_VERSION,
        "source": {
            "source_tool": "math_conjecturer",
            "workspace_slug": "ws",
            "source_revision": 1.0,
            "event_history_digest": HEX_A
        },
        "entries": []
    });
    assert!(parse_lean_cashout_bundle_str(&serde_json::to_string(&float_bundle)?).is_err());

    // Boolean as integer rejected.
    let bool_bundle = json!({
        "schema_version": LEAN_CASHOUT_BUNDLE_SCHEMA_VERSION,
        "source": {
            "source_tool": "math_conjecturer",
            "workspace_slug": "ws",
            "source_revision": true,
            "event_history_digest": HEX_A
        },
        "entries": []
    });
    assert!(parse_lean_cashout_bundle_str(&serde_json::to_string(&bool_bundle)?).is_err());

    // Forged cashout_id rejected.
    let mut forged: Value = serde_json::from_str(&valid_str)?;
    forged["entries"][0]["cashout_id"] = json!(HEX_F);
    assert!(parse_lean_cashout_bundle_str(&serde_json::to_string(&forged)?).is_err());

    // Invalid cross-field invariant: pending with unformalized_reason set.
    let mut bad_pending = valid_bundle.entries[0].clone();
    bad_pending.unformalized_reason = Some("reason".into());
    assert!(build_lean_cashout_entry(bad_pending).is_err());

    // Invalid unit_number == 0.
    let mut bad_unit = valid_bundle.entries[0].clone();
    bad_unit.origins = vec![CashoutOrigin::Unit {
        unit_number: 0,
        unit_sha256: HEX_A.into(),
        evidence_sha256: HEX_B.into(),
    }];
    assert!(build_lean_cashout_entry(bad_unit).is_err());

    // Mathlib import without mathlib_commit rejected.
    let mut bad_mathlib = LeanCashoutEntry {
        cashout_id: String::new(),
        origins: vec![CashoutOrigin::Declaration {
            receipt_sha256: HEX_C.into(),
        }],
        lineage_ids: vec![],
        unit_kind: CashoutUnitKind::Definition,
        statement_summary: "Uses mathlib.".into(),
        verification_standing: CashoutVerificationStanding::LeanKernelVerified,
        axiom_status: Some(CashoutAxiomStatus::StandardOnly),
        semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::RequiresReview,
        correspondence_attestation_digest: None,
        kernel: Some(CashoutKernel {
            module: "Main".into(),
            declaration_name: "myDef".into(),
            lean_toolchain: Some("leanprover/lean4:v4.37.1".into()),
            lean_program_sha256: HEX_E.into(),
            theorem: None,
            material: Some(CashoutDeclarationMaterial {
                declaration_receipt_sha256: HEX_C.into(),
                lean_file: CashoutLeanFile {
                    path: "Main.lean".into(),
                    sha256: HEX_F.into(),
                },
                type_digest: HEX_1.into(),
                value_digest: HEX_2.into(),
                dependency_closure_digest: HEX_A.into(),
                environment_digest: HEX_B.into(),
                mathlib_commit: None,
                mathlib_imports: vec!["Mathlib.Data.Nat.Basic".into()],
                dependency_declarations: vec![],
            }),
        }),
        compression_rationale: None,
        upstream_readiness: None,
        unformalized_reason: None,
    };
    assert!(build_lean_cashout_entry(bad_mathlib.clone()).is_err());
    if let Some(ref mut k) = bad_mathlib.kernel {
        k.lean_toolchain = None;
        if let Some(ref mut m) = k.material {
            m.mathlib_commit = Some(COMMIT_40.into());
        }
    }
    // Material without lean_toolchain rejected.
    assert!(build_lean_cashout_entry(bad_mathlib).is_err());
    Ok(())
}

#[test]
fn unit_evidence_rejects_author_authority_fields_and_preserves_legacy() -> TestResult {
    let td = tempdir()?;
    let attack_root = td.path().join("attack");
    init_attack(&attack_root, "root", None)?;
    let attack_dir = attack_root.join("root");
    fs::create_dir_all(attack_dir.join("units/1"))?;
    fs::write(attack_dir.join("units/INVENTORY.md"), "Unit 1\n")?;
    fs::write(attack_dir.join("units/1/proof.md"), "proof bytes\n")?;
    let journal = vec![json!({"move": 1, "costs_paid": []})];
    fs::write(
        attack_dir.join("journal.jsonl"),
        format!("{}\n", serde_json::to_string(&journal[0])?),
    )?;

    // Author-supplied verification_standing / axiom_status / kernel / deps / receipt rejected.
    for (bad_key, bad_val) in [
        ("verification_standing", json!("lean_kernel_verified")),
        ("axiom_status", json!("standard_only")),
        ("semantic_correspondence_standing", json!("direct")),
        ("correspondence_attestation_digest", json!(HEX_A)),
        ("kernel", json!({})),
        ("dependency_declarations", json!([])),
        ("dependency_closure_digest", json!(HEX_A)),
        ("mathlib_imports", json!([])),
        ("receipt_sha256", json!(HEX_A)),
        ("lean_first_audit_digest", json!(HEX_A)),
    ] {
        let mut entry = json!({
            "unit_kind": "lemma",
            "statement_summary": "Attempted forgery"
        });
        entry[bad_key] = bad_val;
        let doc = json!({
            "statement": "Claim.",
            "form": "quantitative-improvement",
            "novelty": "Novel.",
            "moves": [1],
            "costs": [],
            "evidence": ["units/1/proof.md"],
            "lean_cashout": { "entries": [entry] }
        });
        let raw = serde_json::to_vec(&doc)?;
        assert!(
            validate_and_hash_unit_evidence(&attack_dir, 1, &raw, &doc, &journal).is_err(),
            "must reject author-supplied field '{bad_key}'"
        );
    }

    // Legacy metadata-only stamp preserved without upgrade.
    let legacy_doc = json!({
        "statement": "Legacy claim.",
        "form": "quantitative-improvement",
        "novelty": "Legacy novelty.",
        "moves": [1],
        "costs": [],
        "evidence": []
    });
    let legacy_raw = serde_json::to_vec(&legacy_doc)?;
    fs::write(attack_dir.join("units/1/unit.json"), &legacy_raw)?;
    let legacy_stamp = json!({ "unit_sha256": compute_sha256_hex(&legacy_raw) });
    let legacy_stamp_bytes = encode_canonical_json(&legacy_stamp)?.into_bytes();
    fs::write(
        attack_dir.join("units/1/check-unit.json"),
        &legacy_stamp_bytes,
    )?;
    let (stamp, meta) = verify_unit_stamp_and_read_metadata_read_only(&attack_dir, 1, true)?;
    assert_eq!(stamp.standing, UnitStampStanding::LegacyMetadataOnly);
    assert_eq!(meta["statement"], "Legacy claim.");
    assert_eq!(
        fs::read(attack_dir.join("units/1/check-unit.json"))?,
        legacy_stamp_bytes
    );
    assert_eq!(
        verify_unit_stamp_read_only(&attack_dir, 1, false)?.standing,
        UnitStampStanding::LegacyMetadataOnly
    );
    // Exporter preserves legacy unit without upgrade or crash, emitting empty entries.
    let verifier_dir = td.path().join("verifier");
    let bundle =
        export_math_cashout_bundle_in_verifier_dir(&attack_root, "root", Some(&verifier_dir))?;
    assert!(bundle.entries.is_empty());
    assert!(!verifier_dir.exists());
    assert_eq!(
        fs::read(attack_dir.join("units/1/check-unit.json"))?,
        legacy_stamp_bytes
    );
    Ok(())
}

#[test]
fn reserved_verified_declarations_rejected_in_unit_evidence() -> TestResult {
    let td = tempdir()?;
    let attack_root = td.path().join("attack");
    init_attack(&attack_root, "root", None)?;
    let attack_dir = attack_root.join("root");
    fs::create_dir_all(attack_dir.join("units/1"))?;
    fs::create_dir_all(attack_dir.join("verified-declarations"))?;
    fs::write(attack_dir.join("units/INVENTORY.md"), "Unit 1\n")?;
    fs::write(attack_dir.join("verified-declarations/fake.json"), "{}")?;
    let journal = vec![json!({"move": 1, "costs_paid": []})];
    let doc = json!({
        "statement": "Claim.",
        "form": "quantitative-improvement",
        "novelty": "Novel.",
        "moves": [1],
        "costs": [],
        "evidence": ["verified-declarations/fake.json"]
    });
    let raw = serde_json::to_vec(&doc)?;
    assert!(validate_and_hash_unit_evidence(&attack_dir, 1, &raw, &doc, &journal).is_err());
    Ok(())
}

#[tokio::test]
async fn real_lean_declaration_ownership_kinds_and_cashout_export() -> TestResult {
    let td = tempdir()?;
    let attack_root = td.path().join("attack");
    let verifier_dir = td.path().join("verifier");
    make_private_dir(&verifier_dir)?;
    init_attack(&attack_root, "main", None)?;
    let attack_dir = attack_root.join("main");
    let step_dir = attack_dir.join("deterministic/step-1");
    fs::create_dir_all(&step_dir)?;
    fs::write(
        step_dir.join("lakefile.toml"),
        "name = \"decl_test\"\ndefaultTargets = [\"Main\"]\n\n[[lean_lib]]\nname = \"Main\"\n\n[[lean_lib]]\nname = \"Helper\"\n",
    )?;
    fs::write(
        step_dir.join("Helper.lean"),
        "def helperBase (n : Nat) : Nat := n + 1\ntheorem importedThm : ∀ n : Nat, helperBase n = n + 1 := fun _ => rfl\n",
    )?;
    fs::write(
        step_dir.join("Main.lean"),
        "import Helper\ndef localSafeDef (n : Nat) : Nat := helperBase n\nunsafe def localUnsafeDef : Nat := 0\npartial def localPartialDef (n : Nat) : Nat := localPartialDef n\ninductive LocalInd where | mk\nopaque localOpaque : Nat := 1\naxiom localCustomAx : True\ntheorem localThm : ∀ n : Nat, localSafeDef n = n + 1 := fun _ => rfl\ntheorem localBadAx : True := localCustomAx\n",
    )?;
    fs::write(
        step_dir.join("axioms-check.lean"),
        "import Main\n#print axioms localThm\n",
    )?;
    let ft = json!({
        "module": "Main",
        "declaration": "localThm",
        "proposition": "∀ n : Nat, localSafeDef n = n + 1",
        "claim_statement": "For every natural n, localSafeDef n = n + 1.",
        "assumption_ids": []
    });
    fs::write(
        step_dir.join(LEAN_FORMAL_TARGET_FILE_NAME),
        serde_json::to_vec(&ft)?,
    )?;

    // 1. Verify step theorem through production verifier.
    let step_res = verify_attack_step_in_verifier_dir(
        &attack_root,
        "main",
        "step-1",
        StepVerifyKind::Lean,
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(step_res["status"], "pass", "step_res={step_res}");
    let step_receipt_sha = step_res["receipt_sha256"]
        .as_str()
        .ok_or("missing receipt_sha256")?
        .to_string();
    let result_before = fs::read(step_dir.join("result.json"))?;
    let receipt_before = fs::read(step_dir.join("verification-receipt.json"))?;
    let entries_before: Vec<_> = fs::read_dir(&step_dir)?
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();

    // 2. Imported theorem claimed as owned by Main must be refused.
    let imp_err = verify_lean_declaration_in_verifier_dir(
        &attack_root,
        "main",
        "step-1",
        "Main",
        "importedThm",
        Some(&verifier_dir),
    )
    .await;
    assert!(
        imp_err.is_err(),
        "expected ownership refusal for importedThm"
    );

    // 3. Unsupported declaration forms and custom axioms rejected cleanly.
    for bad_decl in [
        "localUnsafeDef",
        "localPartialDef",
        "LocalInd",
        "localOpaque",
        "localCustomAx",
        "localBadAx",
    ] {
        let err = verify_lean_declaration_in_verifier_dir(
            &attack_root,
            "main",
            "step-1",
            "Main",
            bad_decl,
            Some(&verifier_dir),
        )
        .await;
        assert!(
            err.is_err(),
            "expected rejection for unsupported/disallowed declaration '{bad_decl}'"
        );
    }

    // 4. Safe definition succeeds with its own receipt and null theorem_receipt_sha256.
    let def_receipt = verify_lean_declaration_in_verifier_dir(
        &attack_root,
        "main",
        "step-1",
        "Main",
        "localSafeDef",
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(def_receipt["decl_kind"], "definition");
    assert_eq!(def_receipt["declaring_module"], "Main");
    assert!(def_receipt["theorem_receipt_sha256"].is_null());
    assert_eq!(def_receipt["lean_file"]["path"], "Main.lean");
    assert!(
        def_receipt["dependency_declarations"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "helperBase"))
    );

    // 5. Theorem declaration receipt links to the authenticated step theorem receipt.
    let thm_receipt = verify_lean_declaration_in_verifier_dir(
        &attack_root,
        "main",
        "step-1",
        "Main",
        "localThm",
        Some(&verifier_dir),
    )
    .await?;
    assert_eq!(thm_receipt["decl_kind"], "theorem");
    assert_eq!(thm_receipt["theorem_receipt_sha256"], step_receipt_sha);

    // 6. Issuing declaration receipts never modifies deterministic/<step>/.
    assert_eq!(fs::read(step_dir.join("result.json"))?, result_before);
    assert_eq!(
        fs::read(step_dir.join("verification-receipt.json"))?,
        receipt_before
    );
    let entries_after: Vec<_> = fs::read_dir(&step_dir)?
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert_eq!(entries_before.len(), entries_after.len());

    // 7. Standalone export without units/ produces verified definition + verified theorem.
    let standalone_bundle =
        export_math_cashout_bundle_in_verifier_dir(&attack_root, "main", Some(&verifier_dir))?;
    assert!(
        standalone_bundle
            .entries
            .iter()
            .any(|e| e.unit_kind == CashoutUnitKind::Definition
                && e.verification_standing == CashoutVerificationStanding::LeanKernelVerified
                && e.kernel.as_ref().is_some_and(|k| k.theorem.is_none()
                    && k.material.is_some()
                    && k.declaration_name == "localSafeDef")),
        "missing standalone verified definition in {standalone_bundle:?}"
    );
    assert!(
        standalone_bundle
            .entries
            .iter()
            .any(
                |e| e.verification_standing == CashoutVerificationStanding::LeanKernelVerified
                    && e.kernel.as_ref().is_some_and(|k| k.theorem.is_some()
                        && k.material.is_some()
                        && k.declaration_name == "localThm")
            ),
        "missing standalone verified theorem with attached material in {standalone_bundle:?}"
    );
    assert_eq!(
        standalone_bundle.source,
        LeanCashoutSource::MathSolver {
            slug: "main".into(),
            attack_root_digest: compute_attack_root_digest(&attack_root)?,
        }
    );

    // 8. Bind a unit to step-1 with lean_cashout metadata and verify EvidenceBound export.
    fs::create_dir_all(attack_dir.join("units/1"))?;
    fs::write(attack_dir.join("units/INVENTORY.md"), "Unit 1\n")?;
    let journal = vec![json!({"move": 1, "costs_paid": []})];
    fs::write(
        attack_dir.join("journal.jsonl"),
        format!("{}\n", serde_json::to_string(&journal[0])?),
    )?;
    let unit_doc = json!({
        "statement": "For every natural n, localSafeDef n = n + 1.",
        "form": "full-proof",
        "novelty": "Verified local theorem.",
        "moves": [1],
        "costs": [],
        "evidence": ["deterministic/step-1"],
        "lean_cashout": {
            "entries": [
                {
                    "unit_kind": "theorem",
                    "statement_summary": "localThm: ∀ n, localSafeDef n = n + 1",
                    "step_dir": "step-1",
                    "module": "Main",
                    "declaration_name": "localThm",
                    "expected_verified": true
                },
                {
                    "unit_kind": "definition",
                    "statement_summary": "localSafeDef wraps helperBase",
                    "step_dir": "step-1",
                    "module": "Main",
                    "declaration_name": "localSafeDef",
                    "expected_verified": true
                }
            ]
        }
    });
    let unit_raw = serde_json::to_vec(&unit_doc)?;
    fs::write(attack_dir.join("units/1/unit.json"), &unit_raw)?;
    let validated =
        validate_and_hash_unit_evidence(&attack_dir, 1, &unit_raw, &unit_doc, &journal)?;
    fs::write(
        attack_dir.join("units/1/check-unit.json"),
        encode_canonical_json(&format_check_unit_stamp_value(&validated))?,
    )?;
    let unit_bundle =
        export_math_cashout_bundle_in_verifier_dir(&attack_root, "main", Some(&verifier_dir))?;
    assert!(unit_bundle.entries.iter().any(|e| {
        e.origins
            .iter()
            .any(|o| matches!(o, CashoutOrigin::Unit { unit_number: 1, .. }))
            && e.unit_kind == CashoutUnitKind::Theorem
            && e.verification_standing == CashoutVerificationStanding::LeanKernelVerified
    }));

    // 8b. Wrong declaration attached to step-1 receipt must be rejected.
    let wrong_decl_doc = json!({
        "statement": "For every natural n, wrong declaration.",
        "form": "full-proof",
        "novelty": "Negative test.",
        "moves": [1],
        "costs": [],
        "evidence": ["deterministic/step-1"],
        "lean_cashout": {
            "entries": [{
                "unit_kind": "theorem",
                "statement_summary": "Claims localSafeDef as step-1 theorem",
                "step_dir": "step-1",
                "module": "Main",
                "declaration_name": "localSafeDef",
                "expected_verified": true
            }]
        }
    });
    let wrong_raw = serde_json::to_vec(&wrong_decl_doc)?;
    fs::write(attack_dir.join("units/1/unit.json"), &wrong_raw)?;
    let wrong_validated =
        validate_and_hash_unit_evidence(&attack_dir, 1, &wrong_raw, &wrong_decl_doc, &journal)?;
    fs::write(
        attack_dir.join("units/1/check-unit.json"),
        encode_canonical_json(&format_check_unit_stamp_value(&wrong_validated))?,
    )?;
    assert!(
        export_math_cashout_bundle_in_verifier_dir(&attack_root, "main", Some(&verifier_dir))
            .is_err(),
        "receipt attached to wrong declaration must be rejected"
    );

    // 8c. Restore valid unit, then tamper with host declaration ledger entry -> fail closed.
    fs::write(attack_dir.join("units/1/unit.json"), &unit_raw)?;
    fs::write(
        attack_dir.join("units/1/check-unit.json"),
        encode_canonical_json(&format_check_unit_stamp_value(&validated))?,
    )?;
    let decl_ledger = verifier_dir.join("verified-declarations");
    let first_ledger_file = fs::read_dir(&decl_ledger)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "json"))
        .ok_or("missing declaration ledger entry")?;
    let orig_ledger_bytes = fs::read(&first_ledger_file)?;
    #[cfg(unix)]
    fs::set_permissions(&first_ledger_file, fs::Permissions::from_mode(0o600))?;
    let mut tampered_ledger: Value = serde_json::from_slice(&orig_ledger_bytes)?;
    tampered_ledger["type_digest"] = json!(HEX_F);
    fs::write(&first_ledger_file, serde_json::to_vec(&tampered_ledger)?)?;
    #[cfg(unix)]
    fs::set_permissions(&first_ledger_file, fs::Permissions::from_mode(0o400))?;
    assert!(
        export_math_cashout_bundle_in_verifier_dir(&attack_root, "main", Some(&verifier_dir))
            .is_err(),
        "tampered host declaration ledger must fail export closed"
    );
    #[cfg(unix)]
    fs::set_permissions(&first_ledger_file, fs::Permissions::from_mode(0o600))?;
    fs::write(&first_ledger_file, &orig_ledger_bytes)?;
    #[cfg(unix)]
    fs::set_permissions(&first_ledger_file, fs::Permissions::from_mode(0o400))?;

    // 8d. Definition unit entry whose step_dir is missing from evidence_manifest fails closed (M1).
    let unbound_def_doc = json!({
        "statement": "Unbound definition claim.",
        "form": "full-proof",
        "novelty": "Negative M1 test.",
        "moves": [1],
        "costs": [],
        "evidence": [],
        "lean_cashout": {
            "entries": [{
                "unit_kind": "definition",
                "statement_summary": "localSafeDef without step-1 in evidence_manifest",
                "step_dir": "step-1",
                "module": "Main",
                "declaration_name": "localSafeDef",
                "expected_verified": true
            }]
        }
    });
    let unbound_raw = serde_json::to_vec(&unbound_def_doc)?;
    fs::write(attack_dir.join("units/1/unit.json"), &unbound_raw)?;
    let unbound_validated =
        validate_and_hash_unit_evidence(&attack_dir, 1, &unbound_raw, &unbound_def_doc, &journal)?;
    fs::write(
        attack_dir.join("units/1/check-unit.json"),
        encode_canonical_json(&format_check_unit_stamp_value(&unbound_validated))?,
    )?;
    let m1_err =
        export_math_cashout_bundle_in_verifier_dir(&attack_root, "main", Some(&verifier_dir))
            .err()
            .ok_or("unbound definition step must fail")?;
    assert!(
        m1_err.to_string().contains("cashout_manifest_missing_step"),
        "expected cashout_manifest_missing_step, got {m1_err}"
    );

    // 8e. Bogus lean-toolchain file disagreeing with installed Lean version fails closed (m1).
    fs::write(attack_dir.join("units/1/unit.json"), &unit_raw)?;
    fs::write(
        attack_dir.join("units/1/check-unit.json"),
        encode_canonical_json(&format_check_unit_stamp_value(&validated))?,
    )?;
    fs::write(step_dir.join("lean-toolchain"), "leanprover/lean4:v4.0.0\n")?;
    let tc_err = verify_lean_declaration_in_verifier_dir(
        &attack_root,
        "main",
        "step-1",
        "Main",
        "localSafeDef",
        Some(&verifier_dir),
    )
    .await
    .err()
    .ok_or("mismatched lean-toolchain must fail")?;
    let tc_msg = tc_err.to_string();
    assert!(
        tc_msg.contains("declaration_toolchain_mismatch")
            || tc_msg.contains("verifier_toolchain_untrusted"),
        "expected toolchain mismatch/untrusted rejection, got {tc_msg}"
    );
    fs::remove_file(step_dir.join("lean-toolchain"))?;

    // 8f. Unexpected unauthenticated mirror file with different slug fails export closed (m2).
    let mirror_dir = attack_root.join(".search/verified-declarations");
    fs::create_dir_all(&mirror_dir)?;
    fs::write(
        mirror_dir.join(format!("{HEX_F}.json")),
        serde_json::to_vec(&json!({
            "slug": "other-slug",
            "attack_root_canonical": fs::canonicalize(&attack_root)?.display().to_string(),
            "receipt_sha256": HEX_F
        }))?,
    )?;
    assert!(
        export_math_cashout_bundle_in_verifier_dir(&attack_root, "main", Some(&verifier_dir))
            .is_err(),
        "unauthenticated mirror file for another slug must fail export closed"
    );
    fs::remove_dir_all(attack_root.join(".search"))?;

    // 9. Mutating a Lean source file causes export to fail closed.
    fs::write(
        step_dir.join("Helper.lean"),
        "def helperBase (n : Nat) : Nat := n + 2\ntheorem importedThm : ∀ n : Nat, helperBase n = n + 2 := fun _ => rfl\n",
    )?;
    assert!(
        export_math_cashout_bundle_in_verifier_dir(&attack_root, "main", Some(&verifier_dir))
            .is_err(),
        "source drift must fail cashout-export closed"
    );
    Ok(())
}

#[test]
fn conjecturer_cashout_audit_correction_and_empty_export() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let (stmt_digest, rev) = write_problem_init(&ws)?;

    // Reject author-supplied authority fields in problem cashout.
    let bad_payload = json!({
        "id": "pc-bad",
        "entries": [{
            "entry_id": "e-1",
            "unit_kind": "lemma",
            "statement_summary": "Forged standing",
            "verification_standing": "lean_kernel_verified"
        }]
    });
    assert!(record_problem_lean_cashout(&ws, bad_payload, rev, "pc-bad").is_err());

    // Valid empty export on workspace with no cashout records.
    let empty_bundle = export_problem_cashout_bundle_in_verifier_dir(&ws, None)?;
    assert!(empty_bundle.entries.is_empty());

    // Record valid additive cashout proposal with pending lemma + unformalized frontier.
    let pc = record_problem_lean_cashout(
        &ws,
        json!({
            "id": "pc-1",
            "entries": [
                {
                    "entry_id": "e-pending",
                    "unit_kind": "lemma",
                    "statement_summary": "Lemma pending Lean check",
                    "subject_statement_id": "stmt-1"
                },
                {
                    "entry_id": "e-frontier",
                    "unit_kind": "scoped_obstruction",
                    "statement_summary": "Barrier not yet formalized",
                    "unformalized_reason": "Requires formalizing method family M"
                }
            ]
        }),
        rev,
        "pc-1",
    )?;
    let rev = pc["revision"].as_u64().ok_or("missing pc revision")?;

    // Reviewer same as author must be rejected.
    assert!(
        record_problem_lean_first_audit(
            &ws,
            json!({
                "protocol": "exactory-lean-first-audit-v1",
                "id": "aud-bad",
                "cashout_record_id": "pc-1",
                "cashout_entry_id": "e-pending",
                "reviewer_actor_id": "actor-author",
                "author_actor_id": "actor-author",
                "proposer_actor_id": "actor-proposer",
                "subject_digest": stmt_digest,
                "formal_artifact_digests": [HEX_A],
                "semantic_correspondence_verdict": "approved",
                "definition_choices_audit": "Sound choices.",
                "mathlib_convenience_check": "No convenience drift.",
                "contribution_assessment": "Adds baseline coverage."
            }),
            rev,
            "aud-bad"
        )
        .is_err()
    );

    // Independent reviewer succeeds.
    record_problem_lean_first_audit(
        &ws,
        json!({
            "protocol": "exactory-lean-first-audit-v1",
            "id": "aud-1",
            "cashout_record_id": "pc-1",
            "cashout_entry_id": "e-pending",
            "reviewer_actor_id": "actor-reviewer",
            "author_actor_id": "actor-author",
            "proposer_actor_id": "actor-proposer",
            "subject_digest": stmt_digest,
            "formal_artifact_digests": [HEX_A],
            "semantic_correspondence_verdict": "approved",
            "definition_choices_audit": "Sound choices.",
            "mathlib_convenience_check": "No convenience drift.",
            "contribution_assessment": "Adds baseline coverage."
        }),
        rev,
        "aud-1",
    )?;

    let bundle = export_problem_cashout_bundle_in_verifier_dir(&ws, None)?;
    assert_eq!(bundle.entries.len(), 2);
    assert!(bundle.entries.iter().any(|e| {
        e.verification_standing == CashoutVerificationStanding::PendingVerification
            && e.semantic_correspondence_standing
                == CashoutSemanticCorrespondenceStanding::RequiresReview
            && e.correspondence_attestation_digest.is_none()
    }));
    assert!(bundle.entries.iter().any(|e| {
        e.verification_standing == CashoutVerificationStanding::UnformalizedFrontier
            && e.unformalized_reason.is_some()
    }));

    // Verify event_history_digest matches store snapshot events.
    let store = ResearchStore::open(&ws, false)?;
    let snap = store.load_snapshot()?;
    assert_eq!(
        bundle.source,
        LeanCashoutSource::MathConjecturer {
            workspace_slug: "v097-test-ws".into(),
            source_revision: snap.revision,
            event_history_digest: compute_event_history_digest(&snap.events)?,
        }
    );
    Ok(())
}

#[test]
fn shared_cross_language_golden_fixtures_match_byte_for_byte() -> TestResult {
    let fixtures_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lean_cashout_golden");
    let manifest_raw = fs::read_to_string(fixtures_dir.join("manifest.json"))?;
    let manifest: Value = serde_json::from_str(&manifest_raw)?;
    let fixtures = manifest["fixtures"]
        .as_array()
        .ok_or("manifest.fixtures missing")?;
    assert_eq!(fixtures.len(), 4);
    for fx in fixtures {
        let filename = fx["filename"].as_str().ok_or("missing filename")?;
        let expected_sha = fx["canonical_utf8_sha256"]
            .as_str()
            .ok_or("missing canonical_utf8_sha256")?;
        let expected_len = fx["canonical_utf8_byte_length"]
            .as_u64()
            .ok_or("missing canonical_utf8_byte_length")? as usize;
        let expected_ids: Vec<&str> = fx["entry_cashout_ids"]
            .as_array()
            .ok_or("missing entry_cashout_ids")?
            .iter()
            .map(|v| v.as_str().ok_or("cashout_id must be string"))
            .collect::<Result<Vec<_>, _>>()?;
        let raw = fs::read_to_string(fixtures_dir.join(filename))?;
        let bundle = parse_lean_cashout_bundle_str(&raw)?;
        let canonical = encode_lean_cashout_bundle_canonical(&bundle)?;
        assert_eq!(
            canonical.len(),
            expected_len,
            "byte length mismatch for {filename}"
        );
        assert_eq!(
            compute_sha256_hex(canonical.as_bytes()),
            expected_sha,
            "canonical UTF-8 SHA-256 mismatch for {filename}"
        );
        let actual_ids: Vec<&str> = bundle
            .entries
            .iter()
            .map(|e| e.cashout_id.as_str())
            .collect();
        assert_eq!(
            actual_ids, expected_ids,
            "cashout_id mismatch for {filename}"
        );
    }
    Ok(())
}

#[test]
fn unified_reserved_segments_and_invalid_step_dirs_rejected() -> TestResult {
    for reserved in [
        ".exactory",
        ".git",
        ".search",
        ".sealed",
        ".verifier",
        "check-unit.json",
        "deterministic",
        "evidence-manifest.json",
        "evidence_manifest.json",
        "sealed",
        "step-locks",
        "verification-receipt.json",
        "verified-declarations",
        "verified-steps",
        "verifier",
        "verifier-ledger",
        "verifier-state",
        "verifier.lock",
        "verifier-key-v1.bin",
    ] {
        let mut bad_step_origin = LeanCashoutEntry {
            cashout_id: String::new(),
            origins: vec![CashoutOrigin::Step {
                step_dir: reserved.into(),
                result_sha256: HEX_A.into(),
            }],
            lineage_ids: vec![],
            unit_kind: CashoutUnitKind::Lemma,
            statement_summary: "Reserved step dir.".into(),
            verification_standing: CashoutVerificationStanding::PendingVerification,
            axiom_status: None,
            semantic_correspondence_standing: CashoutSemanticCorrespondenceStanding::RequiresReview,
            correspondence_attestation_digest: None,
            kernel: None,
            compression_rationale: None,
            upstream_readiness: None,
            unformalized_reason: None,
        };
        assert!(
            build_lean_cashout_entry(bad_step_origin.clone()).is_err(),
            "reserved step_dir '{reserved}' must fail"
        );
        bad_step_origin.origins = vec![CashoutOrigin::Declaration {
            receipt_sha256: HEX_C.into(),
        }];
        bad_step_origin.verification_standing = CashoutVerificationStanding::LeanKernelVerified;
        bad_step_origin.axiom_status = Some(CashoutAxiomStatus::StandardOnly);
        bad_step_origin.kernel = Some(CashoutKernel {
            module: "Main".into(),
            declaration_name: "d".into(),
            lean_toolchain: Some("leanprover/lean4:v4.37.1".into()),
            lean_program_sha256: HEX_E.into(),
            theorem: Some(CashoutTheoremEvidence {
                step_dir: reserved.into(),
                result_sha256: HEX_A.into(),
                receipt_sha256: HEX_B.into(),
                formal_target_digest: HEX_1.into(),
                formal_semantics_digest: HEX_2.into(),
                formal_obligation_expression: "True".into(),
                outcome: CashoutTheoremOutcome::Proof,
            }),
            material: Some(CashoutDeclarationMaterial {
                declaration_receipt_sha256: HEX_C.into(),
                lean_file: CashoutLeanFile {
                    path: format!("{reserved}/Main.lean"),
                    sha256: HEX_F.into(),
                },
                type_digest: HEX_1.into(),
                value_digest: HEX_2.into(),
                dependency_closure_digest: HEX_A.into(),
                environment_digest: HEX_B.into(),
                mathlib_commit: None,
                mathlib_imports: vec![],
                dependency_declarations: vec![],
            }),
        });
        assert!(
            build_lean_cashout_entry(bad_step_origin).is_err(),
            "reserved lean_file path or theorem step_dir '{reserved}' must fail"
        );
    }
    for bad_step in ["../x", "a/b", " ", "."] {
        assert!(
            !exactory_core::lean_cashout::is_valid_cashout_step_dir(bad_step),
            "invalid step_dir '{bad_step}' must fail"
        );
    }
    Ok(())
}

#[test]
fn round1_reviewer_spoof_parent_lineage_correction_and_tampered_aux_claim() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let (_stmt_digest, rev) = write_problem_init(&ws)?;
    let source_art = ResearchStore::open(&ws, false)?
        .build_artifact_store()
        .put_bytes(b"Parent lineage correction evidence.", "text/plain")?;

    // Build lin-1 -> lin-parent -> lin-child, attach stmt-parent to non-active lin-parent,
    // and attach a newer statement stmt-active to an unrelated sibling lineage lin-other.
    let lin1_digest = ResearchStore::open(&ws, false)?
        .load_snapshot()?
        .get_record("problem_lineage", "lin-1")
        .and_then(|r| r.get("lineage_digest"))
        .and_then(Value::as_str)
        .ok_or("missing lin-1 lineage_digest")?
        .to_string();
    let lp = exactory_core::problem_v8::record_problem_lineage(
        &ws,
        json!({
            "id": "lin-parent",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [{
                "origin_workspace_slug": "v097-test-ws",
                "record_kind": "problem_lineage",
                "record_id": "lin-1",
                "digest": lin1_digest
            }],
            "transition_kind": "material_reformulation",
            "reopened_motivation": "Refine the predecessor problem formulation.",
            "self_generated_ancestry": true
        }),
        rev,
        "lin-parent",
    )?;
    let rev = lp["revision"].as_u64().ok_or("missing lp rev")?;
    let lp_digest = ResearchStore::open(&ws, false)?
        .load_snapshot()?
        .get_record("problem_lineage", "lin-parent")
        .and_then(|r| r.get("lineage_digest"))
        .and_then(Value::as_str)
        .ok_or("missing lin-parent lineage_digest")?
        .to_string();
    let lc = exactory_core::problem_v8::record_problem_lineage(
        &ws,
        json!({
            "id": "lin-child",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [{
                "origin_workspace_slug": "v097-test-ws",
                "record_kind": "problem_lineage",
                "record_id": "lin-parent",
                "digest": lp_digest
            }],
            "transition_kind": "material_reformulation",
            "reopened_motivation": "Narrow the parent lineage into a child target.",
            "self_generated_ancestry": true
        }),
        rev,
        "lc-1",
    )?;
    let rev = lc["revision"].as_u64().ok_or("missing lc rev")?;
    let lo = exactory_core::problem_v8::record_problem_lineage(
        &ws,
        json!({
            "id": "lin-other",
            "origin_standing": "established_ground",
            "current_standing": "established_ground",
            "origin_order": "motivation_precedes_formulation",
            "parents": [{
                "origin_workspace_slug": "v097-test-ws",
                "record_kind": "problem_lineage",
                "record_id": "lin-1",
                "digest": lin1_digest
            }],
            "transition_kind": "material_reformulation",
            "reopened_motivation": "Explore an unrelated sibling branch.",
            "self_generated_ancestry": true
        }),
        rev,
        "lo-1",
    )?;
    let rev = lo["revision"].as_u64().ok_or("missing lo rev")?;
    let sp = record_problem_statement(
        &ws,
        json!({
            "id": "stmt-parent",
            "title": "Parent statement",
            "area": "math.NT",
            "statement": "For every positive integer k >= 1, prove that k * 1 = k holds across all natural numbers.",
            "resolution_criteria": "Prove k * 1 = k for every positive integer k >= 1 or refute it.",
            "neighbours": [],
            "lineage_id": "lin-parent"
        }),
        rev,
        "stmt-parent",
    )?;
    let rev = sp["revision"].as_u64().ok_or("missing sp rev")?;
    let sa = record_problem_statement(
        &ws,
        json!({
            "id": "stmt-active",
            "title": "Active unrelated statement",
            "area": "math.NT",
            "statement": "For every integer m >= 2, prove that m + 1 > m holds strictly over the natural numbers.",
            "resolution_criteria": "Prove m + 1 > m for every integer m >= 2 or exhibit a counterexample.",
            "neighbours": [],
            "lineage_id": "lin-other"
        }),
        rev,
        "stmt-active",
    )?;
    let rev = sa["revision"].as_u64().ok_or("missing sa rev")?;

    // Record cashout entry referencing lin-child (no subject_statement_id).
    let pc = record_problem_lean_cashout(
        &ws,
        json!({
            "id": "pc-child",
            "entries": [{
                "entry_id": "e-child",
                "unit_kind": "lemma",
                "statement_summary": "Child lineage lemma",
                "lineage_ids": ["lin-child"]
            }]
        }),
        rev,
        "pc-child",
    )?;
    let rev = pc["revision"].as_u64().ok_or("missing pc-child rev")?;

    // M4a: Reviewer spoofing recorded workspace author ("author-1") with fake author/proposer placeholders must fail.
    let spoof_err = record_problem_lean_first_audit(
        &ws,
        json!({
            "protocol": "exactory-lean-first-audit-v1",
            "id": "aud-spoof",
            "cashout_record_id": "pc-child",
            "cashout_entry_id": "e-child",
            "reviewer_actor_id": "AUTHOR-1",
            "author_actor_id": "fake-author",
            "proposer_actor_id": "fake-proposer",
            "subject_digest": HEX_A,
            "formal_artifact_digests": [HEX_B],
            "semantic_correspondence_verdict": "approved",
            "definition_choices_audit": "Note.",
            "mathlib_convenience_check": "Note.",
            "contribution_assessment": "Note."
        }),
        rev,
        "aud-spoof",
    )
    .err()
    .ok_or("spoofed workspace author must fail")?;
    assert!(
        spoof_err
            .to_string()
            .contains("lean_first_audit_independence_violation"),
        "expected independence violation, got {spoof_err}"
    );

    // Seed ready independent review so m7 can also record confirmed=true factual correction.
    let mut r = rev;
    let route = exactory_core::review::register_review_route(
        &ws,
        json!({
            "id": "r-conf",
            "adapter": "openai_responses_v1",
            "model": "gpt-5",
            "endpoint": "https://api.openai.com/v1/responses",
            "configuration": {}
        }),
        r,
        "reg-r-conf",
    )?;
    r = route["revision"].as_u64().ok_or("route rev")?;
    let mut excluded_tokens = serde_json::Map::new();
    for src in exactory_core::review::EXCLUDED_SOURCES {
        excluded_tokens.insert((*src).into(), json!(format!("excl-p-{src}")));
    }
    let probe = exactory_core::review::record_route_probe(
        &ws,
        json!({
            "id": "p-conf",
            "route_id": "r-conf",
            "status": "completed",
            "allowed_control": "allow-p",
            "evidence_control": "evid-p",
            "excluded_tokens": Value::Object(excluded_tokens),
            "excluded_sources_checked": exactory_core::review::EXCLUDED_SOURCES,
            "excluded_controls": [],
            "observed_text": "allow-p evid-p",
            "request": { "tools": [], "retention_control": "sent_store_false", "store": false },
            "observed_request": {
                "provider": "openai_responses_v1",
                "model": "gpt-5",
                "tools_count": 0,
                "retention_control": "sent_store_false",
                "serialized_request_sha256": HEX_A
            },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": HEX_A,
                "canary_clean": true,
                "email_leak_clean": true,
                "details": { "tools_count": 0, "store": false }
            }
        }),
        r,
        "probe-p-conf",
    )?;
    r = probe["revision"].as_u64().ok_or("probe rev")?;
    let asg = exactory_core::review::create_review_assignment(
        &ws,
        json!({
            "id": "asg-conf",
            "route_id": "r-conf",
            "role": "bar",
            "dossier_id": "dos-conf",
            "reviewer_id": "ext-conf",
            "author_id": "author-1",
            "context": {}
        }),
        r,
        "asg-conf",
    )?;
    r = asg["revision"].as_u64().ok_or("asg rev")?;
    let review_payload = json!({
        "id": "vr-conf",
        "stage": "bar",
        "dossier_id": "dos-conf",
        "assignment_id": "asg-conf",
        "bar_ids": [],
        "support": "Confirmed.",
        "value": {
            "status": "sufficient",
            "consequence": "Ok.",
            "bar_ids": [],
            "objective_adequacy": "not_assessed",
            "method_adequacy": "not_assessed",
            "area_sparsity_baseline": "Steady.",
            "reason": "Ok.",
            "evidence": [source_art],
            "work_items": [],
            "objection_findings": [],
            "assurances": []
        },
        "objections": [],
        "limitations": [],
        "source_requests": []
    });
    let out_ref = ResearchStore::open(&ws, false)?
        .build_artifact_store()
        .put_bytes(&serde_json::to_vec(&review_payload)?, "application/json")?;
    let run = exactory_core::review::record_review_run(
        &ws,
        json!({
            "id": "run-conf",
            "assignment_id": "asg-conf",
            "status": "completed",
            "output": out_ref,
            "observed_request": {
                "provider": "openai_responses_v1",
                "model": "gpt-5",
                "tools_count": 0,
                "retention_control": "sent_store_false",
                "serialized_request_sha256": HEX_B
            },
            "context_evidence": {
                "input_verified": true,
                "isolation_assurance_tier": "harness_constructed_http_wire",
                "serialized_request_sha256": HEX_B,
                "canary_clean": true,
                "email_leak_clean": true,
                "details": { "tools_count": 0, "store": false }
            }
        }),
        r,
        "run-conf",
    )?;
    r = run["revision"].as_u64().ok_or("run rev")?;
    let vr = exactory_core::review::record_value_review(&ws, review_payload, r, "vr-conf")?;
    r = vr["revision"].as_u64().ok_or("vr rev")?;

    // M4b + m7: Confirmed factual correction on non-active parent lineage statement downgrades child cashout entry.
    let cc = exactory_core::problem_v8::record_problem_claim_correction(
        &ws,
        json!({
            "id": "corr-parent-confirmed",
            "statement_id": "stmt-parent",
            "effect": "factual_correction",
            "fact": "Confirmed edge-regime issue on parent lineage.",
            "date": "2026-12-23",
            "source": source_art,
            "confirmed": true,
            "confirmation_review_id": "vr-conf"
        }),
        r,
        "corr-parent-confirmed",
    )?;
    let r = cc["revision"].as_u64().ok_or("cc rev")?;
    let _aud = record_problem_lean_first_audit(
        &ws,
        json!({
            "protocol": "exactory-lean-first-audit-v1",
            "id": "aud-child",
            "cashout_record_id": "pc-child",
            "cashout_entry_id": "e-child",
            "reviewer_actor_id": "independent-auditor",
            "author_actor_id": "author-1",
            "proposer_actor_id": "proposer-1",
            "subject_digest": HEX_A,
            "formal_artifact_digests": [HEX_B],
            "semantic_correspondence_verdict": "approved",
            "definition_choices_audit": "Ok.",
            "mathlib_convenience_check": "Ok.",
            "contribution_assessment": "Ok."
        }),
        r,
        "aud-child",
    )?;
    let bundle = export_problem_cashout_bundle_in_verifier_dir(&ws, None)?;
    assert_eq!(bundle.entries.len(), 1);
    assert_eq!(
        bundle.entries[0].semantic_correspondence_standing,
        CashoutSemanticCorrespondenceStanding::RequiresReview
    );
    assert!(
        bundle.entries[0]
            .correspondence_attestation_digest
            .is_none()
    );

    // M3: FormallyChecked auxiliary claim referencing an existing tampered/unauthenticated native_attempt
    // must fail export closed instead of silently downgrading to pending_verification.
    let store = ResearchStore::open(&ws, false)?;
    let r = store.load_snapshot()?.revision;
    store.mutate(
        "test.seed_tampered_aux",
        json!({}),
        r,
        "seed-tamp-aux",
        |tx| {
            tx.put_record(
                "native_attempt",
                "nat-tampered",
                json!({
                    "id": "nat-tampered",
                    "attack_root": "/nonexistent/attack",
                    "objective_id": "obj-1",
                    "acceptances": [{
                        "id": "acc-bad",
                        "status": "accepted",
                        "standard": "lean-kernel",
                        "outcome": "proof",
                        "axiom_check_status": "passed_zero_axioms"
                    }]
                }),
            )?;
            tx.put_record(
                "problem_value",
                "val-tampered",
                json!({
                    "id": "val-tampered",
                    "auxiliary_claims": [{
                        "id": "clm-tampered",
                        "statement": "Claim referencing tampered native attempt.",
                        "strength_class": "strong_local",
                        "weakest_sufficient": {
                            "statement": "Claim referencing tampered native attempt.",
                            "surplus_justification": null
                        },
                        "support_ref": {
                            "kind": "result",
                            "id": "nat-tampered"
                        },
                        "verification_standing": "formally_checked",
                        "falsification_audit": null
                    }]
                }),
            )?;
            Ok(json!({}))
        },
    )?;
    record_problem_lean_cashout(
        &ws,
        json!({
            "id": "pc-tamp-aux",
            "entries": [{
                "entry_id": "e-tamp-aux",
                "unit_kind": "lemma",
                "statement_summary": "Auxiliary claim pointing at tampered native attempt",
                "auxiliary_value_id": "val-tampered",
                "auxiliary_claim_id": "clm-tampered"
            }]
        }),
        r + 1,
        "pc-tamp-aux",
    )?;
    assert!(
        export_problem_cashout_bundle_in_verifier_dir(&ws, None).is_err(),
        "FormallyChecked auxiliary claim with failing native_attempt must fail export closed"
    );
    Ok(())
}

#[test]
fn conjecturer_confirmed_correction_suspends_audit_and_aux_label_grants_no_credit() -> TestResult {
    let td = tempdir()?;
    let ws = td.path().join("ws");
    let (stmt_digest, rev) = write_problem_init(&ws)?;
    let source_art = ResearchStore::open(&ws, false)?
        .build_artifact_store()
        .put_bytes(b"Edge-regime counterexample note.", "text/plain")?;

    // Confirm factual correction against stmt-1 (confirmed factual_correction requires no extra
    // confirmation ref; use exact v8 schema fields).
    let cc = exactory_core::problem_v8::record_problem_claim_correction(
        &ws,
        json!({
            "id": "corr-1",
            "statement_id": "stmt-1",
            "effect": "factual_correction",
            "fact": "Counterexample found in edge regime.",
            "date": "2026-12-23",
            "source": source_art,
            "confirmed": false
        }),
        rev,
        "corr-1",
    )?;
    let rev = cc["revision"].as_u64().ok_or("missing cc revision")?;
    let pc = record_problem_lean_cashout(
        &ws,
        json!({
            "id": "pc-corr",
            "entries": [{
                "entry_id": "e-corr",
                "unit_kind": "lemma",
                "statement_summary": "Corrected subject lemma",
                "subject_statement_id": "stmt-1"
            }]
        }),
        rev,
        "pc-corr",
    )?;
    let rev = pc["revision"].as_u64().ok_or("missing pc-corr revision")?;
    record_problem_lean_first_audit(
        &ws,
        json!({
            "protocol": "exactory-lean-first-audit-v1",
            "id": "aud-corr",
            "cashout_record_id": "pc-corr",
            "cashout_entry_id": "e-corr",
            "reviewer_actor_id": "reviewer-ind",
            "author_actor_id": "author-1",
            "proposer_actor_id": "proposer-1",
            "subject_digest": stmt_digest,
            "formal_artifact_digests": [HEX_A],
            "semantic_correspondence_verdict": "approved",
            "definition_choices_audit": "Audit note.",
            "mathlib_convenience_check": "Check note.",
            "contribution_assessment": "Assessment note."
        }),
        rev,
        "aud-corr",
    )?;
    let bundle = export_problem_cashout_bundle_in_verifier_dir(&ws, None)?;
    assert_eq!(bundle.entries.len(), 1);
    assert_eq!(
        bundle.entries[0].semantic_correspondence_standing,
        CashoutSemanticCorrespondenceStanding::RequiresReview
    );
    assert!(
        bundle.entries[0]
            .correspondence_attestation_digest
            .is_none()
    );

    // Stored FormallyChecked auxiliary-claim label without an authenticated native acceptance
    // grants zero verified credit and exports as pending_verification.
    let store = ResearchStore::open(&ws, false)?;
    let rev = store.load_snapshot()?.revision;
    store.mutate("test.seed_aux_value", json!({}), rev, "seed-aux", |tx| {
        tx.put_record(
            "problem_value",
            "val-aux",
            json!({
                "id": "val-aux",
                "auxiliary_claims": [{
                    "id": "clm-fake-formal",
                    "statement": "Unauthenticated claimed formal lemma.",
                    "strength_class": "strong_local",
                    "weakest_sufficient": {
                        "statement": "Unauthenticated claimed formal lemma.",
                        "surplus_justification": null
                    },
                    "support_ref": {
                        "kind": "result",
                        "id": "nonexistent-native-attempt"
                    },
                    "verification_standing": "formally_checked",
                    "falsification_audit": null
                }]
            }),
        )?;
        Ok(json!({}))
    })?;
    record_problem_lean_cashout(
        &ws,
        json!({
            "id": "pc-aux",
            "entries": [{
                "entry_id": "e-aux",
                "unit_kind": "lemma",
                "statement_summary": "Auxiliary label without native acceptance",
                "auxiliary_value_id": "val-aux",
                "auxiliary_claim_id": "clm-fake-formal"
            }]
        }),
        rev + 1,
        "pc-aux",
    )?;
    let aux_bundle = export_problem_cashout_bundle_in_verifier_dir(&ws, None)?;
    let aux_entry = aux_bundle
        .entries
        .iter()
        .find(|e| {
            e.origins
                .iter()
                .any(|o| matches!(o, CashoutOrigin::AuxiliaryClaim { claim_id, .. } if claim_id == "clm-fake-formal"))
        })
        .ok_or("missing auxiliary claim entry")?;
    assert_eq!(
        aux_entry.verification_standing,
        CashoutVerificationStanding::PendingVerification
    );
    assert!(aux_entry.kernel.is_none());
    assert!(aux_entry.axiom_status.is_none());

    // Explicit closed_without_open_problem report still exports cleanly (even with empty cashout).
    let ws_closed = td.path().join("ws-closed");
    init_problem_workspace(
        &ws_closed,
        json!({
            "slug": "closed-ws",
            "area": "math.NT",
            "field": "Closed cycle test",
            "authors": ["author-1"],
            "review_protocol": PROBLEM_REVIEW_PROTOCOL_V8
        }),
        0,
        "init-closed",
    )?;
    ResearchStore::open(&ws_closed, false)?.mutate(
        "test.close_report",
        json!({}),
        1,
        "close-1",
        |tx| {
            tx.put_record(
                "problem_report",
                "rep-closed",
                json!({
                    "id": "rep-closed",
                    "terminal_outcome": "closed_without_open_problem",
                    "termination_reason": "resolved",
                    "investigation_gain_summary": "No open problem remained.",
                    "lineage_ids": [],
                    "expenditure_summary": "Zero external runs.",
                    "reopen_when": "New counterexample arises."
                }),
            )?;
            Ok(json!({}))
        },
    )?;
    let closed_bundle = export_problem_cashout_bundle_in_verifier_dir(&ws_closed, None)?;
    assert!(closed_bundle.entries.is_empty());
    Ok(())
}
