//! Declaration-level production verification issuing `exactory-lean-declaration-receipt-v1`.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::hash::BuildHasher;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ring::hmac;
use serde_json::{Map, Value, json};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, ensure_private_dir, read_regular_file};
use crate::lean_cashout::{
    LEAN_DECLARATION_RECEIPT_PROTOCOL_V1, is_confined_step_rel_lean_path, validate_hex40,
};
use crate::math_search::{
    STEP_VERIFIER_STANDING_PRODUCTION, VERIFIER_ISOLATION_OS_SANDBOX,
    VERIFIER_SIMULATED_SUBDIR_NAME, VERIFIER_STEP_LOCKS_DIR_NAME, canonicalize_best_effort,
    canonicalize_confined_step_dir, canonicalize_deterministic_root,
    collect_confined_lean_source_digests, compute_lean_dependency_environment_digest,
    compute_lean_sysroot_module_composite_digest, compute_step_verification_mac_hex_with_domain,
    configure_lean_build_sandbox, create_exclusive_immutable_temp_dir,
    create_exclusive_private_temp_dir, freeze_regular_file_nofollow, has_lean_stderr_error,
    is_clean_zero_exit, is_regular_dir, is_valid_step_dir_name, load_or_init_verifier_key,
    map_missing_step_dir_to_usage, open_verifier_lock_file, probe_and_build_verifier_sandbox,
    read_confined_regular_file, resolve_default_verifier_state_dir, resolve_module_rel_olean_path,
    resolve_production_lake_executable, resolve_verifier_binary_identity,
    run_sanitized_step_with_env_and_sandbox, run_sanitized_step_with_path_and_sandbox,
    snapshot_confined_lean_dependency_env, stage_clean_lean_build_dir, validate_slug,
    validate_verifier_authority_dir, verify_lean_dependency_snapshot_intact,
    verify_private_owned_dir_metadata, verify_private_owned_file_metadata, verify_single_step_dir,
    verify_staged_lean_build_sources_unchanged, write_readonly_authenticated_json,
};
use crate::store::{compute_canonical_digest, encode_canonical_json, validate_sha256_hex};
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

pub const VERIFIED_DECLARATIONS_DIR_NAME: &str = "verified-declarations";
pub const DECLARATION_RECEIPT_SCHEMA_VERSION: u64 = 1;

const DECLARATION_MAC_DOMAIN_PRODUCTION: &[u8] = b"exactory-lean-declaration-production-v1\0";
const DECLARATION_MAC_DOMAIN_SIMULATED: &[u8] = b"exactory-lean-declaration-simulated-v1\0";
const STANDARD_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];

const LEAN_DECLARATION_INSPECTOR_SRC: &str = r#"import Lean
open Lean

def serBinderInfo : BinderInfo → String
  | .default => "d"
  | .implicit => "i"
  | .strictImplicit => "s"
  | .instImplicit => "c"

def serSafety : DefinitionSafety → String
  | .unsafe => "u"
  | .safe => "s"
  | .partial => "p"

def serQuotKind : QuotKind → String
  | .type => "t"
  | .ctor => "c"
  | .lift => "l"
  | .ind => "i"

partial def serLevel : Level → String
  | .zero => "Z"
  | .succ l => s!"S({serLevel l})"
  | .max a b => s!"M({serLevel a},{serLevel b})"
  | .imax a b => s!"I({serLevel a},{serLevel b})"
  | .param n => s!"P({n})"
  | .mvar _ => "MV"

partial def serExpr : Expr → String
  | .bvar i => s!"B({i})"
  | .fvar n => s!"F({n.name})"
  | .mvar n => s!"MV({n.name})"
  | .sort l => s!"U({serLevel l})"
  | .const n ls =>
    let lstr := ",".intercalate (ls.map serLevel)
    s!"C({n}[{lstr}])"
  | .app f a => s!"A({serExpr f},{serExpr a})"
  | .lam _ t b bi => s!"L({serBinderInfo bi},{serExpr t},{serExpr b})"
  | .forallE _ t b bi => s!"Q({serBinderInfo bi},{serExpr t},{serExpr b})"
  | .letE _ t v b nd => s!"E({nd},{serExpr t},{serExpr v},{serExpr b})"
  | .lit (.natVal n) => s!"LN({n})"
  | .lit (.strVal s) => s!"LS({reprStr s})"
  | .mdata _ e => serExpr e
  | .proj t i s => s!"J({t},{i},{serExpr s})"

partial def collectConstsExpr (e : Expr) (acc : NameSet) : NameSet :=
  match e with
  | .const n _ => acc.insert n
  | .app f a => collectConstsExpr a (collectConstsExpr f acc)
  | .lam _ t b _ => collectConstsExpr b (collectConstsExpr t acc)
  | .forallE _ t b _ => collectConstsExpr b (collectConstsExpr t acc)
  | .letE _ t v b _ => collectConstsExpr b (collectConstsExpr v (collectConstsExpr t acc))
  | .mdata _ inner => collectConstsExpr inner acc
  | .proj t _ s => collectConstsExpr s (acc.insert t)
  | _ => acc

def collectDeclAxioms (env : Environment) (root : Name) : List String := Id.run do
  let mut visited : NameSet := {}
  let mut axioms : Array String := #[]
  let mut queue : List Name := [root]
  while !queue.isEmpty do
    match queue with
    | [] => break
    | n :: rest =>
      queue := rest
      if visited.contains n then continue
      visited := visited.insert n
      match env.find? n with
      | some (.axiomInfo _) => axioms := axioms.push (toString n)
      | some (.thmInfo v) =>
        let refs := collectConstsExpr v.value (collectConstsExpr v.type {})
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.defnInfo v) =>
        let refs := collectConstsExpr v.value (collectConstsExpr v.type {})
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.opaqueInfo v) =>
        let refs := collectConstsExpr v.value (collectConstsExpr v.type {})
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.inductInfo v) =>
        let refs := (v.ctors ++ v.all).foldl (fun s x => s.insert x) (collectConstsExpr v.type {})
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.ctorInfo v) =>
        let refs := (collectConstsExpr v.type {}).insert v.induct
        for r in refs.toList do if !visited.contains r then queue := r :: queue
      | some (.recInfo v) =>
        let refs1 := v.all.foldl (fun s x => s.insert x) (collectConstsExpr v.type {})
        let refs2 := v.rules.foldl (fun s r => collectConstsExpr r.rhs (s.insert r.ctor)) refs1
        for r in refs2.toList do if !visited.contains r then queue := r :: queue
      | _ => pure ()
  (axioms.qsort (· < ·)).toList

def serConstInfo (ci : ConstantInfo) : String × NameSet :=
  let lp := ",".intercalate (ci.levelParams.map toString)
  let ty := ci.type
  let refs0 := collectConstsExpr ty {}
  match ci with
  | .axiomInfo v =>
    (s!"AX({v.name}[{lp}]:{serExpr ty}:u={v.isUnsafe})", refs0)
  | .defnInfo v =>
    (s!"DF({v.name}[{lp}]:{serExpr ty}:={serExpr v.value}:s={serSafety v.safety})", collectConstsExpr v.value refs0)
  | .thmInfo v =>
    (s!"TH({v.name}[{lp}]:{serExpr ty}:={serExpr v.value})", collectConstsExpr v.value refs0)
  | .opaqueInfo v =>
    (s!"OP({v.name}[{lp}]:{serExpr ty}:={serExpr v.value}:u={v.isUnsafe})", collectConstsExpr v.value refs0)
  | .quotInfo v =>
    (s!"QT({v.name}[{lp}]:{serExpr ty}:k={serQuotKind v.kind})", refs0)
  | .inductInfo v =>
    let ctors := ",".intercalate (v.ctors.map toString)
    let all := ",".intercalate (v.all.map toString)
    let refs := (v.ctors ++ v.all).foldl (fun s n => s.insert n) refs0
    (s!"IN({v.name}[{lp}]:{serExpr ty}:p={v.numParams}:i={v.numIndices}:all=[{all}]:ctors=[{ctors}]:rec={v.isRec}:u={v.isUnsafe}:refl={v.isReflexive})", refs)
  | .ctorInfo v =>
    (s!"CT({v.name}[{lp}]:{serExpr ty}:ind={v.induct}:cidx={v.cidx}:p={v.numParams}:f={v.numFields}:u={v.isUnsafe})", refs0.insert v.induct)
  | .recInfo v =>
    let all := ",".intercalate (v.all.map toString)
    let rules := v.rules.map fun r => s!"{r.ctor}/{r.nfields}={serExpr r.rhs}"
    let refs1 := v.all.foldl (fun s n => s.insert n) refs0
    let refs2 := v.rules.foldl (fun s r => collectConstsExpr r.rhs (s.insert r.ctor)) refs1
    (s!"RC({v.name}[{lp}]:{serExpr ty}:all=[{all}]:p={v.numParams}:i={v.numIndices}:m={v.numMotives}:n={v.numMinors}:k={v.k}:u={v.isUnsafe}:rules=[{";".intercalate rules}])", refs2)

