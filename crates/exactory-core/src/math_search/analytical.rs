//! Typed checkpoint evidence and byte-exact analytical review attachments.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    MAX_REVIEW_ARTIFACT_BYTES, StepEvidencePointer, is_valid_step_dir_name,
    parse_evidence_digests_field, require_obj,
};
use crate::error::{CoreError, CoreResult};
use crate::store::{SEALED_PROBE_MARKER_FILE_NAME, validate_sha256_hex};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalyticalArtifactRef {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointEvidence {
    Analytical(Vec<AnalyticalArtifactRef>),
    Deterministic(Vec<StepEvidencePointer>),
    LegacyDigestOnly(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedAnalyticalEvidence {
    pub schema_version: u64,
    pub checkpoint_sha256: String,
    pub claim_identity: String,
    pub entries: Vec<AnalyticalArtifactRef>,
}

/// The evidence standard must meet the effective policy of every consumer.
pub(crate) fn analytical_policy_allows(effective_policy: &str, kind: &str, standard: &str) -> bool {
    if !matches!(
        kind,
        "proof" | "counterexample" | "reduction" | "obstruction"
    ) {
        return false;
    }
    match effective_policy {
        "reviewed" => matches!(standard, "reviewed" | "certificate" | "lean-kernel"),
        "certificate" => {
            matches!(standard, "certificate" | "lean-kernel")
                || (standard == "reviewed" && matches!(kind, "reduction" | "obstruction"))
        }
        "lean-kernel" => standard == "lean-kernel",
        _ => false,
    }
}

const POINTER_FIELDS: [&str; 3] = [
    "analytical_artifacts",
    "evidence_artifacts",
    "evidence_pointers",
];

fn reject_derived_fields(spec: &Value) -> CoreResult<()> {
    for key in [
        "candidate",
        "result_candidate",
        "verified_analytical_evidence",
        "verified_step_evidence",
        "_verified_analytical_evidence",
        "_verified_step_evidence",
    ] {
        if spec.get(key).is_some() {
            return Err(CoreError::Validation(format!(
                "'{key}' is derived and cannot be supplied"
            )));
        }
    }
    Ok(())
}

fn validate_digest_set(digests: &[String]) -> CoreResult<BTreeSet<&str>> {
    if digests.is_empty() {
        return Err(CoreError::Validation(
            "evidence_missing: expected nonempty evidence_digests".into(),
        ));
    }
    let mut unique = BTreeSet::new();
    for digest in digests {
        validate_sha256_hex(digest)?;
        if !unique.insert(digest.as_str()) {
            return Err(CoreError::Validation("duplicate evidence digest".into()));
        }
    }
    Ok(unique)
}

// Removing each digest once rejects both duplicate bindings and unexpected hashes.
fn validate_coverage<'a>(
    digests: &[String],
    bindings: impl Iterator<Item = (&'a str, &'a str)>,
) -> CoreResult<()> {
    let mut remaining = validate_digest_set(digests)?;
    let mut paths = BTreeSet::new();
    for (path, digest) in bindings {
        if !paths.insert(path) {
            return Err(CoreError::Validation(format!(
                "duplicate evidence path '{path}'"
            )));
        }
        if !remaining.remove(digest) {
            return Err(CoreError::Validation(format!(
                "duplicate or unexpected digest for '{path}'"
            )));
        }
    }
    if !remaining.is_empty() {
        return Err(CoreError::Validation(
            "evidence pointers do not cover all evidence_digests".into(),
        ));
    }
    Ok(())
}

fn is_reserved_component(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".search"
            | ".exactory"
            | ".sealed"
            | "sealed"
            | "verifier"
            | ".verifier"
            | "verified-steps"
            | "verifier-state"
            | "verifier-keys"
            | "verifier.lock"
            | "step-locks"
            | "verifier-key-v1.bin"
            | "check-unit.json"
    ) || lower.starts_with("verifier-key")
        || part.eq_ignore_ascii_case(SEALED_PROBE_MARKER_FILE_NAME)
}

fn is_reserved_relative_path(path: &str) -> bool {
    if path.split('/').any(is_reserved_component) {
        return true;
    }
    let framed = format!("/{}/", path.to_ascii_lowercase());
    framed.contains("/research/sources/sealed/") || framed.contains("/research/probes/")
}

pub(super) fn validate_analytical_refs(
    refs: &[AnalyticalArtifactRef],
    digests: &[String],
) -> CoreResult<()> {
    let mut remaining = MAX_REVIEW_ARTIFACT_BYTES;
    for entry in refs {
        // Path::components would silently discard empty and "." segments.
        for part in entry.path.split('/') {
            if matches!(part, "" | "." | "..")
                || part.contains(['\\', '\0'])
                || matches!(part.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', ..])
                || is_reserved_component(part)
            {
                return Err(CoreError::Validation(
                    "invalid or reserved relative analytical artifact path".into(),
                ));
            }
        }
        remaining = remaining.checked_sub(entry.size).ok_or_else(|| {
            CoreError::Validation("analytical evidence exceeds the 16 MiB aggregate limit".into())
        })?;
    }
    validate_coverage(
        digests,
        refs.iter()
            .map(|entry| (entry.path.as_str(), entry.sha256.as_str())),
    )
}

fn parse_step_pointers(raw: &Value, digests: &[String]) -> CoreResult<Vec<StepEvidencePointer>> {
    // The historical step deserializer ignores extra fields. Enforce its wire keys
    // here so a hybrid cannot silently lose its analytical side during replay.
    for item in raw.as_array().into_iter().flatten() {
        let obj = require_obj(item, "step evidence pointer")?;
        if obj.keys().any(|key| {
            !matches!(
                key.as_str(),
                "step_dir" | "result_sha256" | "log_sha256" | "receipt_sha256"
            )
        }) {
            return Err(CoreError::Validation(
                "mixed or unknown step evidence fields".into(),
            ));
        }
    }
    let steps = Vec::<StepEvidencePointer>::deserialize(raw)
        .map_err(|e| CoreError::Validation(format!("invalid step evidence: {e}")))?;
    for step in &steps {
        if !is_valid_step_dir_name(&step.step_dir)
            || step.step_dir.trim() != step.step_dir
            || step.step_dir.contains('\0')
        {
            return Err(CoreError::Validation("invalid evidence step_dir".into()));
        }
        validate_sha256_hex(&step.log_sha256)?;
        if let Some(receipt) = &step.receipt_sha256 {
            validate_sha256_hex(receipt)?;
        }
    }
    validate_coverage(
        digests,
        steps
            .iter()
            .map(|step| (step.step_dir.as_str(), step.result_sha256.as_str())),
    )?;
    Ok(steps)
}

fn parse_analytical_refs(raw: &Value) -> CoreResult<Vec<AnalyticalArtifactRef>> {
    if !raw
        .as_array()
        .is_some_and(|items| !items.is_empty() && items.iter().all(Value::is_object))
    {
        return Err(CoreError::Validation(
            "analytical_artifacts must be a nonempty array of objects".into(),
        ));
    }
    Vec::<AnalyticalArtifactRef>::deserialize(raw)
        .map_err(|e| CoreError::Validation(format!("invalid analytical_artifacts: {e}")))
}

/// Normalize public aliases while preserving the order of both arrays for replay.
pub(crate) fn parse_checkpoint_evidence_spec(
    spec: &Value,
) -> CoreResult<(CheckpointEvidence, Vec<String>)> {
    let obj = require_obj(spec, "checkpoint spec")?;
    reject_derived_fields(spec)?;
    let digests = match (obj.get("evidence_digests"), obj.get("evidence_digest")) {
        (Some(_), Some(_)) => {
            return Err(CoreError::Validation(
                "conflicting evidence digest fields".into(),
            ));
        }
        (None, Some(Value::String(digest))) => vec![digest.clone()],
        (None, Some(_)) => {
            return Err(CoreError::Validation(
                "evidence_digest must be a string".into(),
            ));
        }
        (plural, None) => parse_evidence_digests_field(plural)?,
    };

    let mut fields = POINTER_FIELDS
        .into_iter()
        .filter_map(|key| obj.get(key).map(|value| (key, value)));
    let field = fields.next();
    if fields.next().is_some() {
        return Err(CoreError::Validation(
            "conflicting evidence pointer fields".into(),
        ));
    }
    let evidence = match field {
        None => {
            if !digests.is_empty() || spec["kind"] != "hypothesis" {
                validate_digest_set(&digests)?;
            }
            CheckpointEvidence::LegacyDigestOnly(digests.clone())
        }
        Some((key, raw)) if key == "analytical_artifacts" || raw.pointer("/0/path").is_some() => {
            let refs = parse_analytical_refs(raw)?;
            validate_analytical_refs(&refs, &digests)?;
            CheckpointEvidence::Analytical(refs)
        }
        Some((_, raw)) => CheckpointEvidence::Deterministic(parse_step_pointers(raw, &digests)?),
    };
    Ok((evidence, digests))
}

#[cfg(unix)]
mod confined {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io;
    use std::path::{Component, Path};

    use rustix::fd::{AsFd, OwnedFd};
    use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, openat, statat};
    use rustix::io::Errno;

    use super::{SEALED_PROBE_MARKER_FILE_NAME, is_reserved_component};

    fn read_flags() -> OFlags {
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK
    }

    fn open_directory(parent: impl AsFd, name: &OsStr) -> io::Result<OwnedFd> {
        let dir = openat(
            parent,
            name,
            read_flags() | OFlags::DIRECTORY,
            Mode::empty(),
        )?;
        // Inspect the marker relative to the same directory we will traverse.
        match statat(
            &dir,
            SEALED_PROBE_MARKER_FILE_NAME,
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Err(Errno::NOENT) => Ok(dir),
            Err(err) => Err(err.into()),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "sealed directory",
            )),
        }
    }

    pub(super) fn open_root(attack_root: &Path) -> io::Result<OwnedFd> {
        // Opening the whole root with NOFOLLOW would only protect its last component.
        let absolute = std::path::absolute(attack_root)?;
        // Resolve only the system-owned macOS aliases. Every workspace
        // component still goes through descriptor-relative NOFOLLOW opens.
        #[cfg(target_os = "macos")]
        let absolute = {
            use std::os::unix::fs::MetadataExt;
            let mut physical = absolute.clone();
            for alias in ["var", "tmp", "etc"] {
                let link = Path::new("/").join(alias);
                if let Ok(tail) = absolute.strip_prefix(&link)
                    && std::fs::symlink_metadata(&link)?.uid() == 0
                    && std::fs::read_link(&link)? == Path::new("private").join(alias)
                {
                    physical = Path::new("/private").join(alias).join(tail);
                }
            }
            physical
        };
        let mut dir = open_directory(CWD, OsStr::new("/"))?;
        for part in absolute.components() {
            match part {
                Component::RootDir => continue,
                Component::Normal(name) if !name.to_str().is_some_and(is_reserved_component) => {
                    dir = open_directory(&dir, name)?;
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid attack root",
                    ));
                }
            }
        }
        Ok(dir)
    }

    pub(super) fn open_node(attack_root: &Path, slug: &str) -> io::Result<OwnedFd> {
        open_directory(open_root(attack_root)?, OsStr::new(slug))
    }

    pub(super) fn open_artifact(node: &OwnedFd, path: &str) -> io::Result<File> {
        let mut components = path.split('/');
        let leaf = components.next_back().ok_or(io::ErrorKind::InvalidInput)?;
        let mut dir = node.try_clone()?;
        for part in components {
            dir = open_directory(&dir, OsStr::new(part))?;
        }
        // Reject devices before opening them. The opened descriptor is checked
        // again before any read, including if the entry changed after statat.
        let stat = statat(&dir, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
        if !FileType::from_raw_mode(stat.st_mode).is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        let fd = openat(&dir, leaf, read_flags() | OFlags::NOCTTY, Mode::empty())?;
        Ok(File::from(fd))
    }
}

