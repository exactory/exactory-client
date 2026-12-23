//! Read-only validation of native math unit metadata and its declared evidence.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Component, Path};

#[cfg(unix)]
use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, fstat, openat, statat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{UNIT_FORMS, is_valid_step_dir_name, require_enum, require_obj, require_str};
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::compute_sha256_hex;
use crate::lean_cashout::{
    CashoutUnitKind, CashoutUpstreamReadiness, is_valid_cashout_step_dir, validate_non_blank,
};
use crate::store::{
    SEALED_PROBE_MARKER_FILE_NAME, compute_canonical_digest, reject_sealed_path_with_base,
    validate_sha256_hex,
};
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

const METADATA_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitCashoutProposal {
    pub unit_kind: CashoutUnitKind,
    pub statement_summary: String,
    #[serde(default)]
    pub step_dir: Option<String>,
    #[serde(default)]
    pub module: Option<String>,
    #[serde(default)]
    pub declaration_name: Option<String>,
    #[serde(default)]
    pub lineage_ids: Vec<String>,
    #[serde(default)]
    pub compression_rationale: Option<String>,
    #[serde(default)]
    pub upstream_readiness: Option<CashoutUpstreamReadiness>,
    #[serde(default)]
    pub unformalized_reason: Option<String>,
    #[serde(default)]
    pub expected_verified: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitLeanCashoutMetadata {
    pub entries: Vec<UnitCashoutProposal>,
}

pub fn parse_unit_lean_cashout_metadata(
    unit: &Value,
) -> CoreResult<Option<UnitLeanCashoutMetadata>> {
    let Some(raw) = unit.get("lean_cashout") else {
        return Ok(None);
    };
    let parsed: UnitLeanCashoutMetadata = serde_json::from_value(raw.clone()).map_err(|err| {
        CoreError::Validation(format!(
            "invalid_unit_lean_cashout: unit.json 'lean_cashout' rejected: {err}"
        ))
    })?;
    for (idx, entry) in parsed.entries.iter().enumerate() {
        let label = format!("unit.json lean_cashout.entries[{idx}]");
        validate_non_blank(
            &entry.statement_summary,
            &format!("{label}.statement_summary"),
        )?;
        if let Some(ref step) = entry.step_dir
            && !is_valid_cashout_step_dir(step)
        {
            return Err(CoreError::Validation(format!(
                "invalid_unit_lean_cashout: {label}.step_dir '{step}' is invalid"
            )));
        }
        if let Some(ref m) = entry.module {
            validate_non_blank(m, &format!("{label}.module"))?;
        }
        if let Some(ref d) = entry.declaration_name {
            validate_non_blank(d, &format!("{label}.declaration_name"))?;
        }
        for lid in &entry.lineage_ids {
            validate_non_blank(lid, &format!("{label}.lineage_ids"))?;
        }
        if let Some(ref r) = entry.compression_rationale {
            validate_non_blank(r, &format!("{label}.compression_rationale"))?;
        }
        if let Some(ref reason) = entry.unformalized_reason {
            validate_non_blank(reason, &format!("{label}.unformalized_reason"))?;
        }
    }
    Ok(Some(parsed))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitEvidenceFile {
    pub path: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidatedUnit {
    pub unit_sha256: String,
    pub evidence_sha256: String,
    pub evidence_manifest: Vec<UnitEvidenceFile>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnitStampStanding {
    LegacyMetadataOnly,
    EvidenceBound,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedUnitStamp {
    pub standing: UnitStampStanding,
    pub unit_sha256: String,
    /// Legacy full checks report live evidence only. Metadata-only checks leave this empty.
    pub evidence_sha256: String,
    pub evidence_manifest: Vec<UnitEvidenceFile>,
}

// Each child name is one validated component. Keep the same directory open
// across related reads, in particular the stamp and metadata for a unit.
#[cfg(unix)]
struct Directory(rustix::fd::OwnedFd);

#[cfg(unix)]
impl Directory {
    fn open_root(path: &Path) -> io::Result<Self> {
        let absolute = std::path::absolute(path)?;
        // Only the root-owned system aliases may redirect the initial lookup.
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
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut dir = Self::unsealed(openat(CWD, "/", flags, Mode::empty())?)?;
        for part in absolute.components() {
            match part {
                Component::RootDir => continue,
                Component::Normal(name) if !name.to_str().is_some_and(is_reserved_component) => {
                    dir = Self::unsealed(dir.open_child(name, FileType::Directory)?)?;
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

    fn unsealed(fd: rustix::fd::OwnedFd) -> io::Result<Self> {
        match statat(
            &fd,
            SEALED_PROBE_MARKER_FILE_NAME,
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Err(rustix::io::Errno::NOENT) => Ok(Self(fd)),
            Err(err) => Err(err.into()),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "sealed directory",
            )),
        }
    }

    fn validate_entry_type(actual: FileType, required: FileType) -> io::Result<()> {
        if actual == required {
            return Ok(());
        }
        let reason = if actual == FileType::Symlink {
            "traverses a symlink"
        } else if required == FileType::Directory {
            "must be a directory"
        } else {
            "must be a regular file"
        };
        Err(io::Error::new(io::ErrorKind::InvalidInput, reason))
    }

    fn open_child(
        &self,
        name: &std::ffi::OsStr,
        kind: FileType,
    ) -> io::Result<rustix::fd::OwnedFd> {
        let before = statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
        Self::validate_entry_type(FileType::from_raw_mode(before.st_mode), kind)?;
        // Exclude devices before open and prevent blocking if a FIFO replaces
        // a regular file between statat and openat.
        let mut flags =
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY;
        if kind == FileType::Directory {
            flags |= OFlags::DIRECTORY;
        }
        let fd = openat(&self.0, name, flags, Mode::empty()).map_err(io::Error::other)?;
        let after = fstat(&fd)?;
        if FileType::from_raw_mode(after.st_mode) != kind
            || (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino)
        {
            return Err(io::Error::other("entry replaced during open"));
        }
        if kind == FileType::RegularFile && after.st_nlink != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unexpected hard link",
            ));
        }
        Ok(fd)
    }

    fn open_dir(&self, name: &str) -> io::Result<Self> {
        Self::unsealed(self.open_child(name.as_ref(), FileType::Directory)?)
    }

    fn open_file(&self, name: &str) -> io::Result<File> {
        self.open_child(name.as_ref(), FileType::RegularFile)
            .map(File::from)
    }
}

#[cfg(not(unix))]
struct Directory(std::path::PathBuf);

#[cfg(not(unix))]
impl Directory {
    fn open_root(path: &Path) -> io::Result<Self> {
        if path.components().any(|part| part == Component::ParentDir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid attack root",
            ));
        }
        let absolute = std::path::absolute(path)?;
        for dir in absolute.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let meta = std::fs::symlink_metadata(dir)?;
            if meta.is_symlink()
                || !meta.is_dir()
                || dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(is_reserved_component)
            {
                return Err(io::Error::other("expected a non-symlink directory"));
            }
            match std::fs::symlink_metadata(dir.join(SEALED_PROBE_MARKER_FILE_NAME)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "sealed directory",
                    ));
                }
            }
        }
        Ok(Self(absolute))
    }

    fn open_dir(&self, name: &str) -> io::Result<Self> {
        Self::open_root(&self.0.join(name))
    }

    fn open_file(&self, name: &str) -> io::Result<File> {
        crate::fs_atomic::open_verified_regular_file(&self.0.join(name)).map_err(|err| match err {
            CoreError::Io { source, .. } => source,
            other => io::Error::other(other),
        })
    }
}