def inspectClosure (env : Environment) (sysrootMods : NameSet) (seeds : NameSet) : Except String (List String × String) := Id.run do
  let mut visited : NameSet := {}
  let mut queue : List Name := seeds.toList
  let mut originPairs : Array String := #[]
  let mut entries : Array (String × String) := #[]
  while !queue.isEmpty do
    match queue with
    | [] => break
    | n :: rest =>
      queue := rest
      if visited.contains n then continue
      visited := visited.insert n
      let modNameOpt := env.getModuleIdxFor? n |>.bind fun idx => env.header.moduleNames[idx.toNat]?
      let modLabel := match modNameOpt with
        | some m => toString m
        | none => ""
      if modLabel == "" then
        return .error s!"missing declaring module for dependency {n}"
      originPairs := originPairs.push s!"{modLabel}:{n}"
      match modNameOpt with
      | some mName =>
        if sysrootMods.contains mName then
          entries := entries.push (toString n, s!"SYS({mName}:{n})")
          continue
      | none => pure ()
      match env.find? n with
      | some ci =>
        let (desc, refs) := serConstInfo ci
        entries := entries.push (toString n, s!"MOD({modLabel}):{desc}")
        for r in refs.toList do
          if !visited.contains r then
            queue := r :: queue
      | none =>
        return .error s!"missing constant {n}"
  let sortedOrigins := (originPairs.qsort (· < ·)).toList
  let sortedEntries := entries.qsort (fun a b => a.1 < b.1)
  let closureText := "\n".intercalate (sortedEntries.toList.map (fun p => p.2))
  return .ok (sortedOrigins, closureText)

def main (args : List String) : IO Unit := do
  let modName := args[0]!.toName
  let declName := args[1]!.toName
  let sysroot := System.FilePath.mk args[2]!
  let oleanDir := System.FilePath.mk args[3]!
  let depEnvDir := System.FilePath.mk args[4]!
  let nonce := args[5]!
  let sysrootReal ← IO.FS.realPath sysroot
  let sysrootLib := sysrootReal / "lib" / "lean"
  let oleanReal ← IO.FS.realPath oleanDir
  let depEnvReal ← IO.FS.realPath depEnvDir
  let sep := System.FilePath.pathSeparator.toString
  let sysrootPrefix := sysrootLib.toString ++ sep
  let oleanPrefix := oleanReal.toString ++ sep
  let depEnvPrefix := depEnvReal.toString ++ sep
  searchPathRef.set [oleanReal, depEnvReal, sysrootLib]
  let env ← importModules #[{ module := modName }] {}
  let mut sysrootMods : NameSet := {}
  let mut importedMods : Array String := #[]
  for mName in env.header.moduleNames do
    let oleanPath ← findOLean mName
    let realOlean ← IO.FS.realPath oleanPath
    let rs := realOlean.toString
    if mName == modName && rs.startsWith oleanPrefix then
      importedMods := importedMods.push s!"target:{mName}"
    else if rs.startsWith depEnvPrefix then
      importedMods := importedMods.push s!"project:{mName}"
    else if rs.startsWith sysrootPrefix then
      sysrootMods := sysrootMods.insert mName
      importedMods := importedMods.push s!"sysroot:{mName}"
    else
      throw <| IO.userError s!"untrusted module location for {mName}: {rs}"
  let sortedMods := (importedMods.qsort (· < ·)).toList
  let declaringModOpt := env.getModuleIdxFor? declName |>.bind fun idx => env.header.moduleNames[idx.toNat]?
  let declaringMod ← match declaringModOpt with
    | some m => pure m
    | none => throw <| IO.userError s!"declaration_ownership_mismatch: {declName} not found in any imported module"
  if declaringMod != modName then
    throw <| IO.userError s!"declaration_ownership_mismatch: {declName} is declared in {declaringMod}, expected {modName}"
  let (declKind, levelParams, ty, val) ← match env.find? declName with
    | none => throw <| IO.userError s!"declaration_missing: {declName}"
    | some (.defnInfo v) =>
      if v.safety != DefinitionSafety.safe then
        throw <| IO.userError s!"declaration_kind_unsupported: {declName} definition safety is {serSafety v.safety}"
      pure ("definition", v.levelParams, v.type, v.value)
    | some (.thmInfo v) =>
      pure ("theorem", v.levelParams, v.type, v.value)
    | some (.axiomInfo _) =>
      throw <| IO.userError s!"declaration_kind_unsupported: {declName} is an axiom"
    | some (.opaqueInfo _) =>
      throw <| IO.userError s!"declaration_kind_unsupported: {declName} is opaque"
    | some (.inductInfo _) =>
      throw <| IO.userError s!"declaration_kind_unsupported: {declName} is an inductive type"
    | some (.ctorInfo _) =>
      throw <| IO.userError s!"declaration_kind_unsupported: {declName} is a constructor"
    | some (.recInfo _) =>
      throw <| IO.userError s!"declaration_kind_unsupported: {declName} is a recursor"
    | some (.quotInfo _) =>
      throw <| IO.userError s!"declaration_kind_unsupported: {declName} is a quotient primitive"
  if ty.hasMVar || ty.hasFVar || val.hasMVar || val.hasFVar then
    throw <| IO.userError s!"declaration_invalid_vars: {declName} contains metavariables or free variables"
  let directSet := (collectConstsExpr val (collectConstsExpr ty {})).erase declName
  let directSorted := (directSet.toList.map toString).toArray.qsort (· < ·) |>.toList
  let axNames := collectDeclAxioms env declName
  let (transOrigins, closureText) ← match inspectClosure env sysrootMods directSet with
    | .ok res => pure res
    | .error err => throw <| IO.userError err
  let lpStr := ",".intercalate (levelParams.map toString)
  IO.println s!"===EXACTORY_DECL_INSPECT_BEGIN:{nonce}==="
  IO.println s!"===DECL_KIND==={declKind}"
  IO.println s!"===DECLARING_MODULE==={declaringMod}"
  IO.println s!"===UNIVERSE_PARAMS==={lpStr}"
  IO.println s!"===IMPORTED_MODULES==={",".intercalate sortedMods}"
  IO.println s!"===AXIOMS==={",".intercalate axNames}"
  IO.println s!"===DIRECT_DEPS==={",".intercalate directSorted}"
  IO.println s!"===TRANSITIVE_DEPS==={",".intercalate transOrigins}"
  IO.println s!"===TYPE_BEGIN:{nonce}==="
  IO.println (serExpr ty)
  IO.println s!"===TYPE_END:{nonce}==="
  IO.println s!"===VALUE_BEGIN:{nonce}==="
  IO.println (serExpr val)
  IO.println s!"===VALUE_END:{nonce}==="
  IO.println s!"===CLOSURE_BEGIN:{nonce}==="
  IO.println closureText
  IO.println s!"===CLOSURE_END:{nonce}==="
  IO.println s!"===EXACTORY_DECL_INSPECT_END:{nonce}==="
"#;

const DECLARATION_CORE_KEYS: &[&str] = &[
    "schema_version",
    "protocol",
    "execution_id",
    "verifier_standing",
    "verifier_isolation",
    "sandbox_backend",
    "verifier_binary",
    "verifier_binary_sha256",
    "attack_root_canonical",
    "slug",
    "step",
    "module",
    "declaration_name",
    "decl_kind",
    "declaring_module",
    "lean_file",
    "universe_params",
    "type_digest",
    "value_digest",
    "dependency_closure_digest",
    "dependency_declarations",
    "transitive_dependencies",
    "axioms",
    "axiom_check_status",
    "lean_toolchain",
    "lean_program_sha256",
    "environment_digest",
    "mathlib_commit",
    "mathlib_imports",
    "theorem_receipt_sha256",
    "lean_source_digests",
];