#[cfg(unix)]
fn read_verified_bytes(file: std::fs::File, entry: &AnalyticalArtifactRef) -> CoreResult<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    let path = Path::new(&entry.path);
    let meta = file.metadata().map_err(|e| CoreError::format_io(path, e))?;
    // Another link could name a sealed output or internal controller record.
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(CoreError::Validation(format!(
            "expected a regular file with a single link at '{}'",
            entry.path
        )));
    }
    if meta.len() != entry.size {
        return Err(CoreError::Validation(format!(
            "analytical evidence size mismatch for '{}': expected {} bytes, found {}",
            entry.path,
            entry.size,
            meta.len()
        )));
    }
    // A concurrent append must not turn the size check into an unbounded read.
    let mut bytes = Vec::new();
    file.take(entry.size + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| CoreError::format_io(path, e))?;
    if bytes.len() as u64 != entry.size
        || crate::fs_atomic::compute_sha256_hex(&bytes) != entry.sha256
    {
        return Err(CoreError::Validation(format!(
            "analytical evidence size or SHA-256 mismatch for '{}'",
            entry.path
        )));
    }
    Ok(bytes)
}

/// Verify one complete manifest under a single owning node descriptor.
pub(crate) fn verify_analytical_artifacts_confined(
    attack_root: &Path,
    slug: &str,
    refs: &[AnalyticalArtifactRef],
    expected_digests: &[String],
) -> CoreResult<Vec<(AnalyticalArtifactRef, Vec<u8>)>> {
    super::validate_slug(slug)?;
    validate_analytical_refs(refs, expected_digests)?;
    #[cfg(unix)]
    {
        let node = confined::open_node(attack_root, slug)
            .map_err(|e| CoreError::format_io(Path::new(slug), e))?;
        let base = attack_root.join(slug);
        let mut verified = Vec::with_capacity(refs.len());
        for entry in refs {
            let path = Path::new(&entry.path);
            let file = confined::open_artifact(&node, &entry.path)
                .map_err(|e| CoreError::format_io(path, e))?;
            // Also honor store-backed probe seals even if a marker is missing.
            // Only the descriptor above supplies bytes, never a path returned by the policy check.
            crate::store::reject_sealed_path_with_base(None, &base, path, "analytical evidence")?;
            verified.push((entry.clone(), read_verified_bytes(file, entry)?));
        }
        Ok(verified)
    }
    #[cfg(not(unix))]
    {
        let _ = attack_root;
        Err(CoreError::Validation(
            "descriptor-relative analytical evidence verification requires Unix".into(),
        ))
    }
}