impl Directory {
    fn read_file(&self, name: &str) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.open_file(name)?
            .take(METADATA_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > METADATA_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "metadata exceeds the 16 MiB limit",
            ));
        }
        Ok(bytes)
    }

    fn open_relative_file(&self, path: &str) -> io::Result<File> {
        let mut parent = None;
        let mut name = path;
        while let Some((component, rest)) = name.split_once('/') {
            parent = Some(parent.as_ref().unwrap_or(self).open_dir(component)?);
            name = rest;
        }
        parent.as_ref().unwrap_or(self).open_file(name)
    }
}

struct UnitDirs<'a> {
    path: &'a Path,
    attack: Directory,
    units: Directory,
    unit: Directory,
}

impl<'a> UnitDirs<'a> {
    fn open(path: &'a Path, number: u64) -> CoreResult<Self> {
        if number == 0 {
            return Err(CoreError::Usage("unit number must be >= 1".into()));
        }
        let attack = Directory::open_root(path).map_err(|e| {
            CoreError::Validation(format!(
                "invalid_evidence_path: cannot open attack directory '{}': {e}",
                path.display()
            ))
        })?;
        // An attack can itself be inside a probe run with no on-disk marker.
        reject_sealed_path_with_base(None, path, Path::new("."), "unit metadata")?;
        let units = attack.open_dir("units").map_err(|e| {
            CoreError::Validation(format!(
                "invalid_evidence_path: cannot open units under '{}': {e}",
                path.display()
            ))
        })?;
        let unit = units.open_dir(&number.to_string()).map_err(|e| {
            CoreError::Validation(format!(
                "invalid_evidence_path: cannot open units/{number} under '{}': {e}",
                path.display()
            ))
        })?;
        Ok(Self {
            path,
            attack,
            units,
            unit,
        })
    }

    fn validate_inventory(&self) -> CoreResult<()> {
        let meta = self
            .units
            .open_file("INVENTORY.md")
            .and_then(|file| file.metadata());
        if !meta.is_ok_and(|m| m.len() > 0) {
            return Err(CoreError::Validation(
                "units/INVENTORY.md must exist and be non-empty before check-unit".into(),
            ));
        }
        Ok(())
    }

    fn read_journal(&self) -> CoreResult<Vec<Value>> {
        let bytes = match self.attack.read_file("journal.jsonl") {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(CoreError::Validation(format!(
                    "cannot read journal.jsonl: {e}"
                )));
            }
        };
        let text = std::str::from_utf8(&bytes)
            .map_err(|e| CoreError::Validation(format!("journal.jsonl invalid UTF-8: {e}")))?;
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| {
                parse_strict_json(line, DEFAULT_JSON_MAX_DEPTH)
                    .map_err(|e| CoreError::Validation(format!("invalid journal.jsonl: {e}")))
            })
            .collect()
    }
}

fn validate_unit_semantics(unit: &Value, journal: &[Value]) -> CoreResult<()> {
    let obj = require_obj(unit, "unit.json")?;
    require_str(obj, "statement")?;
    let form = require_enum(obj, "form", UNIT_FORMS)?;
    require_str(obj, "novelty")?;
    let moves = unit["moves"]
        .as_array()
        .filter(|refs| !refs.is_empty())
        .ok_or_else(|| CoreError::Validation("unit.json 'moves' must be non-empty".into()))?;
    let mut expected = BTreeSet::new();
    for reference in moves {
        let number = reference
            .as_u64()
            .ok_or_else(|| CoreError::Validation("unit.json 'moves' expects integers".into()))?;
        let row = journal
            .iter()
            .find(|row| row["move"].as_u64() == Some(number))
            .ok_or_else(|| {
                CoreError::Validation(format!("unit references unknown move {number}"))
            })?;
        if let Some(costs) = row["costs_paid"].as_array() {
            expected.extend(costs.iter().filter_map(Value::as_str));
        }
    }
    let costs = unit["costs"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("unit.json missing 'costs' array".into()))?
        .iter()
        .map(|cost| {
            cost.as_str()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "unit.json 'costs' entries must be non-empty strings".into(),
                    )
                })
        })
        .collect::<CoreResult<Vec<_>>>()?;
    if costs.iter().ne(expected.iter()) {
        return Err(CoreError::Validation(format!(
            "unit.json costs {costs:?} do not match sorted unique move costs {:?}",
            expected.iter().collect::<Vec<_>>()
        )));
    }
    if matches!(form, "full-proof" | "second-proof")
        && (expected.contains("object") || expected.contains("obligations"))
    {
        return Err(CoreError::Validation(format!(
            "form '{form}' forbids 'object' and 'obligations' costs"
        )));
    }
    if matches!(form, "algorithm" | "counterexample") && expected.contains("constructivity") {
        return Err(CoreError::Validation(format!(
            "form '{form}' forbids 'constructivity' cost"
        )));
    }
    let _ = parse_unit_lean_cashout_metadata(unit)?;
    Ok(())
}

fn parse_document(bytes: &[u8]) -> CoreResult<Value> {
    let text = std::str::from_utf8(bytes)
        .map_err(|err| CoreError::Validation(format!("invalid UTF-8: {err}")))?;
    parse_strict_json(text, DEFAULT_JSON_MAX_DEPTH)
}

fn parse_unit(bytes: &[u8]) -> CoreResult<Value> {
    parse_document(bytes)
        .map_err(|err| CoreError::Validation(format!("unit.json failed strict parsing: {err}")))
}

fn is_reserved_component(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".exactory"
            | ".search"
            | ".sealed"
            | "sealed"
            | "verifier"
            | ".verifier"
            | "verified-steps"
            | "verified-declarations"
            | "verifier-state"
            | "verifier.lock"
            | "step-locks"
            | "check-unit.json"
    ) || lower.starts_with("verifier-key")
}

fn is_confined_path(path: &str) -> bool {
    if path.contains([':', '\\'])
        || path.chars().any(char::is_control)
        || !path
            .split('/')
            .all(|part| is_valid_step_dir_name(part) && !is_reserved_component(part))
    {
        return false;
    }
    let framed = format!("/{}/", path.to_ascii_lowercase());
    !framed.contains("/research/probes/") && !framed.contains("/research/sources/sealed/")
}

// Ordinary evidence and step companions can be large. Count the bytes
// actually read instead of using the length observed at open time.
fn hash_file(file: File, path: &str) -> io::Result<UnitEvidenceFile> {
    let mut reader = BufReader::new(file);
    let mut digest = Sha256::new();
    let mut size_bytes = 0;
    loop {
        let chunk = reader.fill_buf()?;
        let len = chunk.len();
        if len == 0 {
            break;
        }
        digest.update(chunk);
        size_bytes += len as u64;
        reader.consume(len);
    }
    Ok(UnitEvidenceFile {
        path: path.to_owned(),
        sha256: hex::encode(digest.finalize()),
        size_bytes,
    })
}

type EvidenceFiles = BTreeMap<String, UnitEvidenceFile>;