fn validate_lean_declaration_name(raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed.contains(['\0', '\n', '\r', ' ', '\t', '/', '\\'])
    {
        return Err(CoreError::Usage(format!(
            "invalid Lean declaration name '{raw}'"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_lean_module_name(raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    let _ = resolve_module_rel_olean_path(trimmed).map_err(|e| CoreError::Usage(e.to_string()))?;
    if trimmed != raw {
        return Err(CoreError::Usage(format!(
            "invalid Lean module name '{raw}'"
        )));
    }
    Ok(trimmed.to_string())
}

fn resolve_declaration_source_file(
    module: &str,
    source_digests: &BTreeMap<String, String>,
) -> CoreResult<(String, String)> {
    let rel_olean = resolve_module_rel_olean_path(module)?;
    let rel_str = rel_olean.to_string_lossy();
    let suffix = format!(
        "{}.lean",
        rel_str.strip_suffix(".olean").unwrap_or(&rel_str)
    );
    let slash_suffix = format!("/{suffix}");
    let exact = source_digests
        .get(&suffix)
        .map(|sha| (suffix.clone(), sha.clone()));
    if let Some(hit) = exact {
        return Ok(hit);
    }
    let candidates: Vec<(String, String)> = source_digests
        .iter()
        .filter(|(rel, _)| {
            !rel.starts_with(".lake/")
                && rel.ends_with(&slash_suffix)
                && is_confined_step_rel_lean_path(rel)
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    match candidates.len() {
        1 => Ok(candidates[0].clone()),
        0 => Err(CoreError::Validation(format!(
            "declaration_source_missing: no confined Lean source file matches module '{module}' (expected '{suffix}')"
        ))),
        _ => {
            let names: Vec<&str> = candidates.iter().map(|(k, _)| k.as_str()).collect();
            Err(CoreError::Validation(format!(
                "declaration_source_ambiguous: multiple Lean source files match module '{module}': {names:?}"
            )))
        }
    }
}

fn extract_lean_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            let slice = &raw[start..i];
            let mut parts = slice.split('.');
            if let (Some(maj), Some(min), Some(pat)) = (parts.next(), parts.next(), parts.next())
                && parts.next().is_none()
                && let (Ok(a), Ok(b), Ok(c)) =
                    (maj.parse::<u64>(), min.parse::<u64>(), pat.parse::<u64>())
            {
                return Some((a, b, c));
            }
        } else {
            i += 1;
        }
    }
    None
}

fn read_mathlib_git_head(step_dir: &Path) -> CoreResult<Option<String>> {
    let mathlib_dir = step_dir.join(".lake").join("packages").join("mathlib");
    let dot_git = mathlib_dir.join(".git");
    let meta = match fs::symlink_metadata(&dot_git) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::format_io(&dot_git, err)),
    };
    if meta.file_type().is_symlink() {
        return Err(CoreError::Validation(
            "declaration_mathlib_commit_invalid: .lake/packages/mathlib/.git must not be a symlink"
                .into(),
        ));
    }
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let raw = String::from_utf8(read_regular_file(&dot_git)?).map_err(|e| {
            CoreError::Validation(format!(
                "declaration_mathlib_commit_invalid: gitdir file invalid UTF-8: {e}"
            ))
        })?;
        let target = raw
            .trim()
            .strip_prefix("gitdir:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "declaration_mathlib_commit_invalid: malformed .lake/packages/mathlib/.git file"
                        .into(),
                )
            })?;
        let p = Path::new(target);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            mathlib_dir.join(p)
        }
    } else {
        return Err(CoreError::Validation(
            "declaration_mathlib_commit_invalid: unexpected .lake/packages/mathlib/.git entry type"
                .into(),
        ));
    };
    let head_path = git_dir.join("HEAD");
    let head_raw = String::from_utf8(read_regular_file(&head_path)?).map_err(|e| {
        CoreError::Validation(format!(
            "declaration_mathlib_commit_invalid: mathlib HEAD invalid UTF-8: {e}"
        ))
    })?;
    let head = head_raw.trim();
    if let Some(ref_name) = head.strip_prefix("ref:").map(str::trim) {
        if ref_name.is_empty()
            || ref_name.starts_with('/')
            || ref_name.contains("..")
            || ref_name.contains('\\')
        {
            return Err(CoreError::Validation(format!(
                "declaration_mathlib_commit_invalid: invalid git HEAD ref '{ref_name}'"
            )));
        }
        let loose_ref = git_dir.join(ref_name);
        if loose_ref.is_file() {
            let rev = String::from_utf8(read_regular_file(&loose_ref)?)
                .map_err(|e| {
                    CoreError::Validation(format!(
                        "declaration_mathlib_commit_invalid: ref '{ref_name}' invalid UTF-8: {e}"
                    ))
                })?
                .trim()
                .to_string();
            validate_hex40(&rev, "mathlib git HEAD")?;
            return Ok(Some(rev));
        }
        let packed = git_dir.join("packed-refs");
        if packed.is_file() {
            let text = String::from_utf8(read_regular_file(&packed)?).map_err(|e| {
                CoreError::Validation(format!(
                    "declaration_mathlib_commit_invalid: packed-refs invalid UTF-8: {e}"
                ))
            })?;
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((sha, name)) = line.split_once(' ')
                    && name.trim() == ref_name
                {
                    validate_hex40(sha.trim(), "mathlib packed-refs HEAD")?;
                    return Ok(Some(sha.trim().to_string()));
                }
            }
        }
        return Err(CoreError::Validation(format!(
            "declaration_mathlib_commit_invalid: could not resolve mathlib HEAD ref '{ref_name}'"
        )));
    }
    validate_hex40(head, "mathlib git HEAD")?;
    Ok(Some(head.to_string()))
}

fn verify_declaration_single_link(path: &Path, label: &str) -> CoreResult<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| CoreError::format_io(path, e))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(CoreError::Validation(format!(
            "declaration_receipt_invalid: {label} '{}' is not a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    if meta.nlink() != 1 {
        return Err(CoreError::Validation(format!(
            "declaration_receipt_invalid: {label} '{}' has unexpected hard link count {}",
            path.display(),
            meta.nlink()
        )));
    }
    Ok(())
}

fn resolve_mathlib_commit(
    mathlib_imports: &[String],
    step_dir: &Path,
    source_digests: &BTreeMap<String, String>,
) -> CoreResult<Option<String>> {
    if mathlib_imports.is_empty() {
        return Ok(None);
    }
    if !source_digests.contains_key("lake-manifest.json") {
        return Err(CoreError::Validation(
            "declaration_mathlib_commit_missing: Mathlib imports require lake-manifest.json with pinned 40-hex mathlib rev".into(),
        ));
    }
    let bytes = read_confined_regular_file(
        step_dir,
        &step_dir.join("lake-manifest.json"),
        "lake-manifest.json",
    )?;
    let text = String::from_utf8(bytes).map_err(|e| {
        CoreError::Validation(format!(
            "declaration_mathlib_commit_invalid: lake-manifest.json invalid UTF-8: {e}"
        ))
    })?;
    let manifest = parse_strict_json(&text, DEFAULT_JSON_MAX_DEPTH)?;
    let packages = manifest
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "declaration_mathlib_commit_missing: lake-manifest.json missing packages array"
                    .into(),
            )
        })?;
    for pkg in packages {
        let name = pkg
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if name == "mathlib" {
            let rev = pkg.get("rev").and_then(Value::as_str).ok_or_else(|| {
                CoreError::Validation(
                    "declaration_mathlib_commit_missing: mathlib package in lake-manifest.json missing 'rev'"
                        .into(),
                )
            })?;
            validate_hex40(rev, "lake-manifest.json mathlib.rev")?;
            if let Some(git_head) = read_mathlib_git_head(step_dir)?
                && git_head != rev
            {
                return Err(CoreError::Validation(format!(
                    "declaration_mathlib_commit_mismatch: .lake/packages/mathlib HEAD '{git_head}' disagrees with lake-manifest.json rev '{rev}'"
                )));
            }
            return Ok(Some(rev.to_string()));
        }
    }
    Err(CoreError::Validation(
        "declaration_mathlib_commit_missing: lake-manifest.json has no pinned mathlib package"
            .into(),
    ))
}

fn compute_declaration_ledger_key(
    attack_root_canonical: &str,
    receipt_sha256: &str,
) -> CoreResult<String> {
    compute_canonical_digest(&json!({
        "namespace": VERIFIED_DECLARATIONS_DIR_NAME,
        "attack_root_canonical": attack_root_canonical,
        "receipt_sha256": receipt_sha256,
    }))
}

fn extract_signed_declaration_core(record: &Value) -> CoreResult<Value> {
    let obj = record.as_object().ok_or_else(|| {
        CoreError::Validation(
            "declaration_receipt_invalid: declaration receipt must be a JSON object".into(),
        )
    })?;
    let mut map = Map::new();
    for &key in DECLARATION_CORE_KEYS {
        let val = obj.get(key).ok_or_else(|| {
            CoreError::Validation(format!(
                "declaration_receipt_invalid: declaration receipt missing field '{key}'"
            ))
        })?;
        map.insert(key.to_string(), val.clone());
    }
    Ok(Value::Object(map))
}

fn compute_domain_digest(domain: &[u8], parts: &[&[u8]]) -> String {
    let mut payload = Vec::new();
    payload.extend_from_slice(domain);
    for part in parts {
        payload.extend_from_slice(part);
        payload.push(0);
    }
    compute_sha256_hex(&payload)
}

fn generate_declaration_execution_id(slug: &str, step_dir: &str, decl: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let salt = RandomState::new().hash_one((pid, nanos, slug, step_dir, decl));
    format!("decl-exec-{pid:x}-{nanos:x}-{salt:016x}")
}

fn extract_line_field<'a>(block: &'a str, prefix: &str) -> CoreResult<&'a str> {
    for line in block.lines() {
        if let Some(rest) = line.strip_prefix(prefix) {
            return Ok(rest);
        }
    }
    Err(CoreError::Validation(format!(
        "declaration_inspect_invalid: missing line with prefix '{prefix}'"
    )))
}