pub(super) fn read_optional_review_bytes(
    root: &Path,
    path: &str,
    digest: &str,
    remaining: u64,
) -> CoreResult<Option<Vec<u8>>> {
    super::reassessment::validate_relative_path(path)?;
    if is_reserved_relative_path(path) {
        return Err(CoreError::Validation("Internal review input".into()));
    }
    crate::store::reject_sealed_path_with_base(None, root, Path::new("."), "review input")?;
    crate::store::reject_sealed_path_with_base(None, root, Path::new(path), "review input")?;
    #[cfg(unix)]
    {
        let dir = match confined::open_root(root) {
            Ok(dir) => dir,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(CoreError::format_io(&root.join(path), e)),
        };
        let file = match confined::open_artifact(&dir, path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(CoreError::format_io(&root.join(path), e)),
        };
        let size = file
            .metadata()
            .map_err(|e| CoreError::format_io(&root.join(path), e))?
            .len();
        if size == 0 || size > remaining {
            return Err(CoreError::Validation(
                "Empty or oversized review input".into(),
            ));
        }
        read_verified_bytes(
            file,
            &AnalyticalArtifactRef {
                path: path.into(),
                size,
                sha256: digest.into(),
            },
        )
        .map(Some)
    }
    #[cfg(not(unix))]
    {
        let _ = (root, digest, remaining);
        Err(CoreError::Validation(
            "Confined review inputs require Unix".into(),
        ))
    }
}