fn add_step_evidence(
    step: &Directory,
    prefix: &str,
    form: &str,
    label: &str,
    attack: &Path,
    files: &mut EvidenceFiles,
) -> CoreResult<()> {
    let path = format!("{prefix}/result.json");
    reject_sealed_path_with_base(None, attack, Path::new(prefix), "unit step evidence")?;
    let invalid = |reason: &str| {
        CoreError::Validation(format!(
            "invalid_deterministic_evidence: {label} '{path}' under attack directory '{}': {reason}",
            attack.display()
        ))
    };
    let path_error = |file: &str, err: io::Error| {
        CoreError::Validation(format!(
            "invalid_evidence_path: {label} '{file}' under attack directory '{}': {err}",
            attack.display()
        ))
    };
    let raw = step.read_file("result.json").map_err(|e| {
        if e.kind() == io::ErrorKind::InvalidInput {
            path_error(&path, e)
        } else {
            invalid(&format!("requires a readable regular result.json: {e}"))
        }
    })?;
    let result =
        parse_document(&raw).map_err(|e| invalid(&format!("failed strict parsing: {e}")))?;
    let status = result["status"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("missing string 'status'"))?;
    if status != "pass" && form != "counterexample-or-computational-evidence" {
        return Err(invalid(
            "non-pass deterministic step requires form 'counterexample-or-computational-evidence'",
        ));
    }
    files.insert(
        path.clone(),
        UnitEvidenceFile {
            path,
            sha256: compute_sha256_hex(&raw),
            size_bytes: raw.len() as u64,
        },
    );
    for name in ["inspection.log", "verification-receipt.json"] {
        let path = format!("{prefix}/{name}");
        let file = match step.open_file(name) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(path_error(&path, e)),
        };
        let record = hash_file(file, &path).map_err(|e| path_error(&path, e))?;
        files.insert(path, record);
    }
    Ok(())
}

fn resolve_evidence_entry(
    dirs: &UnitDirs<'_>,
    entry: &str,
    index: usize,
    form: &str,
    files: &mut EvidenceFiles,
) -> CoreResult<()> {
    let label = format!("unit.json evidence[{index}] '{entry}'");
    let base = dirs.path.display();
    let invalid = |reason: &str| {
        CoreError::Validation(format!(
            "invalid_evidence_path: {label} {reason} under attack directory '{base}'"
        ))
    };
    let explicit = entry.strip_prefix("deterministic/");
    let first_is_deterministic = entry
        .split('/')
        .next()
        .is_some_and(|part| part.eq_ignore_ascii_case("deterministic"));
    let name = explicit.map_or(entry, |rest| rest.trim_end_matches('/'));
    if (first_is_deterministic && explicit.is_none())
        || !is_confined_path(name)
        || (explicit.is_some() && name.contains('/'))
    {
        return Err(invalid(
            "must be a confined relative regular-file path or deterministic step",
        ));
    }

    let bare = !entry.contains('/');
    if explicit.is_some() || bare {
        let prefix = format!("deterministic/{name}");
        if files.contains_key(&format!("{prefix}/result.json")) {
            return Ok(());
        }
        let step = dirs
            .attack
            .open_dir("deterministic")
            .and_then(|root| root.open_dir(name));
        match step {
            Ok(step) => return add_step_evidence(&step, &prefix, form, &label, dirs.path, files),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(invalid(&e.to_string())),
        }
    }
    if files.contains_key(entry) {
        return Ok(());
    }
    // A bare name with neither candidate still denotes a step in 0.95.2.
    let missing_step = || {
        CoreError::Validation(format!(
            "invalid_deterministic_evidence: {label} requires a readable regular file at '{base}/deterministic/{name}/result.json'"
        ))
    };
    if explicit.is_some() {
        return Err(missing_step());
    }
    let file = dirs.attack.open_relative_file(entry).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound if bare => missing_step(),
        io::ErrorKind::NotFound => CoreError::Validation(format!(
            "invalid_evidence_path: {label} does not exist relative to attack directory '{base}'"
        )),
        _ => invalid(&e.to_string()),
    })?;
    // The store can seal a probe even without a marker. Read only from the pinned file.
    reject_sealed_path_with_base(None, dirs.path, Path::new(entry), "unit evidence")?;
    let record = hash_file(file, entry).map_err(|e| invalid(&e.to_string()))?;
    files.insert(entry.to_owned(), record);
    Ok(())
}

fn parse_evidence_entries<'a>(attack_dir: &Path, unit: &'a Value) -> CoreResult<Vec<&'a str>> {
    let base = attack_dir.display();
    let entries = unit["evidence"].as_array().ok_or_else(|| CoreError::Validation(format!(
        "invalid_unit_evidence: unit.json 'evidence' must be a JSON array of non-empty strings relative to attack directory '{base}', e.g. [\"units/1/proof.md\"]"
    )))?;
    entries.iter().enumerate().map(|(index, value)| {
        let raw = value.as_str().unwrap_or_default();
        let entry = raw.trim();
        if entry.is_empty() {
            return Err(CoreError::Validation(format!(
                "invalid_unit_evidence: unit.json evidence[{index}] must be a non-empty string relative to attack directory '{base}'"
            )));
        }
        if raw.chars().any(char::is_control) {
            return Err(CoreError::Validation(format!(
                "invalid_evidence_path: unit.json evidence[{index}] {entry:?} contains a control character under attack directory '{base}'"
            )));
        }
        Ok(entry)
    }).collect()
}

fn hash_declared_evidence(
    dirs: &UnitDirs<'_>,
    unit_sha256: String,
    unit: &Value,
) -> CoreResult<ValidatedUnit> {
    let entries = parse_evidence_entries(dirs.path, unit)?;
    let form = unit["form"].as_str().unwrap_or_default().trim();
    let mut files = BTreeMap::new();
    for (index, entry) in entries.into_iter().enumerate() {
        resolve_evidence_entry(dirs, entry, index, form, &mut files)?;
    }
    let evidence_manifest = files.into_values().collect::<Vec<_>>();
    let manifest =
        serde_json::to_value(&evidence_manifest).map_err(|e| CoreError::Json(e.to_string()))?;
    Ok(ValidatedUnit {
        unit_sha256,
        evidence_sha256: compute_canonical_digest(&manifest)?,
        evidence_manifest,
    })
}

/// Validate the supplied journal snapshot and bind the exact unit bytes to its declared files.
pub fn validate_and_hash_unit_evidence(
    attack_dir: &Path,
    unit_num: u64,
    unit_raw: &[u8],
    unit_doc: &Value,
    journal_rows: &[Value],
) -> CoreResult<ValidatedUnit> {
    let dirs = UnitDirs::open(attack_dir, unit_num)?;
    dirs.validate_inventory()?;
    if &parse_unit(unit_raw)? != unit_doc {
        return Err(CoreError::Validation(
            "unit.json bytes do not match the supplied unit document".into(),
        ));
    }
    validate_unit_semantics(unit_doc, journal_rows)?;
    hash_declared_evidence(&dirs, compute_sha256_hex(unit_raw), unit_doc)
}

#[must_use]
pub fn format_check_unit_stamp_value(validated: &ValidatedUnit) -> Value {
    json!({
        "unit_sha256":validated.unit_sha256,
        "evidence_sha256":validated.evidence_sha256,
        "evidence_manifest":validated.evidence_manifest,
    })
}

/// Each reader must compare the recorded fields with its own snapshot before
/// treating a stamp as verified.
pub(crate) enum ParsedUnitStamp {
    Legacy(String),
    Extended(ValidatedUnit),
}

impl ParsedUnitStamp {
    pub(crate) fn unit_sha256(&self) -> &str {
        match self {
            Self::Legacy(sha) => sha,
            Self::Extended(unit) => &unit.unit_sha256,
        }
    }
}