fn extract_delimited_section<'a>(
    block: &'a str,
    begin_marker: &str,
    end_marker: &str,
) -> CoreResult<&'a str> {
    let start = block.find(begin_marker).ok_or_else(|| {
        CoreError::Validation(format!(
            "declaration_inspect_invalid: missing marker '{begin_marker}'"
        ))
    })?;
    let rest = &block[start + begin_marker.len()..];
    let end = rest.find(end_marker).ok_or_else(|| {
        CoreError::Validation(format!(
            "declaration_inspect_invalid: missing marker '{end_marker}'"
        ))
    })?;
    Ok(&rest[..end])
}

fn parse_csv_sorted_unique(raw: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        set.insert(item.to_string());
    }
    set.into_iter().collect()
}

struct ParsedDeclarationInspection {
    decl_kind: String,
    declaring_module: String,
    universe_params: Vec<String>,
    type_digest: String,
    value_digest: String,
    dependency_closure_digest: String,
    dependency_declarations: Vec<String>,
    transitive_dependencies: Vec<String>,
    axioms: Vec<String>,
    axiom_check_status: String,
    environment_digest: String,
    mathlib_imports: Vec<String>,
}

fn parse_declaration_inspection_output(
    stdout: &str,
    nonce: &str,
    expected_module: &str,
    lean_program_sha256: &str,
    dep_snapshot: &crate::math_search::LeanDependencySnapshot,
    sysroot_lib: &Path,
) -> CoreResult<ParsedDeclarationInspection> {
    let begin_marker = format!("===EXACTORY_DECL_INSPECT_BEGIN:{nonce}===\n");
    let end_marker = format!("\n===EXACTORY_DECL_INSPECT_END:{nonce}===");
    let block = extract_delimited_section(stdout, &begin_marker, &end_marker)?;

    let decl_kind = extract_line_field(block, "===DECL_KIND===")?
        .trim()
        .to_string();
    if !matches!(decl_kind.as_str(), "definition" | "theorem") {
        return Err(CoreError::Validation(format!(
            "declaration_kind_unsupported: unexpected decl_kind '{decl_kind}'"
        )));
    }
    let declaring_module = extract_line_field(block, "===DECLARING_MODULE===")?
        .trim()
        .to_string();
    if declaring_module != expected_module {
        return Err(CoreError::Validation(format!(
            "declaration_ownership_mismatch: declared in '{declaring_module}', expected '{expected_module}'"
        )));
    }
    let universe_params =
        parse_csv_sorted_unique(extract_line_field(block, "===UNIVERSE_PARAMS===")?);
    let mods_raw = extract_line_field(block, "===IMPORTED_MODULES===")?;
    let axioms = parse_csv_sorted_unique(extract_line_field(block, "===AXIOMS===")?);
    for ax in &axioms {
        if !STANDARD_AXIOMS.contains(&ax.as_str()) {
            return Err(CoreError::Validation(format!(
                "declaration_axiom_disallowed: declaration depends on disallowed axiom '{ax}'"
            )));
        }
    }
    let axiom_check_status = if axioms.is_empty() {
        "passed_zero_axioms".to_string()
    } else {
        "passed_standard".to_string()
    };
    let dependency_declarations =
        parse_csv_sorted_unique(extract_line_field(block, "===DIRECT_DEPS===")?);
    let transitive_dependencies =
        parse_csv_sorted_unique(extract_line_field(block, "===TRANSITIVE_DEPS===")?);

    let mut saw_target = false;
    let mut dep_env_entries: Vec<(String, String, String)> = Vec::new();
    let mut mathlib_imports_set = BTreeSet::new();
    let mut seen_mods = BTreeSet::new();
    for token in mods_raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some((scope, mod_name)) = token.split_once(':') else {
            return Err(CoreError::Validation(format!(
                "declaration_inspect_invalid: malformed imported module entry '{token}'"
            )));
        };
        if !seen_mods.insert(token.to_string()) {
            continue;
        }
        if mod_name == "Mathlib" || mod_name.starts_with("Mathlib.") {
            mathlib_imports_set.insert(mod_name.to_string());
        }
        match scope {
            "target" => {
                if mod_name != expected_module || saw_target {
                    return Err(CoreError::Validation(format!(
                        "declaration_inspect_invalid: unexpected target module '{mod_name}'"
                    )));
                }
                saw_target = true;
                if let Some(entry) = dep_snapshot.modules.get(mod_name) {
                    dep_env_entries.push((
                        "target".to_string(),
                        mod_name.to_string(),
                        entry.olean_sha256.clone(),
                    ));
                    for (sfx, comp) in &entry.companions {
                        dep_env_entries.push((
                            "target_companion".to_string(),
                            format!("{mod_name}{sfx}"),
                            comp.sha256.clone(),
                        ));
                    }
                }
            }
            "project" => {
                let entry = dep_snapshot.modules.get(mod_name).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "declaration_dependency_drift: imported project module '{mod_name}' absent from immutable dependency snapshot"
                    ))
                })?;
                let full_path = dep_snapshot.guard.path().join(&entry.rel_olean_path);
                let live_sha = compute_sha256_hex(&read_regular_file(&full_path)?);
                if live_sha != entry.olean_sha256 {
                    return Err(CoreError::Validation(format!(
                        "evidence_toctou_mismatch: project module '{mod_name}' changed in immutable snapshot"
                    )));
                }
                dep_env_entries.push(("project".to_string(), mod_name.to_string(), live_sha));
                for (sfx, comp) in &entry.companions {
                    dep_env_entries.push((
                        "project_companion".to_string(),
                        format!("{mod_name}{sfx}"),
                        comp.sha256.clone(),
                    ));
                }
            }
            "sysroot" => {
                let (composite_sha, comp_pairs) =
                    compute_lean_sysroot_module_composite_digest(sysroot_lib, mod_name)?;
                dep_env_entries.push(("sysroot".to_string(), mod_name.to_string(), composite_sha));
                for (sfx, csha) in comp_pairs {
                    dep_env_entries.push((
                        "sysroot_companion".to_string(),
                        format!("{mod_name}{sfx}"),
                        csha,
                    ));
                }
            }
            other => {
                return Err(CoreError::Validation(format!(
                    "declaration_inspect_invalid: unsupported module scope '{other}'"
                )));
            }
        }
    }
    if !saw_target {
        return Err(CoreError::Validation(
            "declaration_inspect_invalid: target module absent from imported modules".into(),
        ));
    }
    let environment_digest =
        compute_lean_dependency_environment_digest(lean_program_sha256, &dep_env_entries);
    let type_begin = format!("===TYPE_BEGIN:{nonce}===\n");
    let type_end = format!("\n===TYPE_END:{nonce}===");
    let value_begin = format!("===VALUE_BEGIN:{nonce}===\n");
    let value_end = format!("\n===VALUE_END:{nonce}===");
    let closure_begin = format!("===CLOSURE_BEGIN:{nonce}===\n");
    let closure_end = format!("\n===CLOSURE_END:{nonce}===");
    let type_text = extract_delimited_section(block, &type_begin, &type_end)?;
    let value_text = extract_delimited_section(block, &value_begin, &value_end)?;
    let closure_text = extract_delimited_section(block, &closure_begin, &closure_end)?;
    let lp_joined = universe_params.join(",");
    let type_digest = compute_domain_digest(
        b"exactory-lean-decl-type-v1\0",
        &[
            lean_program_sha256.as_bytes(),
            lp_joined.as_bytes(),
            type_text.as_bytes(),
        ],
    );
    let value_digest = compute_domain_digest(
        b"exactory-lean-decl-value-v1\0",
        &[
            lean_program_sha256.as_bytes(),
            decl_kind.as_bytes(),
            lp_joined.as_bytes(),
            value_text.as_bytes(),
        ],
    );
    let trans_joined = transitive_dependencies.join("\n");
    let dependency_closure_digest = compute_domain_digest(
        b"exactory-lean-decl-closure-v1\0",
        &[
            lean_program_sha256.as_bytes(),
            environment_digest.as_bytes(),
            trans_joined.as_bytes(),
            closure_text.as_bytes(),
        ],
    );
    Ok(ParsedDeclarationInspection {
        decl_kind,
        declaring_module,
        universe_params,
        type_digest,
        value_digest,
        dependency_closure_digest,
        dependency_declarations,
        transitive_dependencies,
        axioms,
        axiom_check_status,
        environment_digest,
        mathlib_imports: mathlib_imports_set.into_iter().collect(),
    })
}

struct StepTheoremLookup<'a> {
    attack_root: &'a Path,
    slug: &'a str,
    canon_det_root: &'a Path,
    step_dir: &'a str,
    module: &'a str,
    declaration: &'a str,
    staged_source_digests: &'a BTreeMap<String, String>,
    verifier_dir_opt: Option<&'a Path>,
}