pub(super) fn read_review_bytes(
    root: &Path,
    path: &str,
    digest: &str,
    remaining: u64,
) -> CoreResult<Vec<u8>> {
    read_optional_review_bytes(root, path, digest, remaining)?.ok_or_else(|| {
        CoreError::format_io(
            &root.join(path),
            std::io::Error::new(std::io::ErrorKind::NotFound, "missing review input"),
        )
    })
}

pub(super) fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        output.push(ALPHABET[(first >> 2) as usize] as char);
        output.push(ALPHABET[((first & 3) << 4 | second >> 4) as usize] as char);
        output.push(if chunk.len() > 1 {
            ALPHABET[((second & 15) << 2 | third >> 6) as usize] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            ALPHABET[(third & 63) as usize] as char
        } else {
            '='
        });
    }
    output
}

pub(crate) fn export_analytical_evidence_attachments(
    attack_root: &Path,
    slug: &str,
    refs: &[AnalyticalArtifactRef],
) -> CoreResult<Value> {
    let digests: Vec<_> = refs.iter().map(|entry| entry.sha256.clone()).collect();
    let verified = verify_analytical_artifacts_confined(attack_root, slug, refs, &digests)?;
    let mut attachments = Vec::with_capacity(verified.len());
    for (entry, bytes) in verified {
        let (encoding, data) = match String::from_utf8(bytes) {
            Ok(text) => ("utf8", text),
            Err(err) => ("base64", encode_base64(err.as_bytes())),
        };
        let mut attachment =
            serde_json::to_value(entry).map_err(|e| CoreError::Json(e.to_string()))?;
        attachment["encoding"] = Value::String(encoding.into());
        attachment["data"] = Value::String(data);
        attachments.push(attachment);
    }
    Ok(Value::Array(attachments))
}