pub(crate) fn parse_unit_stamp_bytes(bytes: &[u8]) -> CoreResult<ParsedUnitStamp> {
    let invalid = |reason: &str| CoreError::Validation(reason.to_owned());
    let doc = parse_document(bytes)?;
    let obj = doc
        .as_object()
        .ok_or_else(|| invalid("must be a JSON object"))?;
    let unit_sha256 = doc["unit_sha256"]
        .as_str()
        .filter(|s| validate_sha256_hex(s).is_ok())
        .ok_or_else(|| invalid("requires a lowercase hex unit_sha256"))?;
    match (
        obj.contains_key("evidence_sha256"),
        obj.contains_key("evidence_manifest"),
    ) {
        (false, false) => {
            if obj.len() != 1 {
                return Err(invalid("allows only unit_sha256 in a legacy stamp"));
            }
            return Ok(ParsedUnitStamp::Legacy(unit_sha256.to_owned()));
        }
        (true, true) => (),
        _ => {
            return Err(invalid(
                "requires both evidence_sha256 and evidence_manifest when either is present.",
            ));
        }
    }
    // Serde can also deserialize struct fields from a positional array.
    // Only manifest objects are valid on disk.
    if !doc["evidence_manifest"]
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_object))
    {
        return Err(invalid("requires an evidence_manifest array of objects"));
    }
    let recorded: ValidatedUnit =
        serde_json::from_value(doc).map_err(|e| invalid(&e.to_string()))?;
    if validate_sha256_hex(&recorded.evidence_sha256).is_err() {
        return Err(invalid("requires a lowercase hex evidence_sha256"));
    }
    let mut previous = None;
    for item in &recorded.evidence_manifest {
        if item.path.trim() != item.path
            || !is_confined_path(&item.path)
            || validate_sha256_hex(&item.sha256).is_err()
            || previous.is_some_and(|path: &str| path >= item.path.as_str())
        {
            return Err(invalid(&format!(
                "has invalid evidence_manifest entry '{}'",
                item.path
            )));
        }
        previous = Some(item.path.as_str());
    }
    Ok(ParsedUnitStamp::Extended(recorded))
}

fn find_changed_path<'a>(
    recorded: &'a [UnitEvidenceFile],
    live: &'a [UnitEvidenceFile],
) -> Option<&'a str> {
    // Both lists are sorted. At an insertion or deletion, the earlier
    // of the two differing paths identifies the changed file.
    for (a, b) in recorded.iter().zip(live) {
        if a != b {
            return Some(std::cmp::min(a.path.as_str(), b.path.as_str()));
        }
    }
    recorded
        .get(live.len())
        .or_else(|| live.get(recorded.len()))
        .map(|f| f.path.as_str())
}

/// Verify a stamp without publishing or upgrading it. A legacy gate only
/// compares metadata, while a full check also validates its current evidence.
pub fn verify_unit_stamp_read_only(
    attack_dir: &Path,
    unit_num: u64,
    require_full_semantics: bool,
) -> CoreResult<VerifiedUnitStamp> {
    verify_unit_stamp_and_read_metadata_read_only(attack_dir, unit_num, require_full_semantics)
        .map(|(stamp, _)| stamp)
}

/// Verify a stamp and return the parsed `unit.json` metadata from the same
/// confined directory snapshot without modifying files.
pub fn verify_unit_stamp_and_read_metadata_read_only(
    attack_dir: &Path,
    unit_num: u64,
    require_full_semantics: bool,
) -> CoreResult<(VerifiedUnitStamp, Value)> {
    let dirs = UnitDirs::open(attack_dir, unit_num)?;
    let stamp = dirs.unit.read_file("check-unit.json").map_err(|e| CoreError::Validation(format!(
        "invalid_unit_stamp: units/{unit_num}/check-unit.json must be a readable regular file: {e}"
    )))?;
    let recorded = parse_unit_stamp_bytes(&stamp).map_err(|err| {
        CoreError::Validation(format!(
            "invalid_unit_stamp: units/{unit_num}/check-unit.json {err}"
        ))
    })?;
    let raw = dirs.unit.read_file("unit.json").map_err(|e| {
        CoreError::Validation(format!(
            "stale_unit_metadata: cannot read units/{unit_num}/unit.json: {e}"
        ))
    })?;
    let digest = compute_sha256_hex(&raw);
    if digest != recorded.unit_sha256() {
        return Err(CoreError::Validation(format!(
            "stale_unit_metadata: units/{unit_num}/check-unit.json does not match current unit.json. Re-run check-unit."
        )));
    }
    let unit = parse_unit(&raw)?;
    let bound = matches!(recorded, ParsedUnitStamp::Extended(_));
    if !bound && !require_full_semantics {
        return Ok((
            VerifiedUnitStamp {
                standing: UnitStampStanding::LegacyMetadataOnly,
                unit_sha256: digest,
                evidence_sha256: String::new(),
                evidence_manifest: Vec::new(),
            },
            unit,
        ));
    }
    if require_full_semantics {
        dirs.validate_inventory()?;
        validate_unit_semantics(&unit, &dirs.read_journal()?)?;
    }

    // The stamp is comparison data only. Resolve every path from unit.json.
    let live = hash_declared_evidence(&dirs, digest, &unit).map_err(|err| {
        if bound {
            CoreError::Validation(format!(
                "stale_unit_evidence: units/{unit_num}: {err}. Re-run check-unit."
            ))
        } else {
            err
        }
    })?;
    let standing = if let ParsedUnitStamp::Extended(recorded) = recorded {
        if let Some(path) = find_changed_path(&recorded.evidence_manifest, &live.evidence_manifest)
        {
            return Err(CoreError::Validation(format!(
                "stale_unit_evidence: evidence '{path}' changed since check-unit for units/{unit_num}. Re-run check-unit."
            )));
        }
        if recorded.evidence_sha256 != live.evidence_sha256 {
            return Err(CoreError::Validation(format!(
                "stale_unit_evidence: units/{unit_num}/check-unit.json evidence_sha256 does not match the current manifest. Re-run check-unit."
            )));
        }
        UnitStampStanding::EvidenceBound
    } else {
        UnitStampStanding::LegacyMetadataOnly
    };
    Ok((
        VerifiedUnitStamp {
            standing,
            unit_sha256: live.unit_sha256,
            evidence_sha256: live.evidence_sha256,
            evidence_manifest: live.evidence_manifest,
        },
        unit,
    ))
}

/// Return the verified attack-relative paths a combined patch must protect.
pub fn collect_unit_bound_evidence_rel_paths(
    attack_dir: &Path,
    unit_num: u64,
) -> CoreResult<Vec<String>> {
    let verified = verify_unit_stamp_read_only(attack_dir, unit_num, false)?;
    let mut paths: BTreeSet<_> = verified
        .evidence_manifest
        .into_iter()
        .map(|item| item.path)
        .collect();
    paths.insert(format!("units/{unit_num}/unit.json"));
    Ok(paths.into_iter().collect())
}