fn find_matching_step_theorem_receipt_sha(lookup: &StepTheoremLookup<'_>) -> Option<String> {
    let StepTheoremLookup {
        attack_root,
        slug,
        canon_det_root,
        step_dir,
        module,
        declaration,
        staged_source_digests,
        verifier_dir_opt,
    } = *lookup;
    let (ptr, outcome) = verify_single_step_dir(
        Some(attack_root),
        Some(slug),
        canon_det_root,
        step_dir,
        verifier_dir_opt,
    )
    .ok()?;
    let reg = outcome.registry_record.as_ref()?;
    if reg.get("verifier_standing").and_then(Value::as_str)
        != Some(STEP_VERIFIER_STANDING_PRODUCTION)
        || reg.get("kind").and_then(Value::as_str) != Some("lean")
        || reg.get("status").and_then(Value::as_str) != Some("pass")
        || reg.get("exit_code").and_then(Value::as_i64) != Some(0)
    {
        return None;
    }
    let ax_ok = reg
        .get("axiom_check_status")
        .and_then(Value::as_str)
        .is_some_and(|s| matches!(s, "passed_zero_axioms" | "passed_standard"));
    if !ax_ok {
        return None;
    }
    let ft = reg.get("formal_target")?;
    if ft.get("module").and_then(Value::as_str) != Some(module)
        || ft.get("declaration").and_then(Value::as_str) != Some(declaration)
    {
        return None;
    }
    let rec_sources = reg.get("lean_source_digests")?.as_object()?;
    if rec_sources.len() != staged_source_digests.len() {
        return None;
    }
    for (k, v) in staged_source_digests {
        if rec_sources.get(k).and_then(Value::as_str) != Some(v.as_str()) {
            return None;
        }
    }
    ptr.receipt_sha256
}