/// Recover a locator only for a reviewed, digest-only analytical candidate.
/// The caller retains responsibility for review standing and claim binding.
pub(crate) fn verify_legacy_digest_only_analytical_locator(
    attack_root: &Path,
    slug: &str,
    checkpoint: &Value,
    accept_spec: &Value,
) -> CoreResult<Vec<AnalyticalArtifactRef>> {
    if POINTER_FIELDS
        .iter()
        .any(|key| checkpoint.get(key).is_some())
        || checkpoint.get("evidence_digest").is_some()
    {
        return Err(CoreError::Validation(
            "legacy recovery requires a digest-only checkpoint".into(),
        ));
    }
    let candidate = checkpoint
        .get("result_candidate")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            CoreError::Validation(
                "legacy_checkpoint_recheckpoint_required: missing reviewed result_candidate".into(),
            )
        })?;
    if candidate.get("classification").and_then(Value::as_str) != Some("analytical")
        || accept_spec
            .get("classification")
            .is_some_and(|value| value != "analytical")
    {
        return Err(CoreError::Validation(
            "legacy recovery requires analytical classification".into(),
        ));
    }
    reject_derived_fields(accept_spec)?;
    for key in [
        "evidence_artifacts",
        "evidence_pointers",
        "evidence_digest",
        "evidence_digests",
    ] {
        if accept_spec.get(key).is_some() {
            return Err(CoreError::Validation(format!(
                "legacy analytical locator cannot override '{key}'"
            )));
        }
    }
    let digests = parse_evidence_digests_field(checkpoint.get("evidence_digests"))?;
    let refs = parse_analytical_refs(&accept_spec["analytical_artifacts"])?;
    verify_analytical_artifacts_confined(attack_root, slug, &refs, &digests)?;
    Ok(refs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn analytical_policy_matrix_distinguishes_closing_and_intermediate_results() {
        let standards = ["reviewed", "certificate", "lean-kernel", "unknown"];
        for (policy, closing, intermediate) in [
            (
                "reviewed",
                [true, true, true, false],
                [true, true, true, false],
            ),
            (
                "certificate",
                [false, true, true, false],
                [true, true, true, false],
            ),
            (
                "lean-kernel",
                [false, false, true, false],
                [false, false, true, false],
            ),
            ("unknown", [false; 4], [false; 4]),
        ] {
            for (i, standard) in standards.iter().enumerate() {
                for (kind, expected) in [
                    ("proof", closing[i]),
                    ("counterexample", closing[i]),
                    ("reduction", intermediate[i]),
                    ("obstruction", intermediate[i]),
                    ("hypothesis", false),
                    ("unknown", false),
                ] {
                    assert_eq!(
                        analytical_policy_allows(policy, kind, standard),
                        expected,
                        "{policy} {kind} {standard}"
                    );
                }
            }
        }
    }

    fn build_proof_ref(path: &str) -> AnalyticalArtifactRef {
        AnalyticalArtifactRef {
            path: path.into(),
            size: 3,
            sha256: ABC_SHA256.into(),
        }
    }

    fn build_step() -> StepEvidencePointer {
        StepEvidencePointer {
            step_dir: "step-1".into(),
            result_sha256: ABC_SHA256.into(),
            log_sha256: EMPTY_SHA256.into(),
            receipt_sha256: Some("d".repeat(64)),
        }
    }

    #[test]
    fn parses_both_families_and_aliases_without_inferring_from_classification() -> CoreResult<()> {
        let proof = build_proof_ref("proof/a.md");
        let step = build_step();
        for field in [
            "analytical_artifacts",
            "evidence_artifacts",
            "evidence_pointers",
        ] {
            let spec = json!({field: [proof], "evidence_digest": ABC_SHA256});
            assert_eq!(
                parse_checkpoint_evidence_spec(&spec)?,
                (
                    CheckpointEvidence::Analytical(vec![proof.clone()]),
                    vec![ABC_SHA256.into()]
                )
            );
        }
        for field in ["evidence_artifacts", "evidence_pointers"] {
            let spec = json!({field: [step], "classification": "analytical", "evidence_digests": [ABC_SHA256]});
            assert_eq!(
                parse_checkpoint_evidence_spec(&spec)?,
                (
                    CheckpointEvidence::Deterministic(vec![step.clone()]),
                    vec![ABC_SHA256.into()]
                )
            );
        }
        let digests = vec![ABC_SHA256.to_owned()];
        assert_eq!(
            parse_checkpoint_evidence_spec(&json!({"evidence_digest": ABC_SHA256}))?,
            (
                CheckpointEvidence::LegacyDigestOnly(digests.clone()),
                digests
            )
        );
        Ok(())
    }

    #[test]
    fn rejects_hybrid_mixed_and_duplicate_pointers() {
        let proof = build_proof_ref("proof/a.md");
        let step = build_step();
        let mut hybrid = json!(step);
        hybrid["path"] = json!("proof/a.md");
        for pointers in [
            json!([hybrid]),
            json!([proof, step]),
            json!([step, proof]),
            json!([proof, proof]),
            json!([step, step]),
            json!([proof, build_proof_ref("proof/b.md")]),
        ] {
            let spec = json!({"evidence_artifacts": pointers, "evidence_digests": [ABC_SHA256]});
            assert!(parse_checkpoint_evidence_spec(&spec).is_err(), "{spec}");
        }
    }

    #[test]
    fn rejects_reserved_fields_and_competing_aliases_even_when_null() {
        for field in [
            "candidate",
            "result_candidate",
            "verified_analytical_evidence",
            "verified_step_evidence",
        ] {
            let spec = json!({field: null, "evidence_digest": ABC_SHA256});
            assert!(parse_checkpoint_evidence_spec(&spec).is_err(), "{field}");
        }
        let proof = build_proof_ref("a");
        for (first, second) in [
            ("analytical_artifacts", "evidence_artifacts"),
            ("analytical_artifacts", "evidence_pointers"),
            ("evidence_artifacts", "evidence_pointers"),
        ] {
            let spec = json!({first: [proof], second: [proof], "evidence_digest": ABC_SHA256});
            assert!(parse_checkpoint_evidence_spec(&spec).is_err(), "{spec}");
        }
        assert!(
            parse_checkpoint_evidence_spec(&json!({
                "evidence_digests": [ABC_SHA256], "evidence_digest": ABC_SHA256
            }))
            .is_err()
        );
    }

    #[test]
    fn requires_exact_unique_digest_coverage_and_preserves_input_order() -> CoreResult<()> {
        let proof = build_proof_ref("a");
        let other = json!({"path":"b", "size":0, "sha256":EMPTY_SHA256});
        let mut spec = json!({
            "analytical_artifacts": [proof, other],
            "evidence_digests": [EMPTY_SHA256, ABC_SHA256]
        });
        let (evidence, digests) = parse_checkpoint_evidence_spec(&spec)?;
        assert_eq!(digests, [EMPTY_SHA256, ABC_SHA256]);
        assert_eq!(
            evidence,
            CheckpointEvidence::Analytical(vec![
                proof.clone(),
                AnalyticalArtifactRef {
                    path: "b".into(),
                    size: 0,
                    sha256: EMPTY_SHA256.into()
                }
            ])
        );
        spec["analytical_artifacts"][1]["path"] = json!("a");
        assert!(parse_checkpoint_evidence_spec(&spec).is_err());

        for spec in [
            json!({}),
            json!({"evidence_digests":[]}),
            json!({"evidence_digests":null}),
            json!({"evidence_digests":[ABC_SHA256, ABC_SHA256]}),
            json!({"evidence_digest":["a"]}),
            json!({"evidence_digest":"a".repeat(63)}),
            json!({"evidence_digests":["g".repeat(64)]}),
            json!({"analytical_artifacts":[proof]}),
            json!({"analytical_artifacts":[], "evidence_digest":ABC_SHA256}),
            json!({"analytical_artifacts":[proof], "evidence_digest":EMPTY_SHA256}),
            json!({"analytical_artifacts":[proof], "evidence_digests":[ABC_SHA256, EMPTY_SHA256]}),
            json!({"analytical_artifacts":[proof, other], "evidence_digest":ABC_SHA256}),
            json!({"evidence_artifacts":[build_step()], "evidence_digest":EMPTY_SHA256}),
            json!({"analytical_artifacts":[build_step()], "evidence_digest":ABC_SHA256}),
            json!({"evidence_pointers":[["a",3,ABC_SHA256]], "evidence_digest":ABC_SHA256}),
            json!({"evidence_pointers":null, "evidence_digest":ABC_SHA256}),
        ] {
            assert!(parse_checkpoint_evidence_spec(&spec).is_err(), "{spec}");
        }
        Ok(())
    }

    #[test]
    fn rejects_unknown_fields_invalid_hashes_and_duplicate_step_dirs() {
        for (key, value) in [
            ("result_sha256", "bad"),
            ("log_sha256", "bad"),
            ("receipt_sha256", "bad"),
            ("step_dir", "../bad"),
            ("step_dir", " step"),
            ("unrecognized", "bad"),
        ] {
            let mut step = json!(build_step());
            step[key] = json!(value);
            let spec = json!({"evidence_pointers":[step], "evidence_digest":ABC_SHA256});
            assert!(parse_checkpoint_evidence_spec(&spec).is_err(), "{spec}");
        }
        let mut other = build_step();
        other.result_sha256 = "f".repeat(64);
        assert!(
            parse_checkpoint_evidence_spec(&json!({
                "evidence_pointers":[build_step(), other],
                "evidence_digests":[ABC_SHA256,other.result_sha256]
            }))
            .is_err()
        );
        for (key, value) in [
            ("sha256", json!("bad")),
            ("size", json!(-1)),
            ("step_dir", json!("step-1")),
        ] {
            let mut proof = json!(build_proof_ref("proof.md"));
            proof[key] = value;
            let spec = json!({"analytical_artifacts":[proof], "evidence_digest":ABC_SHA256});
            assert!(parse_checkpoint_evidence_spec(&spec).is_err(), "{spec}");
        }
    }

    #[test]
    fn rejects_nonportable_and_internal_paths_before_resolving_files() {
        for path in [
            "",
            "/",
            "/abs",
            "./x",
            "a/./b",
            "a/../b",
            "../sibling",
            "a//b",
            "x/",
            r"a\b",
            "a\0b",
            "C:file",
            "D:/file",
            "//host/share",
            r"\\host\share",
            ".search/tree.json",
            "a/.EXACTORY/store",
            "x/.search/y",
            "research/sources/sealed/a",
            "x/.sealed",
        ] {
            let spec = json!({"analytical_artifacts":[build_proof_ref(path)], "evidence_digest":ABC_SHA256});
            assert!(parse_checkpoint_evidence_spec(&spec).is_err(), "{path:?}");
        }
    }

    #[cfg(unix)]
    mod files {
        use super::*;
        use crate::math_search::compute_checkpoint_canonical_digest;
        use std::fs;
        use std::os::unix::{fs::symlink, net::UnixStream};
        use std::path::PathBuf;
        use std::process::Command;
        use tempfile::TempDir;

        type TestResult = Result<(), Box<dyn std::error::Error>>;

        fn create_attack() -> std::io::Result<(TempDir, PathBuf)> {
            let temp = tempfile::tempdir()?;
            // Some platforms expose the system temporary directory through a symlink.
            let root = temp.path().canonicalize()?.join("attack");
            fs::create_dir_all(root.join("node/proof"))?;
            fs::write(root.join("node/proof/a"), b"abc")?;
            Ok((temp, root))
        }

        #[test]
        fn exports_verified_bom_crlf_unicode_and_binary_bytes_losslessly() -> TestResult {
            let (_temp, root) = create_attack()?;
            let text = "\u{feff}Proof π\r\n∎\r\n";
            let binary = [255, 0, 128, 1];
            fs::write(root.join("node/proof/π.md"), text)?;
            fs::write(root.join("node/data"), binary)?;
            let text_hash = "0985f28a155c8b208272beb3a3121b885000be4a64f4b284f854088d027e8f10";
            let data_hash = "be2cf4e83ac33e2d397f1dab490b74a9997404b5509e0ef7ba065c6a4e9a02cc";
            let refs = [
                AnalyticalArtifactRef {
                    path: "proof/π.md".into(),
                    size: 18,
                    sha256: text_hash.into(),
                },
                AnalyticalArtifactRef {
                    path: "data".into(),
                    size: 4,
                    sha256: data_hash.into(),
                },
            ];
            let verified = verify_analytical_artifacts_confined(
                &root,
                "node",
                &refs,
                &[data_hash.into(), text_hash.into()],
            )?;
            assert_eq!(
                verified,
                [
                    (refs[0].clone(), text.as_bytes().to_vec()),
                    (refs[1].clone(), binary.to_vec())
                ]
            );
            let attachments = export_analytical_evidence_attachments(&root, "node", &refs)?;
            assert_eq!(
                attachments,
                json!([
                    {"path":"proof/π.md", "size":18, "sha256":text_hash, "encoding":"utf8", "data":text},
                    {"path":"data", "size":4, "sha256":data_hash, "encoding":"base64", "data":"/wCAAQ=="}
                ])
            );
            Ok(())
        }

        #[test]
        fn refuses_missing_changed_or_wrong_size_proof_on_every_export() -> TestResult {
            let (_temp, root) = create_attack()?;
            let path = root.join("node/proof/a");
            let mut refs = [build_proof_ref("proof/a")];
            assert!(export_analytical_evidence_attachments(&root, "node", &refs).is_ok());
            refs[0].size = 4;
            assert!(export_analytical_evidence_attachments(&root, "node", &refs).is_err());
            refs[0].size = 3;
            for bytes in ["abd", "ab", "abcd"] {
                fs::write(&path, bytes)?;
                assert!(
                    export_analytical_evidence_attachments(&root, "node", &refs).is_err(),
                    "{bytes}"
                );
            }
            fs::remove_file(path)?;
            assert!(export_analytical_evidence_attachments(&root, "node", &refs).is_err());
            Ok(())
        }

        #[test]
        fn independently_checks_coverage_for_direct_verification() -> TestResult {
            let (_temp, root) = create_attack()?;
            let proof = build_proof_ref("proof/a");
            let verify = |refs: &[AnalyticalArtifactRef], digests: &[String]| {
                verify_analytical_artifacts_confined(&root, "node", refs, digests)
            };
            assert!(verify(&[], &[]).is_err());
            for digests in [
                vec![],
                vec![EMPTY_SHA256.into()],
                vec![ABC_SHA256.into(), EMPTY_SHA256.into()],
                vec![ABC_SHA256.into(), ABC_SHA256.into()],
            ] {
                assert!(verify(std::slice::from_ref(&proof), &digests).is_err());
            }
            assert!(verify(&[proof.clone(), proof], &[ABC_SHA256.into()]).is_err());
            Ok(())
        }

        #[test]
        fn enforces_the_limit_across_files_without_size_overflow() -> TestResult {
            let (_temp, root) = create_attack()?;
            let limit = 16 * 1024 * 1024;
            fs::File::create(root.join("node/large"))?.set_len(limit)?;
            let large = AnalyticalArtifactRef {
                path: "large".into(),
                size: limit,
                sha256: "080acf35a507ac9849cfcba47dc2ad83e01b75663a516279c8b9d243b719643e".into(),
            };
            let digests = [large.sha256.clone(), ABC_SHA256.into()];
            assert!(
                verify_analytical_artifacts_confined(
                    &root,
                    "node",
                    std::slice::from_ref(&large),
                    &digests[..1]
                )
                .is_ok()
            );
            let mut refs = [large, build_proof_ref("proof/a")];
            assert!(verify_analytical_artifacts_confined(&root, "node", &refs, &digests).is_err());
            refs[1].size = u64::MAX;
            assert!(verify_analytical_artifacts_confined(&root, "node", &refs, &digests).is_err());
            Ok(())
        }

        #[test]
        fn rejects_symlinks_in_ancestors_root_slug_directories_and_leaf() -> TestResult {
            let (temp, root) = create_attack()?;
            let parent = temp.path().canonicalize()?;
            let linked_parent = parent.join("linked-parent");
            let linked_root = parent.join("linked-root");
            symlink(&parent, &linked_parent)?;
            symlink(&root, &linked_root)?;
            symlink("node", root.join("linked-node"))?;
            symlink("proof", root.join("node/linked-proof"))?;
            symlink("a", root.join("node/proof/linked-leaf"))?;
            for (attack, slug, path) in [
                (linked_parent.join("attack"), "node", "proof/a"),
                (linked_root, "node", "proof/a"),
                (root.clone(), "linked-node", "proof/a"),
                (root.clone(), "node", "linked-proof/a"),
                (root, "node", "proof/linked-leaf"),
            ] {
                assert!(
                    export_analytical_evidence_attachments(&attack, slug, &[build_proof_ref(path)])
                        .is_err(),
                    "{attack:?}/{slug}/{path}"
                );
            }
            Ok(())
        }

        #[test]
        fn refuses_traversal_internal_metadata_and_sealed_outputs_at_read_time() -> TestResult {
            let (_temp, root) = create_attack()?;
            let node = root.join("node");
            for dir in [
                ".search",
                "proof/.exactory",
                "research/sources/sealed",
                "research/probes/p/run",
                "marked",
            ] {
                fs::create_dir_all(node.join(dir))?;
                fs::write(node.join(dir).join("a"), b"abc")?;
            }
            fs::write(node.join("research/probes/p/run/.sealed"), b"")?;
            fs::write(node.join("marked/.sealed"), b"")?;
            for path in [
                "../node/proof/a",
                "proof//a",
                "proof/./a",
                "proof/../proof/a",
                ".search/a",
                "proof/.exactory/a",
                "research/sources/sealed/a",
                "research/probes/p/run/a",
                "marked/a",
            ] {
                assert!(
                    export_analytical_evidence_attachments(&root, "node", &[build_proof_ref(path)])
                        .is_err(),
                    "{path}"
                );
            }
            for slug in ["../attack/node", "./node", "node/", "node/../node"] {
                assert!(
                    export_analytical_evidence_attachments(
                        &root,
                        slug,
                        &[build_proof_ref("proof/a")]
                    )
                    .is_err(),
                    "{slug}"
                );
            }
            Ok(())
        }

        #[test]
        fn refuses_hard_link_aliases_of_reserved_evidence() -> TestResult {
            let (_temp, root) = create_attack()?;
            let node = root.join("node");
            fs::create_dir(node.join(".search"))?;
            fs::write(node.join(".search/private"), b"abc")?;
            fs::hard_link(node.join(".search/private"), node.join("proof/alias"))?;
            let refs = [build_proof_ref("proof/alias")];
            assert!(export_analytical_evidence_attachments(&root, "node", &refs).is_err());
            Ok(())
        }

        #[test]
        fn refuses_directories_and_fifos_without_blocking() -> TestResult {
            let (_temp, root) = create_attack()?;
            let node = root.join("node");
            assert!(
                Command::new("mkfifo")
                    .arg(node.join("pipe"))
                    .status()?
                    .success()
            );
            for path in ["proof", "pipe"] {
                let entry = AnalyticalArtifactRef {
                    path: path.into(),
                    size: 0,
                    sha256: EMPTY_SHA256.into(),
                };
                assert!(
                    export_analytical_evidence_attachments(&root, "node", &[entry]).is_err(),
                    "{path}"
                );
            }
            Ok(())
        }

        #[test]
        fn rejects_an_open_socket_even_if_the_declared_bytes_are_empty() -> TestResult {
            let (socket, peer) = UnixStream::pair()?;
            drop(peer);
            let file = fs::File::from(std::os::fd::OwnedFd::from(socket));
            let entry = AnalyticalArtifactRef {
                path: "socket".into(),
                size: 0,
                sha256: EMPTY_SHA256.into(),
            };
            assert!(read_verified_bytes(file, &entry).is_err());
            Ok(())
        }

        #[test]
        fn recovers_explicit_legacy_locator_without_changing_the_checkpoint() -> TestResult {
            let (_temp, root) = create_attack()?;
            let proof = build_proof_ref("proof/a");
            let checkpoint = json!({
                "id":"checkpoint-000002", "evidence_digests":[ABC_SHA256],
                "result_candidate":{"classification":"analytical", "outcome":"obstruction"},
                "what_changed":"proof/a"
            });
            let before = compute_checkpoint_canonical_digest(&checkpoint)?;
            let accept = json!({"analytical_artifacts":[proof], "classification":"analytical"});
            let verify = |record: &Value, spec: &Value| {
                verify_legacy_digest_only_analytical_locator(&root, "node", record, spec)
            };
            assert_eq!(verify(&checkpoint, &accept)?, std::slice::from_ref(&proof));
            assert_eq!(compute_checkpoint_canonical_digest(&checkpoint)?, before);

            for field in [
                "evidence_artifacts",
                "evidence_pointers",
                "analytical_artifacts",
            ] {
                let mut changed = checkpoint.clone();
                changed[field] = json!([build_step()]);
                assert!(verify(&changed, &accept).is_err(), "{field}");
            }
            let mut changed = checkpoint.clone();
            changed["result_candidate"]["classification"] = json!("deterministic");
            assert!(verify(&changed, &accept).is_err());
            changed["result_candidate"] = Value::Null;
            assert!(verify(&changed, &accept).is_err());
            for digests in [
                json!([]),
                json!([EMPTY_SHA256]),
                json!([ABC_SHA256, EMPTY_SHA256]),
                json!([ABC_SHA256, ABC_SHA256]),
            ] {
                let mut changed = checkpoint.clone();
                changed["evidence_digests"] = digests;
                assert!(verify(&changed, &accept).is_err());
            }
            for spec in [
                json!({}),
                json!({"evidence_artifacts":[proof]}),
                json!({"analytical_artifacts":[proof], "evidence_digests":[ABC_SHA256]}),
                json!({"analytical_artifacts":[proof], "verified_step_evidence":{}}),
                json!({"analytical_artifacts":[build_proof_ref("../node/proof/a")]}),
                json!({"analytical_artifacts":[{"path":"proof/a","size":4,"sha256":ABC_SHA256}]}),
            ] {
                assert!(verify(&checkpoint, &spec).is_err(), "{spec}");
            }
            let path = root.join("node/proof/a");
            fs::write(&path, "abd")?;
            assert!(verify(&checkpoint, &accept).is_err());
            fs::remove_file(path)?;
            assert!(verify(&checkpoint, &accept).is_err());
            Ok(())
        }
    }

    #[test]
    fn uses_standard_base64_alphabet_and_padding() {
        for (input, expected) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foobar", "Zm9vYmFy"),
            (&[0xff, 0xee], "/+4="),
        ] {
            assert_eq!(encode_base64(input), expected);
        }
    }
}