pub(crate) fn collect_legacy_patch_paths(
    attack_dir: &Path,
    unit_num: u64,
) -> CoreResult<Vec<String>> {
    let mut verified = verify_unit_stamp_read_only(attack_dir, unit_num, false)?;
    // Legacy stamps do not store a manifest, but a combined patch must still
    // protect any evidence declared in the matching metadata.
    if verified.standing == UnitStampStanding::LegacyMetadataOnly {
        let dirs = UnitDirs::open(attack_dir, unit_num)?;
        let raw = dirs
            .unit
            .read_file("unit.json")
            .map_err(|e| CoreError::Validation(e.to_string()))?;
        let unit = parse_unit(&raw)?;
        if compute_sha256_hex(&raw) != verified.unit_sha256 {
            return Err(CoreError::Validation("stale_unit_metadata".into()));
        }
        if unit.get("evidence").is_some() {
            verified.evidence_manifest =
                hash_declared_evidence(&dirs, verified.unit_sha256, &unit)?.evidence_manifest;
        }
    }
    Ok(verified
        .evidence_manifest
        .into_iter()
        .map(|e| e.path)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::encode_canonical_json;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use tempfile::{TempDir, tempdir};

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
    const UNIT_PATH: &str = "units/1/unit.json";
    const STAMP_PATH: &str = "units/1/check-unit.json";
    const PROOF_PATH: &str = "units/1/ORTHANT.md";
    const RESULT_PATH: &str = "deterministic/step-1/result.json";
    const LOG_PATH: &str = "deterministic/step-1/inspection.log";
    const RECEIPT_PATH: &str = "deterministic/step-1/verification-receipt.json";
    const ABC_DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn build_attack() -> TestResult<TempDir> {
        let root = tempdir()?;
        let attack = root.path().join("attack");
        fs::create_dir_all(attack.join("units/1"))?;
        fs::write(attack.join("units/INVENTORY.md"), "Unit 1\n")?;
        fs::write(
            attack.join("journal.jsonl"),
            b"{\"move\":1,\"costs_paid\":[]}\n",
        )?;
        fs::write(attack.join(PROOF_PATH), b"abc")?;
        Ok(root)
    }

    fn build_unit(evidence: Value) -> Value {
        json!({"statement":"A bound holds.", "form":"quantitative-improvement",
            "novelty":"New bound", "moves":[1], "costs":[], "evidence":evidence})
    }

    fn build_step(attack: &Path) -> TestResult {
        fs::create_dir_all(attack.join("deterministic/step-1"))?;
        fs::write(attack.join(RESULT_PATH), b"{ \"status\": \"pass\" }\n")?;
        Ok(())
    }

    fn validate_doc(attack: &Path, unit: &Value) -> CoreResult<ValidatedUnit> {
        validate_and_hash_unit_evidence(
            attack,
            1,
            unit.to_string().as_bytes(),
            unit,
            &[json!({"move":1,"costs_paid":[]})],
        )
    }

    fn validate(attack: &Path, evidence: Value) -> CoreResult<ValidatedUnit> {
        validate_doc(attack, &build_unit(evidence))
    }

    fn write_checked_unit(attack: &Path, evidence: Value) -> TestResult<Value> {
        let unit = build_unit(evidence);
        fs::write(attack.join(UNIT_PATH), unit.to_string())?;
        let stamp = format_check_unit_stamp_value(&validate_doc(attack, &unit)?);
        fs::write(attack.join(STAMP_PATH), encode_canonical_json(&stamp)?)?;
        Ok(stamp)
    }

    fn assert_rejected<T: std::fmt::Debug>(result: CoreResult<T>, code: &str, detail: &str) {
        assert!(
            matches!(&result, Err(CoreError::Validation(message))
            if message.starts_with(code) && message.contains(detail)),
            "expected {code} with {detail:?}, got {result:?}"
        );
    }

    #[test]
    fn e01_e02_e04_require_indexed_nonempty_strings() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        let mut missing = build_unit(json!([]));
        if let Value::Object(fields) = &mut missing {
            fields.remove("evidence");
        }
        for doc in [
            missing,
            build_unit(json!("x")),
            build_unit(Value::Null),
            build_unit(json!({})),
            build_unit(json!(2)),
        ] {
            let message = format!(
                "invalid_unit_evidence: unit.json 'evidence' must be a JSON array of non-empty strings relative to attack directory '{}', e.g. [\"units/1/proof.md\"]",
                attack.display()
            );
            assert_rejected(validate_doc(&attack, &doc), &message, "");
        }
        for entry in [json!(123), Value::Null, json!(""), json!(" \t ")] {
            for (index, evidence) in [
                (0, json!([entry])),
                (1, json!([PROOF_PATH, entry])),
                (1, json!(["missing/proof", entry])),
            ] {
                let message = format!(
                    "invalid_unit_evidence: unit.json evidence[{index}] must be a non-empty string relative to attack directory '{}'",
                    attack.display()
                );
                assert_rejected(validate(&attack, evidence), &message, "");
            }
        }
        Ok(())
    }

    #[test]
    fn e03_preserve_empty_manifest() -> TestResult {
        let root = build_attack()?;
        let unit = validate(&root.path().join("attack"), json!([]))?;
        assert!(unit.evidence_manifest.is_empty());
        assert_eq!(
            unit.evidence_sha256,
            "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945"
        );
        Ok(())
    }

    #[test]
    fn e05_e23_bind_equal_length_proof_edits() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        let before = write_checked_unit(&attack, json!([PROOF_PATH]))?;
        fs::write(attack.join(PROOF_PATH), b"abd")?;
        assert_rejected(
            verify_unit_stamp_read_only(&attack, 1, false),
            "stale_unit_evidence:",
            PROOF_PATH,
        );
        let after = write_checked_unit(&attack, json!([PROOF_PATH]))?;
        assert_eq!(before["unit_sha256"], after["unit_sha256"]);
        assert_eq!(
            before["evidence_sha256"],
            "704f69704f6efde2ff36f4d538a7373cb68f5b7b38e1a93fb391ca3c9b41778d"
        );
        assert_eq!(
            after["evidence_sha256"],
            "68e8b6cec381b5f06dcb42be4cea0f581b2613e01cbb37852fb4a0f6b8ac02af"
        );
        assert_eq!(
            before["evidence_manifest"],
            json!([{"path":PROOF_PATH,
            "sha256":ABC_DIGEST,"size_bytes":3}])
        );
        assert_ne!(
            before["evidence_manifest"][0]["sha256"],
            after["evidence_manifest"][0]["sha256"]
        );
        Ok(())
    }

    #[test]
    fn e06_e07_e08_sort_trim_and_deduplicate_paths() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        fs::create_dir(attack.join("proof"))?;
        fs::write(attack.join("proof/lemma.md"), [0xff, 0])?;
        let first = validate(&attack, json!([PROOF_PATH, " proof/lemma.md ", PROOF_PATH]))?;
        let second = validate(&attack, json!(["proof/lemma.md", PROOF_PATH, PROOF_PATH]))?;
        assert_ne!(first.unit_sha256, second.unit_sha256);
        assert_eq!(first.evidence_sha256, second.evidence_sha256);
        assert_eq!(first.evidence_manifest, second.evidence_manifest);
        assert_eq!(first.evidence_manifest.len(), 2);
        assert_eq!(first.evidence_manifest[0].path, "proof/lemma.md");
        assert_eq!(first.evidence_manifest[0].size_bytes, 2);
        assert_eq!(first.evidence_manifest[1].path, PROOF_PATH);
        Ok(())
    }

    #[test]
    fn e09_e10_e11_resolve_only_inside_attack() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        let rel = "work/ORTHANT.md";
        fs::create_dir(root.path().join("work"))?;
        fs::write(root.path().join(rel), "proof")?;
        assert_rejected(
            validate(&attack, json!([PROOF_PATH, rel])),
            "invalid_evidence_path: unit.json evidence[1] 'work/ORTHANT.md'",
            &format!(
                "does not exist relative to attack directory '{}'",
                attack.display()
            ),
        );
        fs::create_dir(attack.join("work"))?;
        fs::copy(root.path().join(rel), attack.join(rel))?;
        assert_eq!(
            validate(&attack, json!([rel]))?.evidence_manifest[0].path,
            rel
        );
        Ok(())
    }

    #[test]
    fn reject_parent_components_and_sealed_directories() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        assert_rejected(
            validate(&attack.join("../attack"), json!([PROOF_PATH])),
            "invalid_evidence_path",
            "attack directory",
        );
        fs::create_dir_all(attack.join("notes/proofs"))?;
        fs::write(attack.join("notes/proofs/a"), b"proof")?;
        for dir in ["notes", "units", "units/1", ""] {
            let marker = attack.join(dir).join(".sealed");
            fs::write(&marker, b"")?;
            assert_rejected(
                validate(&attack, json!(["notes/proofs/a"])),
                "invalid_evidence_path",
                "sealed",
            );
            fs::remove_file(marker)?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reject_symlink_ancestors_and_hard_linked_evidence() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        symlink(root.path(), root.path().join("alias"))?;
        assert_rejected(
            validate(&root.path().join("alias/attack"), json!([PROOF_PATH])),
            "invalid_evidence_path",
            "attack directory",
        );
        fs::hard_link(attack.join(PROOF_PATH), root.path().join("other"))?;
        assert_rejected(
            validate(&attack, json!([PROOF_PATH])),
            "invalid_evidence_path",
            "hard link",
        );
        Ok(())
    }

    #[test]
    fn reject_a_store_sealed_probe_without_a_marker() -> TestResult {
        let root = build_attack()?;
        let run = root.path().join("research/probes/sample/first");
        fs::create_dir_all(&run)?;
        let attack = run.join("attack");
        fs::rename(root.path().join("attack"), &attack)?;
        write_checked_unit(&attack, json!([PROOF_PATH]))?;
        let store = crate::store::ResearchStore::open(root.path(), true)?;
        store.mutate("probe", json!({}), 0, "seal-first", |tx| {
            tx.put_record(
                "probe_launch",
                "sample:first",
                json!({
                    "run_dir": "research/probes/sample/first",
                    "sealed_run_dir": true,
                }),
            )?;
            Ok(json!({}))
        })?;
        assert!(!run.join(".sealed").exists());
        assert_rejected(
            validate(&attack, json!([PROOF_PATH])),
            "artifact_sealed",
            "unit",
        );
        assert_rejected(
            verify_unit_stamp_read_only(&attack, 1, false),
            "artifact_sealed",
            "unit",
        );
        Ok(())
    }

    #[test]
    fn reject_reserved_unit_evidence_paths() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        for path in [
            ".SeArCh/tree.json",
            ".EXACTORY/ledger",
            "research/sources/sealed/data",
            "notes/Research/Probes/run/data",
            "units/1/Check-Unit.json",
            "verifier-key-backup",
            "notes/verified-steps/file",
        ] {
            let file = attack.join(path);
            fs::create_dir_all(file.parent().ok_or("missing parent")?)?;
            fs::write(file, "data")?;
            assert_rejected(
                validate(&attack, json!([path])),
                "invalid_evidence_path",
                path,
            );
        }
        for path in ["C:proof", "a/b:c", "a\\b", "a\nb", "a\u{7f}b"] {
            assert!(!is_confined_path(path), "{path:?}");
        }
        assert_rejected(
            validate(&attack, json!([format!("{PROOF_PATH}\n")])),
            "invalid_evidence_path",
            PROOF_PATH,
        );
        Ok(())
    }

    #[test]
    fn reject_oversized_unit_metadata_before_parsing() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        File::create(attack.join(STAMP_PATH))?.set_len(16 * 1024 * 1024 + 1)?;
        assert_rejected(
            verify_unit_stamp_read_only(&attack, 1, false),
            "invalid_unit_stamp",
            "16 MiB",
        );
        Ok(())
    }

    #[test]
    fn e12_e13_e18_reject_unconfined_paths_directories_and_reserved_names() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        build_step(&attack)?;
        for entry in [
            "/x",
            "../x",
            "a/../x",
            ".",
            "./x",
            "a/./x",
            "a//b",
            "a/",
            "a\\b",
            "x\0",
            "units/1",
            "deterministic",
            "deterministic/",
            "deterministic/..",
            "deterministic//step-1",
            RESULT_PATH,
        ] {
            assert_rejected(
                validate(&attack, json!([entry])),
                "invalid_evidence_path: unit.json evidence[0]",
                &attack.display().to_string(),
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn e13_reject_socket_before_open() -> TestResult {
        use std::os::unix::net::{UnixListener, UnixStream};

        let root = build_attack()?;
        let attack = root.path().join("attack");
        match UnixListener::bind(attack.join("sock")) {
            Ok(_listener) => assert_rejected(
                validate(&attack, json!(["sock"])),
                "invalid_evidence_path:",
                "must be a regular file",
            ),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                // Some sandboxes prohibit bind. Exercise the same pre-open
                // check against the actual mode of an unnamed socket.
                let (socket, _peer) = UnixStream::pair()?;
                let actual = FileType::from_raw_mode(fstat(&socket)?.st_mode);
                assert_eq!(actual, FileType::Socket);
                assert!(Directory::validate_entry_type(actual, FileType::RegularFile).is_err());
            }
            Err(err) => return Err(err.into()),
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn e13_e14_reject_fifo_devices_and_links() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(attack.join("fifo"))
                .status()?
                .success()
        );
        assert!(
            Directory::open_root(Path::new("/dev"))?
                .open_file("null")
                .is_err()
        );
        symlink(PROOF_PATH, attack.join("leaf"))?;
        symlink("units/1", attack.join("dir"))?;
        symlink("missing", attack.join("dangling"))?;
        for entry in ["fifo", "leaf", "dir/ORTHANT.md", "dangling"] {
            assert_rejected(
                validate(&attack, json!([entry])),
                "invalid_evidence_path:",
                entry,
            );
        }
        build_step(&attack)?;
        fs::rename(attack.join("fifo"), attack.join(RESULT_PATH))?;
        assert_rejected(
            validate(&attack, json!(["step-1"])),
            "invalid_evidence_path:",
            RESULT_PATH,
        );
        Ok(())
    }

    #[test]
    fn reject_metadata_bytes_that_do_not_declare_the_supplied_evidence() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        let doc = build_unit(json!([]));
        let other = build_unit(json!([PROOF_PATH])).to_string();
        let duplicate = doc.to_string().replacen('{', "{\"evidence\":[],", 1);
        for raw in [other, duplicate] {
            assert_rejected(
                validate_and_hash_unit_evidence(
                    &attack,
                    1,
                    raw.as_bytes(),
                    &doc,
                    &[json!({"move":1})],
                ),
                "unit.json",
                "unit.json",
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn e15_reject_links_at_every_stamp_component() -> TestResult {
        for link in ["", "units", "units/1", UNIT_PATH, STAMP_PATH] {
            let root = build_attack()?;
            let attack = root.path().join("attack");
            write_checked_unit(&attack, json!([]))?;
            verify_unit_stamp_read_only(&attack, 1, false)?;
            let path = if link.is_empty() {
                attack.clone()
            } else {
                attack.join(link)
            };
            let real = root.path().join("real");
            fs::rename(&path, &real)?;
            symlink(&real, &path)?;
            assert!(
                verify_unit_stamp_read_only(&attack, 1, false).is_err(),
                "{link}"
            );
        }
        Ok(())
    }

    #[test]
    fn e08_e16_e17_prefer_steps_and_bind_each_artifact_once() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        fs::write(attack.join("step-1"), "direct")?;
        assert_eq!(
            validate(&attack, json!(["step-1"]))?.evidence_manifest[0].path,
            "step-1"
        );
        build_step(&attack)?;
        fs::write(attack.join(LOG_PATH), b"abc")?;
        fs::write(attack.join(RECEIPT_PATH), "{}")?;
        fs::write(attack.join("deterministic/step-1/cache"), "ignored")?;
        let aliases = [
            "step-1",
            "deterministic/step-1",
            "deterministic/step-1/",
            "deterministic/step-1///",
        ];
        let unit = validate(&attack, json!(aliases))?;
        for alias in aliases {
            assert_eq!(
                validate(&attack, json!([alias]))?.evidence_manifest,
                unit.evidence_manifest
            );
        }
        assert_eq!(
            unit.evidence_manifest
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            [LOG_PATH, RESULT_PATH, RECEIPT_PATH]
        );
        assert_eq!(unit.evidence_manifest[0].sha256, ABC_DIGEST);
        assert_eq!(
            unit.evidence_manifest[1].sha256,
            compute_sha256_hex(b"{ \"status\": \"pass\" }\n")
        );
        Ok(())
    }

    #[test]
    fn e19_require_strict_result_with_status() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        fs::create_dir_all(attack.join("deterministic/step-1"))?;
        for bytes in [
            None,
            Some(&b"{"[..]),
            Some(b"\xff"),
            Some(b"{}"),
            Some(br#"{"status":1}"#),
            Some(br#"{"status":" "}"#),
            Some(br#"{"status":"pass","status":"pass"}"#),
        ] {
            if let Some(bytes) = bytes {
                fs::write(attack.join(RESULT_PATH), bytes)?;
            }
            assert_rejected(
                validate(&attack, json!([PROOF_PATH, "step-1"])),
                "invalid_deterministic_evidence: unit.json evidence[1]",
                "result.json",
            );
        }
        assert_rejected(
            validate(&attack, json!(["absent"])),
            "invalid_deterministic_evidence:",
            "absent",
        );
        Ok(())
    }

    #[test]
    fn e20_e21_require_computational_form_for_nonpass() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        build_step(&attack)?;
        fs::write(attack.join(RESULT_PATH), br#"{"status":"fail"}"#)?;
        let mut doc = build_unit(json!(["step-1"]));
        assert_rejected(
            validate_doc(&attack, &doc),
            "invalid_deterministic_evidence:",
            "counterexample-or-computational-evidence",
        );
        doc["form"] = json!("counterexample-or-computational-evidence");
        assert_eq!(validate_doc(&attack, &doc)?.evidence_manifest.len(), 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn e22_reject_symlinks_in_step_and_companions() -> TestResult {
        for link in [
            "deterministic",
            "deterministic/step-1",
            RESULT_PATH,
            LOG_PATH,
            RECEIPT_PATH,
        ] {
            let root = build_attack()?;
            let attack = root.path().join("attack");
            build_step(&attack)?;
            fs::write(attack.join(LOG_PATH), "inspection")?;
            fs::write(attack.join(RECEIPT_PATH), "{}")?;
            let real = root.path().join("real");
            fs::rename(attack.join(link), &real)?;
            symlink(&real, attack.join(link))?;
            for entry in ["step-1", "deterministic/step-1"] {
                assert_rejected(
                    validate(&attack, json!([entry])),
                    "invalid_evidence_path:",
                    "symlink",
                );
            }
        }
        Ok(())
    }

    #[test]
    fn validate_semantics_and_sorted_unique_ledger() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        for (field, value) in [
            ("statement", json!(" ")),
            ("novelty", Value::Null),
            ("form", json!("unlisted")),
            ("moves", json!([])),
            ("moves", json!([2])),
            ("moves", json!(["1"])),
            ("costs", json!([1])),
            ("costs", json!([" "])),
            ("costs", json!(["extra"])),
            ("costs", Value::Null),
        ] {
            let mut doc = build_unit(json!([]));
            doc[field] = value;
            assert!(validate_doc(&attack, &doc).is_err(), "{doc}");
        }
        let journal = [
            json!({"move":1,"costs_paid":["object","constructivity"]}),
            json!({"move":2,"costs_paid":["object"]}),
        ];
        let check = |unit: &Value| {
            validate_and_hash_unit_evidence(&attack, 1, unit.to_string().as_bytes(), unit, &journal)
        };
        let mut unit = build_unit(json!([]));
        unit["moves"] = json!([1, 2]);
        for costs in [
            json!([]),
            json!(["object", "constructivity"]),
            json!(["constructivity", "object", "object"]),
        ] {
            unit["costs"] = costs;
            assert_rejected(check(&unit), "unit.json costs", "sorted unique");
        }
        unit["costs"] = json!(["constructivity", " object "]);
        check(&unit)?;
        for form in ["full-proof", "second-proof", "algorithm", "counterexample"] {
            unit["form"] = json!(form);
            assert_rejected(check(&unit), "form", "forbids");
        }
        fs::write(attack.join("units/INVENTORY.md"), "")?;
        assert_rejected(
            validate(&attack, json!([])),
            "units/INVENTORY.md",
            "non-empty",
        );
        Ok(())
    }

    #[test]
    fn e24_e25_e26_hash_raw_metadata_and_reproduce_stamps_across_roots() -> TestResult {
        let root = build_attack()?;
        let other = build_attack()?;
        let attack = root.path().join("attack");
        let doc = build_unit(json!([PROOF_PATH]));
        let raw = format!("{}\n", doc);
        let first = validate_doc(&attack, &doc)?;
        let second = validate_and_hash_unit_evidence(
            &attack,
            1,
            raw.as_bytes(),
            &doc,
            &[json!({"move":1})],
        )?;
        assert_ne!(first.unit_sha256, second.unit_sha256);
        assert_eq!(second.unit_sha256, compute_sha256_hex(raw.as_bytes()));
        assert_eq!(first.evidence_sha256, second.evidence_sha256);
        for path in [&attack, &other.path().join("attack")] {
            let stamp = write_checked_unit(path, json!([PROOF_PATH]))?;
            assert_eq!(stamp, serde_json::to_value(&first)?);
            assert_eq!(
                fs::read_to_string(path.join(STAMP_PATH))?,
                encode_canonical_json(&format_check_unit_stamp_value(&first))?
            );
        }
        Ok(())
    }

    #[test]
    fn e27_reject_old_stamp_after_failed_recheck_without_writing() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        let evidence = json!([PROOF_PATH]);
        write_checked_unit(&attack, evidence.clone())?;
        let before = fs::read(attack.join(STAMP_PATH))?;
        fs::remove_file(attack.join(PROOF_PATH))?;
        assert!(validate(&attack, evidence).is_err());
        for full in [true, false] {
            assert_rejected(
                verify_unit_stamp_read_only(&attack, 1, full),
                "stale_unit_evidence:",
                PROOF_PATH,
            );
        }
        assert!(collect_unit_bound_evidence_rel_paths(&attack, 1).is_err());
        assert_eq!(fs::read(attack.join(STAMP_PATH))?, before);
        Ok(())
    }

    #[test]
    fn e28_e29_preserve_legacy_gate_and_finish_semantics() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        for (doc, complete) in [
            (br#"{"id":1}"#.to_vec(), false),
            (serde_json::to_vec(&build_unit(json!([PROOF_PATH])))?, true),
        ] {
            let digest = compute_sha256_hex(&doc);
            let stamp = json!({"unit_sha256":digest}).to_string();
            fs::write(attack.join(UNIT_PATH), &doc)?;
            fs::write(attack.join(STAMP_PATH), &stamp)?;
            let checked = verify_unit_stamp_read_only(&attack, 1, false)?;
            assert_eq!(checked.standing, UnitStampStanding::LegacyMetadataOnly);
            assert_eq!(checked.unit_sha256, digest);
            assert!(checked.evidence_manifest.is_empty());
            assert_eq!(
                collect_unit_bound_evidence_rel_paths(&attack, 1)?,
                [UNIT_PATH]
            );
            let full = verify_unit_stamp_read_only(&attack, 1, true);
            if complete {
                let verified = full?;
                assert_eq!(verified.standing, UnitStampStanding::LegacyMetadataOnly);
                assert_eq!(verified.evidence_manifest[0].path, PROOF_PATH);
                fs::write(
                    attack.join("journal.jsonl"),
                    b"{\"move\":1,\"costs_paid\":[\"object\"]}\n",
                )?;
                assert_rejected(
                    verify_unit_stamp_read_only(&attack, 1, true),
                    "unit.json costs",
                    "object",
                );
            } else {
                assert!(full.is_err());
            }
            fs::write(attack.join(UNIT_PATH), [doc, vec![b'\n']].concat())?;
            assert_rejected(
                verify_unit_stamp_read_only(&attack, 1, false),
                "stale_unit_metadata:",
                "unit.json",
            );
            assert_eq!(fs::read_to_string(attack.join(STAMP_PATH))?, stamp);
        }
        Ok(())
    }

    #[test]
    fn e30_reject_invalid_stamps_without_legacy_fallback() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        assert!(verify_unit_stamp_read_only(&attack, 1, false).is_err());
        let stamp = write_checked_unit(&attack, json!([PROOF_PATH]))?;
        let sha = &stamp["unit_sha256"];
        let path = attack.join(STAMP_PATH);
        let reject = |bytes: &[u8]| -> TestResult {
            fs::write(&path, bytes)?;
            assert_rejected(
                verify_unit_stamp_read_only(&attack, 1, false),
                "invalid_unit_stamp:",
                STAMP_PATH,
            );
            Ok(())
        };
        reject(b"{")?;
        reject(b"\xff")?;
        reject(format!(r#"{{"unit_sha256":{sha},"unit_sha256":{sha}}}"#).as_bytes())?;
        for bad in [
            json!({}),
            json!({"unit_sha256":"bad"}),
            json!({"unit_sha256":null}),
            json!({"unit_sha256":sha, "unknown":true}),
            json!({"unit_sha256":sha, "evidence_sha256":ABC_DIGEST}),
            json!({"unit_sha256":sha, "evidence_manifest":[]}),
            json!({"unit_sha256":sha, "evidence_manifest":null}),
            json!({"unit_sha256":sha, "evidence_sha256":null, "evidence_manifest":null}),
        ] {
            reject(&serde_json::to_vec(&bad)?)?;
        }
        for (field, value) in [
            ("unknown", json!(true)),
            ("evidence_sha256", Value::Null),
            ("unit_sha256", json!(ABC_DIGEST.to_uppercase())),
            ("evidence_sha256", json!("g".repeat(64))),
            ("evidence_manifest", Value::Null),
            ("evidence_manifest", json!({})),
            ("evidence_manifest", json!([[PROOF_PATH, ABC_DIGEST, 3]])),
        ] {
            let mut bad = stamp.clone();
            bad[field] = value;
            reject(&serde_json::to_vec(&bad)?)?;
        }
        for (field, value) in [
            ("size_bytes", json!(-1)),
            ("sha256", json!("short")),
            ("extra", json!(true)),
            ("path", json!("../file")),
            ("path", json!("/file")),
            ("path", json!(" ")),
            ("path", Value::Null),
        ] {
            let mut bad = stamp.clone();
            bad["evidence_manifest"][0][field] = value;
            reject(&serde_json::to_vec(&bad)?)?;
        }
        let record = &stamp["evidence_manifest"][0];
        for extra in [PROOF_PATH, "a.md"] {
            let mut bad = stamp.clone();
            bad["evidence_manifest"] =
                json!([record, {"path":extra, "sha256":ABC_DIGEST,"size_bytes":3}]);
            reject(&serde_json::to_vec(&bad)?)?;
        }
        Ok(())
    }

    #[test]
    fn e31_compare_all_three_fields_independently() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        let stamp = write_checked_unit(&attack, json!([PROOF_PATH]))?;
        for (pointer, value) in [
            ("/unit_sha256", json!("0".repeat(64))),
            ("/evidence_sha256", json!("0".repeat(64))),
            ("/evidence_manifest/0/size_bytes", json!(4)),
            ("/evidence_manifest/0/sha256", json!("0".repeat(64))),
            ("/evidence_manifest", json!([])),
        ] {
            let mut bad = stamp.clone();
            *bad.pointer_mut(pointer).ok_or("missing stamp field")? = value;
            fs::write(attack.join(STAMP_PATH), serde_json::to_vec(&bad)?)?;
            let code = if pointer == "/unit_sha256" {
                "stale_unit_metadata:"
            } else {
                "stale_unit_evidence:"
            };
            assert_rejected(
                verify_unit_stamp_read_only(&attack, 1, true),
                code,
                "units/1",
            );
        }
        Ok(())
    }

    #[test]
    fn e32_never_read_manifest_only_paths() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        let mut stamp = write_checked_unit(&attack, json!([]))?;
        let path = attack.join("injected");
        fs::write(&path, b"abc")?;
        fs::File::open(&path)?
            .set_times(fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH))?;
        let accessed = fs::metadata(&path)?.accessed()?;
        stamp["evidence_manifest"] =
            json!([{"path":"injected","sha256":ABC_DIGEST,"size_bytes":3}]);
        stamp["evidence_sha256"] = json!(compute_canonical_digest(&stamp["evidence_manifest"])?);
        fs::write(attack.join(STAMP_PATH), serde_json::to_vec(&stamp)?)?;
        assert_rejected(
            verify_unit_stamp_read_only(&attack, 1, false),
            "stale_unit_evidence:",
            "injected",
        );
        assert!(collect_unit_bound_evidence_rel_paths(&attack, 1).is_err());
        assert_eq!(fs::metadata(&path)?.accessed()?, accessed);
        Ok(())
    }

    #[test]
    fn e41_e46_verify_bound_paths_and_detect_step_changes_read_only() -> TestResult {
        let root = build_attack()?;
        let attack = root.path().join("attack");
        build_step(&attack)?;
        fs::write(attack.join(RECEIPT_PATH), "{}")?;
        write_checked_unit(&attack, json!(["step-1", PROOF_PATH]))?;
        let before = fs::read(attack.join(STAMP_PATH))?;
        let checked = verify_unit_stamp_read_only(&attack, 1, true)?;
        assert_eq!(checked.standing, UnitStampStanding::EvidenceBound);
        let mut paths = collect_unit_bound_evidence_rel_paths(&attack, 1)?;
        paths.sort();
        assert_eq!(paths, [RESULT_PATH, RECEIPT_PATH, PROOF_PATH, UNIT_PATH]);
        fs::write(attack.join(LOG_PATH), "new")?;
        assert_rejected(
            verify_unit_stamp_read_only(&attack, 1, false),
            "stale_unit_evidence:",
            LOG_PATH,
        );
        fs::remove_file(attack.join(LOG_PATH))?;
        for (file, data) in [
            (RESULT_PATH, r#"{"status":"pass"}"#),
            (RECEIPT_PATH, "tampered"),
        ] {
            let raw = fs::read(attack.join(file))?;
            fs::write(attack.join(file), data)?;
            assert_rejected(
                verify_unit_stamp_read_only(&attack, 1, true),
                "stale_unit_evidence:",
                file,
            );
            fs::write(attack.join(file), raw)?;
        }
        fs::remove_file(attack.join(RECEIPT_PATH))?;
        assert_rejected(
            verify_unit_stamp_read_only(&attack, 1, false),
            "stale_unit_evidence:",
            RECEIPT_PATH,
        );
        fs::remove_file(attack.join(RESULT_PATH))?;
        fs::remove_dir(attack.join("deterministic/step-1"))?;
        assert_rejected(
            verify_unit_stamp_read_only(&attack, 1, false),
            "stale_unit_evidence:",
            RESULT_PATH,
        );
        assert_eq!(fs::read(attack.join(STAMP_PATH))?, before);
        Ok(())
    }
}