fn write_verified_declaration_record(
    attack_root: &Path,
    canon_attack_root: &str,
    receipt_sha256: &str,
    core_record: &Value,
    verifier_dir_opt: Option<&Path>,
    is_production: bool,
) -> CoreResult<Value> {
    let base_verifier_dir = validate_verifier_authority_dir(
        verifier_dir_opt,
        &[attack_root, Path::new(canon_attack_root)],
        true,
    )?
    .ok_or_else(|| {
        CoreError::Validation(
            "declaration_verifier_unauthenticated: failed to resolve verifier authority directory"
                .into(),
        )
    })?;
    let (authority_dir, mac_domain) = if is_production {
        (base_verifier_dir, DECLARATION_MAC_DOMAIN_PRODUCTION)
    } else {
        let sim_dir = base_verifier_dir.join(VERIFIER_SIMULATED_SUBDIR_NAME);
        ensure_private_dir(&sim_dir)?;
        verify_private_owned_dir_metadata(&sim_dir, "simulated verifier authority directory")?;
        (sim_dir, DECLARATION_MAC_DOMAIN_SIMULATED)
    };
    let key = load_or_init_verifier_key(&authority_dir, true)?.ok_or_else(|| {
        CoreError::Validation(
            "declaration_verifier_unauthenticated: failed to initialize verifier signing key"
                .into(),
        )
    })?;
    let mac_hex = compute_step_verification_mac_hex_with_domain(&key, mac_domain, core_record)?;
    let mut signed_obj = core_record.as_object().cloned().unwrap_or_default();
    signed_obj.insert(
        "receipt_sha256".into(),
        Value::String(receipt_sha256.to_string()),
    );
    signed_obj.insert("issuance_mac_sha256".into(), Value::String(mac_hex));
    let signed_record = Value::Object(signed_obj);

    let ledger_dir = authority_dir.join(VERIFIED_DECLARATIONS_DIR_NAME);
    let ledger_key = compute_declaration_ledger_key(canon_attack_root, receipt_sha256)?;
    write_readonly_authenticated_json(&ledger_dir, &format!("{ledger_key}.json"), &signed_record)?;

    let search_dir = attack_root.join(".search");
    match fs::symlink_metadata(&search_dir) {
        Ok(search_meta) => {
            if search_meta.file_type().is_symlink() || !search_meta.is_dir() {
                return Err(CoreError::Validation(
                    "declaration_receipt_invalid: .search directory is not a confined directory"
                        .into(),
                ));
            }
            let reg_dir = search_dir.join(VERIFIED_DECLARATIONS_DIR_NAME);
            write_readonly_authenticated_json(
                &reg_dir,
                &format!("{receipt_sha256}.json"),
                &signed_record,
            )?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(CoreError::format_io(&search_dir, err)),
    }
    Ok(signed_record)
}

pub async fn verify_lean_declaration(
    attack_root: &Path,
    slug: &str,
    step_dir: &str,
    module: &str,
    declaration: &str,
) -> CoreResult<Value> {
    verify_lean_declaration_in_verifier_dir(attack_root, slug, step_dir, module, declaration, None)
        .await
}

pub async fn verify_lean_declaration_in_verifier_dir(
    attack_root: &Path,
    slug: &str,
    step_dir: &str,
    module: &str,
    declaration: &str,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Value> {
    validate_slug(slug)?;
    if !is_valid_step_dir_name(step_dir) {
        return Err(CoreError::Usage(format!("invalid step_dir '{step_dir}'")));
    }
    let module = validate_lean_module_name(module)?;
    let declaration = validate_lean_declaration_name(declaration)?;
    let slug_dir = attack_root.join(slug);
    if !is_regular_dir(&slug_dir) {
        return Err(CoreError::Usage(format!(
            "attack directory does not exist: {}",
            slug_dir.display()
        )));
    }
    let canon_det_root =
        canonicalize_deterministic_root(&slug_dir).map_err(map_missing_step_dir_to_usage)?;
    let dir = canonicalize_confined_step_dir(&canon_det_root, step_dir)
        .map_err(map_missing_step_dir_to_usage)?;
    let (verifier_bin_path, verifier_bin_sha) = resolve_verifier_binary_identity()?;

    let existing_verifier_dir =
        validate_verifier_authority_dir(verifier_dir_opt, &[attack_root, &slug_dir, &dir], false)?;
    let raw_verifier_path = match verifier_dir_opt {
        Some(explicit) => explicit.to_path_buf(),
        None => resolve_default_verifier_state_dir()?,
    };
    let effective_verifier_path = existing_verifier_dir
        .clone()
        .unwrap_or_else(|| canonicalize_best_effort(&raw_verifier_path));

    let mut private_tmp_guard = create_exclusive_private_temp_dir("exactory-decl-tmp")?;
    let mut immutable_input_guard = create_exclusive_immutable_temp_dir("exactory-decl-input")?;
    let empty_mask_guard = create_exclusive_private_temp_dir("exactory-decl-mask")?;
    let sandbox = match probe_and_build_verifier_sandbox(
        &effective_verifier_path,
        &raw_verifier_path,
        attack_root,
        &dir,
        private_tmp_guard.path(),
        immutable_input_guard.path(),
        empty_mask_guard.path(),
    )
    .await?
    {
        Some(sb) => sb,
        None => {
            return Err(CoreError::Validation(
                "evidence_verifier_sandbox_unavailable: OS filesystem sandbox unavailable or failed isolation self-test; refusing declaration verification".into(),
            ));
        }
    };
    let sandbox_backend = sandbox.backend;

    let canon_verifier_dir =
        validate_verifier_authority_dir(verifier_dir_opt, &[attack_root, &slug_dir, &dir], true)?
            .ok_or_else(|| {
            CoreError::Validation(
            "declaration_verifier_unauthenticated: failed to resolve verifier authority directory"
                .into(),
        )
        })?;
    let step_locks_root = canon_verifier_dir.join(VERIFIER_STEP_LOCKS_DIR_NAME);
    ensure_private_dir(&step_locks_root)?;
    let step_lock_key = compute_sha256_hex(dir.to_string_lossy().as_bytes());
    let step_lock_path = step_locks_root.join(format!("decl-{step_lock_key}.lock"));
    let _step_lock_file =
        tokio::task::spawn_blocking(move || open_verifier_lock_file(&step_lock_path))
            .await
            .map_err(|e| CoreError::Validation(format!("verifier lock task failed: {e}")))??;

    let pre_source_digests = collect_confined_lean_source_digests(&dir)?;
    let (lean_file_path, lean_file_sha256) =
        resolve_declaration_source_file(&module, &pre_source_digests)?;
    let lean_toolchain_file = dir.join("lean-toolchain");
    let lean_toolchain_from_file = if fs::symlink_metadata(&lean_toolchain_file)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file())
    {
        let tc_bytes = read_confined_regular_file(&dir, &lean_toolchain_file, "lean-toolchain")?;
        let tc_str = String::from_utf8_lossy(&tc_bytes).trim().to_string();
        (!tc_str.is_empty()).then_some(tc_str)
    } else {
        None
    };

    let prod = resolve_production_lake_executable(attack_root, &dir, Some(&sandbox)).await?;
    let lean_toolchain = match lean_toolchain_from_file {
        Some(tc_str) => {
            let file_ver = extract_lean_semver_triple(&tc_str);
            let prod_ver = extract_lean_semver_triple(&prod.lean_version);
            if file_ver.is_none() || prod_ver.is_none() || file_ver != prod_ver {
                return Err(CoreError::Validation(format!(
                    "declaration_toolchain_mismatch: lean-toolchain '{tc_str}' disagrees with resolved Lean version '{}'",
                    prod.lean_version
                )));
            }
            tc_str
        }
        None => prod.lean_version.clone(),
    };
    if lean_toolchain.trim().is_empty() {
        return Err(CoreError::Validation(
            "declaration_toolchain_missing: cannot resolve lean_toolchain".into(),
        ));
    }

    let check_salt = RandomState::new().hash_one((
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
        slug,
        step_dir,
        &module,
        &declaration,
    ));
    let inspector_file_name = format!("exactory_decl_inspect_{check_salt:016x}.lean");
    let inspector_path = immutable_input_guard.path().join(&inspector_file_name);
    let inspector_path_str = inspector_path.display().to_string();
    let inspector_sha = compute_sha256_hex(LEAN_DECLARATION_INSPECTOR_SRC.as_bytes());
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut f = opts
            .open(&inspector_path)
            .map_err(|e| CoreError::format_io(&inspector_path, e))?;
        io::Write::write_all(&mut f, LEAN_DECLARATION_INSPECTOR_SRC.as_bytes())
            .map_err(|e| CoreError::format_io(&inspector_path, e))?;
        f.sync_all()
            .map_err(|e| CoreError::format_io(&inspector_path, e))?;
        freeze_regular_file_nofollow(&inspector_path)?;
    }
    immutable_input_guard.freeze_root_readonly()?;
    let read_id = |p: &Path| -> CoreResult<(u64, u64)> {
        let meta = fs::symlink_metadata(p).map_err(|e| CoreError::format_io(p, e))?;
        #[cfg(unix)]
        let id = (meta.dev(), meta.ino());
        #[cfg(not(unix))]
        let id = (0u64, 0u64);
        Ok(id)
    };
    let pre_inspector_id = read_id(&inspector_path)?;

    let clean_build_dir = sandbox
        .private_tmp_dir
        .join(format!("decl-build-{check_salt:016x}"));
    let freeze_root = private_tmp_guard.path().to_path_buf();
    let freeze_root_id = private_tmp_guard.root_identity_opt();
    let staged_build = stage_clean_lean_build_dir(
        &dir,
        &clean_build_dir,
        &freeze_root,
        freeze_root_id,
        &mut private_tmp_guard.frozen_dirs,
    )?;
    if staged_build.staged_digests != pre_source_digests {
        return Err(CoreError::Validation(
            "evidence_toctou_mismatch: Lean staged source bytes disagreed with initial snapshot"
                .into(),
        ));
    }
    let canon_clean_build = fs::canonicalize(&clean_build_dir)
        .map_err(|e| CoreError::format_io(&clean_build_dir, e))?;
    let build_sandbox = configure_lean_build_sandbox(
        &sandbox,
        &canon_clean_build,
        &staged_build.build_output_writable_dirs,
    );
    let build_out = run_sanitized_step_with_path_and_sandbox(
        &prod.program_path,
        &["build", &module],
        &canon_clean_build,
        Some(&prod.safe_path),
        Some(&build_sandbox),
    )
    .await?;
    if !is_clean_zero_exit(&build_out) {
        return Err(CoreError::Validation(format!(
            "declaration_build_failed: lake build {module} failed (exit {})",
            build_out.exit_code
        )));
    }

    let mut sysroot_path = Path::new(&prod.lean_program_path)
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "verifier_toolchain_untrusted: cannot derive Lean sysroot from '{}'",
                prod.lean_program_path
            ))
        })?;
    if !sysroot_path.join("lib").join("lean").is_dir() {
        let prefix_out = run_sanitized_step_with_path_and_sandbox(
            &prod.lean_program_path,
            &["--print-prefix"],
            immutable_input_guard.path(),
            Some(&prod.safe_path),
            Some(&sandbox),
        )
        .await?;
        let prefix_str = String::from_utf8_lossy(&prefix_out.stdout)
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_string();
        if !is_clean_zero_exit(&prefix_out) || prefix_str.is_empty() {
            return Err(CoreError::Validation(
                "verifier_toolchain_untrusted: failed to resolve Lean sysroot prefix".into(),
            ));
        }
        sysroot_path = PathBuf::from(prefix_str);
    }
    let sysroot_lib = fs::canonicalize(sysroot_path.join("lib").join("lean")).map_err(|e| {
        CoreError::Validation(format!(
            "verifier_toolchain_untrusted: cannot canonicalize Lean sysroot lib/lean: {e}"
        ))
    })?;

    let dep_snapshot = snapshot_confined_lean_dependency_env(&canon_clean_build, &sysroot_lib)?;
    let target_mod_entry = dep_snapshot.modules.get(&module).ok_or_else(|| {
        CoreError::Validation(format!(
            "declaration_module_missing: built module '{module}' absent from dependency snapshot"
        ))
    })?;
    let mut olean_immutable_guard = create_exclusive_immutable_temp_dir("exactory-decl-olean-")?;
    let target_olean_dst = olean_immutable_guard
        .path()
        .join(&target_mod_entry.rel_olean_path);
    if let Some(parent) = target_olean_dst.parent() {
        fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
    }
    let target_olean_src = dep_snapshot
        .guard
        .path()
        .join(&target_mod_entry.rel_olean_path);
    fs::write(&target_olean_dst, read_regular_file(&target_olean_src)?)
        .map_err(|e| CoreError::format_io(&target_olean_dst, e))?;
    for comp in target_mod_entry.companions.values() {
        let csrc = dep_snapshot.guard.path().join(&comp.rel_path);
        let cdst = olean_immutable_guard.path().join(&comp.rel_path);
        if let Some(parent) = cdst.parent() {
            fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
        }
        fs::write(&cdst, read_regular_file(&csrc)?).map_err(|e| CoreError::format_io(&cdst, e))?;
    }
    olean_immutable_guard.freeze_tree_readonly()?;

    let lean_path_os =
        std::env::join_paths([dep_snapshot.guard.path(), &sysroot_lib]).map_err(|e| {
            CoreError::Validation(format!(
                "verifier_toolchain_untrusted: failed to assemble LEAN_PATH: {e}"
            ))
        })?;
    let lean_path_str = lean_path_os.into_string().map_err(|_| {
        CoreError::Validation("verifier_toolchain_untrusted: non-UTF-8 LEAN_PATH".into())
    })?;
    let inspect_nonce = format!(
        "{:016x}",
        RandomState::new().hash_one((std::process::id(), check_salt, &module, &declaration))
    );
    let sysroot_str = sysroot_path.display().to_string();
    let olean_dir_str = olean_immutable_guard.path().display().to_string();
    let dep_dir_str = dep_snapshot.guard.path().display().to_string();
    let inspect_out = run_sanitized_step_with_env_and_sandbox(
        &prod.lean_program_path,
        &[
            "--run",
            &inspector_path_str,
            &module,
            &declaration,
            &sysroot_str,
            &olean_dir_str,
            &dep_dir_str,
            &inspect_nonce,
        ],
        olean_immutable_guard.path(),
        Some(&prod.safe_path),
        Some(&[("LEAN_PATH", lean_path_str.as_str())]),
        Some(&sandbox),
    )
    .await?;

    // TOCTOU verification on inspector, dependency snapshot, binaries, and sources.
    verify_lean_dependency_snapshot_intact(&dep_snapshot)?;
    let post_meta = fs::symlink_metadata(&inspector_path)
        .map_err(|e| CoreError::format_io(&inspector_path, e))?;
    if post_meta.file_type().is_symlink()
        || !post_meta.file_type().is_file()
        || read_id(&inspector_path)? != pre_inspector_id
        || compute_sha256_hex(&read_regular_file(&inspector_path)?) != inspector_sha
    {
        return Err(CoreError::Validation(
            "evidence_toctou_mismatch: declaration inspector changed during verification".into(),
        ));
    }
    if compute_sha256_hex(&read_regular_file(Path::new(&prod.program_path))?) != prod.program_sha256
        || compute_sha256_hex(&read_regular_file(Path::new(&prod.lean_program_path))?)
            != prod.lean_program_sha256
    {
        return Err(CoreError::Validation(
            "evidence_toctou_mismatch: Lean/Lake executable digest changed during verification"
                .into(),
        ));
    }
    verify_staged_lean_build_sources_unchanged(
        &canon_clean_build,
        &staged_build.staged_digests,
        staged_build.synthesized_manifest_digest.as_deref(),
    )?;
    let post_source_digests = collect_confined_lean_source_digests(&dir)?;
    if post_source_digests != staged_build.staged_digests {
        return Err(CoreError::Validation(
            "evidence_toctou_mismatch: Lean project sources changed during declaration verification"
                .into(),
        ));
    }

    let inspect_stderr = String::from_utf8_lossy(&inspect_out.stderr);
    if !is_clean_zero_exit(&inspect_out)
        || has_lean_stderr_error(&inspect_out.stderr)
        || !inspect_stderr.trim().is_empty()
    {
        let detail = inspect_stderr.trim();
        return Err(CoreError::Validation(format!(
            "declaration_verification_rejected: {detail}"
        )));
    }
    let inspect_stdout = String::from_utf8_lossy(&inspect_out.stdout);
    let parsed = parse_declaration_inspection_output(
        &inspect_stdout,
        &inspect_nonce,
        &module,
        &prod.lean_program_sha256,
        &dep_snapshot,
        &sysroot_lib,
    )?;
    let mathlib_commit =
        resolve_mathlib_commit(&parsed.mathlib_imports, &dir, &staged_build.staged_digests)?;

    let theorem_receipt_sha256 = if parsed.decl_kind == "theorem" {
        find_matching_step_theorem_receipt_sha(&StepTheoremLookup {
            attack_root,
            slug,
            canon_det_root: &canon_det_root,
            step_dir,
            module: &module,
            declaration: &declaration,
            staged_source_digests: &staged_build.staged_digests,
            verifier_dir_opt,
        })
    } else {
        None
    };

    let canon_attack_root = fs::canonicalize(attack_root)
        .unwrap_or_else(|_| attack_root.to_path_buf())
        .display()
        .to_string();
    let execution_id = generate_declaration_execution_id(slug, step_dir, &declaration);
    let core_record = json!({
        "schema_version": DECLARATION_RECEIPT_SCHEMA_VERSION,
        "protocol": LEAN_DECLARATION_RECEIPT_PROTOCOL_V1,
        "execution_id": execution_id,
        "verifier_standing": STEP_VERIFIER_STANDING_PRODUCTION,
        "verifier_isolation": VERIFIER_ISOLATION_OS_SANDBOX,
        "sandbox_backend": sandbox_backend,
        "verifier_binary": verifier_bin_path,
        "verifier_binary_sha256": verifier_bin_sha,
        "attack_root_canonical": canon_attack_root,
        "slug": slug,
        "step": step_dir,
        "module": module,
        "declaration_name": declaration,
        "decl_kind": parsed.decl_kind,
        "declaring_module": parsed.declaring_module,
        "lean_file": {
            "path": lean_file_path,
            "sha256": lean_file_sha256,
        },
        "universe_params": parsed.universe_params,
        "type_digest": parsed.type_digest,
        "value_digest": parsed.value_digest,
        "dependency_closure_digest": parsed.dependency_closure_digest,
        "dependency_declarations": parsed.dependency_declarations,
        "transitive_dependencies": parsed.transitive_dependencies,
        "axioms": parsed.axioms,
        "axiom_check_status": parsed.axiom_check_status,
        "lean_toolchain": lean_toolchain,
        "lean_program_sha256": prod.lean_program_sha256,
        "environment_digest": parsed.environment_digest,
        "mathlib_commit": mathlib_commit,
        "mathlib_imports": parsed.mathlib_imports,
        "theorem_receipt_sha256": theorem_receipt_sha256,
        "lean_source_digests": staged_build.staged_digests,
    });
    let receipt_sha256 = compute_canonical_digest(&core_record)?;
    write_verified_declaration_record(
        attack_root,
        &canon_attack_root,
        &receipt_sha256,
        &core_record,
        verifier_dir_opt,
        true,
    )
}

pub(crate) fn verify_authenticated_declaration_record(
    record: &Value,
    expected_attack_root_canon: &str,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<()> {
    let core = extract_signed_declaration_core(record)?;
    if core.get("schema_version").and_then(Value::as_u64)
        != Some(DECLARATION_RECEIPT_SCHEMA_VERSION)
        || core.get("protocol").and_then(Value::as_str)
            != Some(LEAN_DECLARATION_RECEIPT_PROTOCOL_V1)
    {
        return Err(CoreError::Validation(
            "declaration_receipt_invalid: unexpected schema_version or protocol".into(),
        ));
    }
    let standing = core
        .get("verifier_standing")
        .and_then(Value::as_str)
        .unwrap_or("");
    if standing != STEP_VERIFIER_STANDING_PRODUCTION {
        return Err(CoreError::Validation(format!(
            "declaration_verifier_non_production: standing '{standing}' is not '{STEP_VERIFIER_STANDING_PRODUCTION}'"
        )));
    }
    let rec_root = core
        .get("attack_root_canonical")
        .and_then(Value::as_str)
        .unwrap_or("");
    if rec_root != expected_attack_root_canon {
        return Err(CoreError::Validation(format!(
            "declaration_receipt_mismatch: attack_root '{rec_root}' disagrees with '{expected_attack_root_canon}'"
        )));
    }
    let computed_sha = compute_canonical_digest(&core)?;
    let recorded_sha = record
        .get("receipt_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation("declaration_receipt_invalid: missing receipt_sha256".into())
        })?;
    validate_sha256_hex(recorded_sha)?;
    if computed_sha != recorded_sha {
        return Err(CoreError::Validation(format!(
            "declaration_receipt_mismatch: receipt_sha256 '{recorded_sha}' disagrees with computed '{computed_sha}'"
        )));
    }
    let mac_hex = record
        .get("issuance_mac_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(
                "declaration_verifier_unauthenticated: missing issuance_mac_sha256".into(),
            )
        })?;
    validate_sha256_hex(mac_hex)?;
    let mac_bytes = hex::decode(mac_hex).map_err(|_| {
        CoreError::Validation(
            "declaration_verifier_unauthenticated: invalid issuance_mac_sha256 hex".into(),
        )
    })?;
    let base_verifier_dir = validate_verifier_authority_dir(
        verifier_dir_opt,
        &[Path::new(expected_attack_root_canon)],
        false,
    )?
    .ok_or_else(|| {
        CoreError::Validation(
            "declaration_verifier_unauthenticated: verifier state directory is absent".into(),
        )
    })?;
    let (authority_dir, mac_domain) = (base_verifier_dir, DECLARATION_MAC_DOMAIN_PRODUCTION);
    let key = load_or_init_verifier_key(&authority_dir, false)?.ok_or_else(|| {
        CoreError::Validation("declaration_verifier_unauthenticated: verifier key is absent".into())
    })?;
    let canonical_core = encode_canonical_json(&core)?;
    let mut msg = Vec::with_capacity(mac_domain.len() + canonical_core.len());
    msg.extend_from_slice(mac_domain);
    msg.extend_from_slice(canonical_core.as_bytes());
    hmac::verify(&key, &msg, &mac_bytes).map_err(|_| {
        CoreError::Validation(
            "declaration_verifier_unauthenticated: issuance_mac_sha256 failed verification".into(),
        )
    })?;

    let ledger_dir = authority_dir.join(VERIFIED_DECLARATIONS_DIR_NAME);
    verify_private_owned_dir_metadata(&ledger_dir, "host declaration ledger directory")?;
    let canon_ledger_dir =
        fs::canonicalize(&ledger_dir).map_err(|e| CoreError::format_io(&ledger_dir, e))?;
    let ledger_key = compute_declaration_ledger_key(expected_attack_root_canon, recorded_sha)?;
    let ledger_file_name = format!("{ledger_key}.json");
    let ledger_path = canon_ledger_dir.join(&ledger_file_name);
    verify_private_owned_file_metadata(&ledger_path, "host declaration ledger entry")?;
    verify_declaration_single_link(&ledger_path, "host declaration ledger entry")?;
    let ledger_bytes =
        read_confined_regular_file(&canon_ledger_dir, &ledger_path, &ledger_file_name)?;
    let ledger_text = String::from_utf8(ledger_bytes).map_err(|e| {
        CoreError::Validation(format!(
            "declaration_receipt_invalid: host ledger entry invalid UTF-8: {e}"
        ))
    })?;
    let ledger_doc = parse_strict_json(&ledger_text, DEFAULT_JSON_MAX_DEPTH)?;
    let ledger_core = extract_signed_declaration_core(&ledger_doc)?;
    if encode_canonical_json(&ledger_core)? != canonical_core
        || ledger_doc
            .get("issuance_mac_sha256")
            .and_then(Value::as_str)
            != Some(mac_hex)
        || ledger_doc.get("receipt_sha256").and_then(Value::as_str) != Some(recorded_sha)
    {
        return Err(CoreError::Validation(format!(
            "declaration_receipt_mismatch: receipt '{recorded_sha}' disagrees with host declaration ledger"
        )));
    }
    Ok(())
}

/// Read-only loader for all authenticated production declaration receipts belonging to `(attack_root, slug)`.
/// Performs zero writes, zero key initialization, and validates live step source integrity.
pub fn load_authenticated_declaration_receipts_for_attack(
    attack_root: &Path,
    slug: &str,
    verifier_dir_opt: Option<&Path>,
) -> CoreResult<Vec<Value>> {
    validate_slug(slug)?;
    let canon_attack_root = fs::canonicalize(attack_root)
        .map_err(|e| CoreError::format_io(attack_root, e))?
        .display()
        .to_string();
    let Some(base_verifier_dir) = validate_verifier_authority_dir(
        verifier_dir_opt,
        &[attack_root, Path::new(&canon_attack_root)],
        false,
    )?
    else {
        return Ok(Vec::new());
    };
    let ledger_dir = base_verifier_dir.join(VERIFIED_DECLARATIONS_DIR_NAME);
    let ledger_meta = match fs::symlink_metadata(&ledger_dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(CoreError::format_io(&ledger_dir, err)),
    };
    if ledger_meta.file_type().is_symlink() || !ledger_meta.is_dir() {
        return Err(CoreError::Validation(
            "declaration_verifier_untrusted_dir: verified-declarations is not a regular directory"
                .into(),
        ));
    }
    verify_private_owned_dir_metadata(&ledger_dir, "host declaration ledger directory")?;
    let canon_ledger_dir =
        fs::canonicalize(&ledger_dir).map_err(|e| CoreError::format_io(&ledger_dir, e))?;
    let mut entries: Vec<_> = fs::read_dir(&canon_ledger_dir)
        .map_err(|e| CoreError::format_io(&canon_ledger_dir, e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CoreError::format_io(&canon_ledger_dir, e))?;
    entries.sort_by_key(|e| e.file_name());
    let mut records = Vec::new();
    let mut by_sha: BTreeMap<String, Value> = BTreeMap::new();
    let attack_dir = attack_root.join(slug);
    for entry in entries {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !name.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        verify_private_owned_file_metadata(&path, "host declaration ledger entry")?;
        verify_declaration_single_link(&path, "host declaration ledger entry")?;
        let bytes = read_confined_regular_file(&canon_ledger_dir, &path, name)?;
        let text = String::from_utf8(bytes).map_err(|e| {
            CoreError::Validation(format!(
                "declaration_receipt_invalid: ledger entry '{name}' invalid UTF-8: {e}"
            ))
        })?;
        let doc = parse_strict_json(&text, DEFAULT_JSON_MAX_DEPTH)?;
        if doc.get("attack_root_canonical").and_then(Value::as_str)
            != Some(canon_attack_root.as_str())
            || doc.get("slug").and_then(Value::as_str) != Some(slug)
        {
            continue;
        }
        verify_authenticated_declaration_record(&doc, &canon_attack_root, verifier_dir_opt)?;
        // Validate live step source inventory and lean_file integrity read-only.
        let step_name = doc.get("step").and_then(Value::as_str).ok_or_else(|| {
            CoreError::Validation("declaration_receipt_invalid: missing step".into())
        })?;
        let canon_det_root = canonicalize_deterministic_root(&attack_dir)?;
        let canon_step = canonicalize_confined_step_dir(&canon_det_root, step_name)?;
        let live_sources = collect_confined_lean_source_digests(&canon_step)?;
        let rec_sources = doc
            .get("lean_source_digests")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                CoreError::Validation(
                    "declaration_receipt_invalid: missing lean_source_digests".into(),
                )
            })?;
        let mut expected_sources = BTreeMap::new();
        for (k, v) in rec_sources {
            let sha = v.as_str().ok_or_else(|| {
                CoreError::Validation(
                    "declaration_receipt_invalid: lean_source_digests value must be string".into(),
                )
            })?;
            validate_sha256_hex(sha)?;
            expected_sources.insert(k.clone(), sha.to_string());
        }
        if live_sources != expected_sources {
            return Err(CoreError::Validation(format!(
                "declaration_source_drift: step '{step_name}' Lean sources drifted since declaration receipt"
            )));
        }
        let lean_file_rel = doc
            .pointer("/lean_file/path")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation("declaration_receipt_invalid: missing lean_file.path".into())
            })?;
        let lean_file_sha = doc
            .pointer("/lean_file/sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(
                    "declaration_receipt_invalid: missing lean_file.sha256".into(),
                )
            })?;
        if live_sources.get(lean_file_rel).map(String::as_str) != Some(lean_file_sha) {
            return Err(CoreError::Validation(format!(
                "declaration_source_drift: lean_file '{lean_file_rel}' drifted since declaration receipt"
            )));
        }
        let rsha = doc
            .get("receipt_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation("declaration_receipt_invalid: missing receipt_sha256".into())
            })?
            .to_string();
        by_sha.insert(rsha, doc.clone());
        records.push(doc);
    }

    // Cross-check optional <attack_root>/.search/verified-declarations mirror read-only.
    let mirror_dir = attack_root
        .join(".search")
        .join(VERIFIED_DECLARATIONS_DIR_NAME);
    if let Ok(meta) = fs::symlink_metadata(&mirror_dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(CoreError::Validation(
                "declaration_receipt_invalid: .search/verified-declarations is not a confined directory"
                    .into(),
            ));
        }
        let canon_mirror =
            fs::canonicalize(&mirror_dir).map_err(|e| CoreError::format_io(&mirror_dir, e))?;
        for entry in
            fs::read_dir(&canon_mirror).map_err(|e| CoreError::format_io(&canon_mirror, e))?
        {
            let entry = entry.map_err(|e| CoreError::format_io(&canon_mirror, e))?;
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if !name.ends_with(".json") {
                continue;
            }
            let entry_path = entry.path();
            verify_declaration_single_link(&entry_path, "declaration mirror entry")?;
            let bytes = read_confined_regular_file(&canon_mirror, &entry_path, name)?;
            let text = String::from_utf8(bytes).map_err(|e| {
                CoreError::Validation(format!(
                    "declaration_receipt_invalid: mirror '{name}' invalid UTF-8: {e}"
                ))
            })?;
            let doc = parse_strict_json(&text, DEFAULT_JSON_MAX_DEPTH)?;
            let rsha = doc
                .get("receipt_sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Validation(
                        "declaration_receipt_invalid: mirror missing receipt_sha256".into(),
                    )
                })?;
            validate_sha256_hex(rsha)?;
            if name != format!("{rsha}.json") {
                return Err(CoreError::Validation(format!(
                    "declaration_receipt_mismatch: mirror filename '{name}' disagrees with receipt_sha256 '{rsha}'"
                )));
            }
            if doc.get("attack_root_canonical").and_then(Value::as_str)
                != Some(canon_attack_root.as_str())
            {
                return Err(CoreError::Validation(format!(
                    "declaration_receipt_mismatch: mirror '{name}' attack_root_canonical disagrees with '{canon_attack_root}'"
                )));
            }
            verify_authenticated_declaration_record(&doc, &canon_attack_root, verifier_dir_opt)?;
            if doc.get("slug").and_then(Value::as_str) != Some(slug) {
                continue;
            }
            let Some(host_doc) = by_sha.get(rsha) else {
                return Err(CoreError::Validation(format!(
                    "declaration_receipt_mismatch: mirror receipt '{rsha}' missing from host ledger"
                )));
            };
            if encode_canonical_json(host_doc)? != encode_canonical_json(&doc)? {
                return Err(CoreError::Validation(format!(
                    "declaration_receipt_mismatch: mirror receipt '{rsha}' disagrees with host ledger"
                )));
            }
        }
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn extract_lean_semver_triple_parses_toolchain_and_version_banner() {
        assert_eq!(
            extract_lean_semver_triple("Lean (version 4.37.1, arm64-apple-darwin24.6.0, Release)"),
            Some((4, 37, 1))
        );
        assert_eq!(
            extract_lean_semver_triple("leanprover/lean4:v4.37.0"),
            Some((4, 37, 0))
        );
        assert_eq!(extract_lean_semver_triple("4.37.0-rc1"), Some((4, 37, 0)));
        assert_eq!(extract_lean_semver_triple("invalid"), None);
    }

    #[test]
    fn read_mathlib_git_head_checks_detached_and_symbolic_refs() -> TestResult {
        let td = tempdir()?;
        assert_eq!(read_mathlib_git_head(td.path())?, None);

        let rev = "0123456789abcdef0123456789abcdef01234567";
        let git_dir = td.path().join(".lake/packages/mathlib/.git");
        fs::create_dir_all(git_dir.join("refs/heads"))?;
        fs::write(git_dir.join("HEAD"), format!("{rev}\n"))?;
        assert_eq!(read_mathlib_git_head(td.path())?, Some(rev.to_string()));

        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n")?;
        fs::write(git_dir.join("refs/heads/main"), format!("{rev}\n"))?;
        assert_eq!(read_mathlib_git_head(td.path())?, Some(rev.to_string()));

        fs::write(git_dir.join("HEAD"), "ref: refs/heads/../../evil\n")?;
        assert!(read_mathlib_git_head(td.path()).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn verify_declaration_single_link_rejects_hard_links() -> TestResult {
        let td = tempdir()?;
        let orig = td.path().join("orig.json");
        let link = td.path().join("link.json");
        fs::write(&orig, b"{}")?;
        verify_declaration_single_link(&orig, "test receipt")?;
        fs::hard_link(&orig, &link)?;
        assert!(verify_declaration_single_link(&orig, "test receipt").is_err());
        Ok(())
    }
}
