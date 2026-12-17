use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::CLI_VERSION_STR;
use crate::assets::compute_constitution_sha256;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_sha256_hex, ensure_private_dir, open_verified_regular_file, read_regular_file,
    read_regular_file_capped, write_atomic_bytes,
};
use crate::lab::{RuntimeStamp, is_legacy_sqlite_workspace};
use crate::validation::parse_strict_json;

pub const STORE_SCHEMA_VERSION: u32 = 2;
pub const MAX_INPUT_DEPTH: usize = 32;
pub const MAX_STORED_DEPTH: usize = 100;
pub const DEFAULT_CONTENTION_MAX_RETRIES: usize = 5;
const VERIFY_STREAM_BUFFER_BYTES: usize = 64 * 1024;
const STORE_FILE_REL: &str = ".exactory/store-v2.json";
const STORE_LOCK_REL: &str = ".exactory/store-v2.lock";
const WORKSPACE_INIT_LOCK_REL: &str = ".exactory/workspace-init.lock";
pub(crate) const OBJECTS_DIR_REL: &str = "research/sources/objects";
pub(crate) const SEALED_DIR_REL: &str = "research/sources/sealed";

#[must_use]
pub(crate) fn is_sealed_source_rel_path(rel: &str) -> bool {
    let mut normalized = rel.trim().replace('\\', "/");
    while let Some(stripped) = normalized.strip_prefix("./") {
        normalized = stripped.to_string();
    }
    let trimmed = normalized.trim_end_matches('/');
    trimmed == SEALED_DIR_REL || trimmed.starts_with(&format!("{SEALED_DIR_REL}/"))
}

pub(crate) fn normalize_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(comp.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

pub const SEALED_PROBE_MARKER_FILE_NAME: &str = ".sealed";

fn is_probe_marker_present_or_unreadable(marker: &Path) -> bool {
    match fs::symlink_metadata(marker) {
        Ok(_) => true,
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        // Fail closed on any I/O or permission error inspecting the sealed marker (P1-6).
        Err(_) => true,
    }
}

fn is_probe_run_sealed_in_store(workspace: &Path, probe_id: &str, run_tag: &str) -> bool {
    let store_path = workspace.join(".exactory").join("store-v2.json");
    match fs::symlink_metadata(&store_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return true;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    }
    let Ok(store) = ResearchStore::open(workspace, false) else {
        return true;
    };
    let Ok(snap) = store.load_snapshot() else {
        return true;
    };
    let expected_run_dir = format!("research/probes/{probe_id}/{run_tag}");
    let run_key = format!("{probe_id}:{run_tag}");
    let mut confirmed_unsealed_launch = false;
    let mut legacy_launch_without_seal_flags = false;
    let mut legacy_probe_unsealed = false;
    let mut legacy_artifact_unsealed = false;
    for kind in ["probe_launch", "probe_intent", "probe", "probe_artifact"] {
        for (rec_key, rec) in snap.list_kind(kind) {
            let rec_id = rec.get("id").and_then(Value::as_str).unwrap_or("");
            let rec_probe_id = rec.get("probe_id").and_then(Value::as_str).unwrap_or("");
            let rec_run_dir = rec.get("run_dir").and_then(Value::as_str).unwrap_or("");
            let rec_run_key = rec.get("run_key").and_then(Value::as_str).unwrap_or("");
            // P2-3: Prefer exact run identity (run_dir / run_key) whenever present or keyed by
            // run_key (probe_launch, probe_artifact) so historical sealed runs cannot leak onto
            // sibling unsealed runs sharing the same probe_id.
            let matches_run = match kind {
                "probe_launch" | "probe_artifact" => {
                    rec_run_dir == expected_run_dir
                        || rec_key == run_key
                        || rec_id == run_key
                        || rec_run_key == run_key
                }
                "probe" => {
                    if !rec_run_dir.is_empty() {
                        rec_run_dir == expected_run_dir
                    } else if !rec_run_key.is_empty() {
                        rec_run_key == run_key
                    } else {
                        rec_id == probe_id || rec_probe_id == probe_id
                    }
                }
                "probe_intent" => {
                    if !rec_run_dir.is_empty() {
                        rec_run_dir == expected_run_dir
                    } else if !rec_run_key.is_empty() {
                        rec_run_key == run_key
                    } else {
                        rec_id == probe_id || rec_probe_id == probe_id
                    }
                }
                _ => false,
            };
            if !matches_run {
                continue;
            }
            if rec.get("outputs_unread").and_then(Value::as_bool) == Some(true)
                || rec.get("sealed_run_dir").and_then(Value::as_bool) == Some(true)
                || rec.get("sealed").and_then(Value::as_bool) == Some(true)
            {
                return true;
            }
            if kind == "probe_launch" && rec_run_dir == expected_run_dir {
                let has_unread = rec.get("outputs_unread").is_some_and(|v| !v.is_null());
                let has_sealed_dir = rec.get("sealed_run_dir").is_some_and(|v| !v.is_null());
                if rec.get("outputs_unread").and_then(Value::as_bool) == Some(false)
                    && rec.get("sealed_run_dir").and_then(Value::as_bool) == Some(false)
                {
                    confirmed_unsealed_launch = true;
                } else if !has_unread
                    && !has_sealed_dir
                    && rec_key == run_key
                    && rec_id == run_key
                    && rec_probe_id == probe_id
                {
                    // Genuine 0.95.0 probe_launch schema lacks outputs_unread/sealed_run_dir;
                    // permit unsealed classification only when terminal probe and probe_artifact
                    // agree on exact run_key with affirmative unsealed standing (P2-2).
                    legacy_launch_without_seal_flags = true;
                }
            } else if kind == "probe"
                && rec_id == probe_id
                && rec_run_key == run_key
                && rec.get("outputs_unread").and_then(Value::as_bool) == Some(false)
            {
                legacy_probe_unsealed = true;
            } else if kind == "probe_artifact"
                && rec_key == run_key
                && rec_id == run_key
                && rec_probe_id == probe_id
                && rec.get("sealed").and_then(Value::as_bool) == Some(false)
            {
                legacy_artifact_unsealed = true;
            }
        }
    }
    let confirmed_legacy_unsealed =
        legacy_launch_without_seal_flags && legacy_probe_unsealed && legacy_artifact_unsealed;
    // Fail closed unless a committed launch affirmatively classifies this exact run directory
    // as non-sealed under either current (0.95.1) or verified historical (0.95.0) schema (P1-6, P2-2).
    !(confirmed_unsealed_launch || confirmed_legacy_unsealed)
}

fn has_sealed_path_components(path: &Path) -> bool {
    let mut prefix = PathBuf::new();
    let mut ancestor_prefixes: Vec<PathBuf> = Vec::new();
    let mut comps: Vec<String> = Vec::new();
    for comp in path.components() {
        let before_comp = prefix.clone();
        prefix.push(comp.as_os_str());
        if let std::path::Component::Normal(os) = comp {
            ancestor_prefixes.push(before_comp);
            comps.push(os.to_string_lossy().to_string());
            let len = comps.len();
            if len >= 3
                && comps[len - 3] == "research"
                && comps[len - 2] == "sources"
                && comps[len - 1] == "sealed"
            {
                return true;
            }
            if len >= 4 && comps[len - 4] == "research" && comps[len - 3] == "probes" {
                let marker = prefix.join(SEALED_PROBE_MARKER_FILE_NAME);
                if is_probe_marker_present_or_unreadable(&marker) {
                    return true;
                }
                let ws_root = &ancestor_prefixes[len - 4];
                if is_probe_run_sealed_in_store(ws_root, &comps[len - 2], &comps[len - 1]) {
                    return true;
                }
            }
        }
    }
    false
}

fn is_inside_sealed_probe_run_dir(root: &Path, rel_path: &str) -> bool {
    let trimmed = rel_path.trim_start_matches("./");
    let Some(rest) = trimmed.strip_prefix("research/probes/") else {
        return false;
    };
    let mut comps = rest.split('/').filter(|c| !c.is_empty());
    let (Some(probe_id), Some(run_tag)) = (comps.next(), comps.next()) else {
        return false;
    };
    let marker = root
        .join("research")
        .join("probes")
        .join(probe_id)
        .join(run_tag)
        .join(SEALED_PROBE_MARKER_FILE_NAME);
    is_probe_marker_present_or_unreadable(&marker)
        || is_probe_run_sealed_in_store(root, probe_id, run_tag)
}

pub fn reject_sealed_path_with_base(
    workspace: Option<&Path>,
    base_dir: &Path,
    path: &Path,
    label: &str,
) -> CoreResult<PathBuf> {
    if let Some(ws) = workspace {
        let resolved = reject_sealed_workspace_path_with_base(ws, base_dir, path, label)?;
        let norm = normalize_lexical_path(&resolved);
        if has_sealed_path_components(&resolved) || has_sealed_path_components(&norm) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing to read sealed artifact for {label} ('{}')",
                path.display()
            )));
        }
        return Ok(resolved);
    }
    let candidate_abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    };
    let candidate_norm = normalize_lexical_path(&candidate_abs);
    if has_sealed_path_components(&candidate_abs) || has_sealed_path_components(&candidate_norm) {
        return Err(CoreError::Validation(format!(
            "artifact_sealed: refusing to read sealed artifact for {label} ('{}')",
            path.display()
        )));
    }
    if let Ok(canon) = fs::canonicalize(&candidate_abs) {
        if has_sealed_path_components(&canon) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing to read sealed artifact for {label} ('{}')",
                path.display()
            )));
        }
    } else if let Ok(link_target) = fs::read_link(&candidate_abs) {
        let resolved_link = if link_target.is_absolute() {
            link_target
        } else {
            candidate_abs
                .parent()
                .map_or_else(|| link_target.clone(), |p| p.join(&link_target))
        };
        let norm_link = normalize_lexical_path(&resolved_link);
        if has_sealed_path_components(&resolved_link) || has_sealed_path_components(&norm_link) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing to read sealed artifact for {label} ('{}')",
                path.display()
            )));
        }
    }
    Ok(candidate_abs)
}

pub fn reject_sealed_workspace_path_with_base(
    workspace: &Path,
    base_dir: &Path,
    path: &Path,
    label: &str,
) -> CoreResult<PathBuf> {
    let ws_canon = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let sealed_root = ws_canon.join(SEALED_DIR_REL);
    let candidate_abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    };
    let candidate_norm = normalize_lexical_path(&candidate_abs);
    let ws_norm = normalize_lexical_path(workspace);
    let ws_canon_norm = normalize_lexical_path(&ws_canon);
    for (root, cand) in [
        (workspace, &candidate_abs),
        (&ws_norm, &candidate_norm),
        (&ws_canon, &candidate_abs),
        (&ws_canon_norm, &candidate_norm),
    ] {
        if let Ok(rel) = cand.strip_prefix(root) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if is_sealed_source_rel_path(&rel_str) || is_inside_sealed_probe_run_dir(root, &rel_str)
            {
                return Err(CoreError::Validation(format!(
                    "artifact_sealed: refusing to read sealed artifact for {label} ('{rel_str}')"
                )));
            }
        }
    }
    if has_sealed_path_components(&candidate_abs) || has_sealed_path_components(&candidate_norm) {
        return Err(CoreError::Validation(format!(
            "artifact_sealed: refusing to read sealed artifact for {label} ('{}')",
            path.display()
        )));
    }
    if let Ok(canon) = fs::canonicalize(&candidate_abs) {
        if canon.starts_with(&sealed_root) || has_sealed_path_components(&canon) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing to read sealed artifact for {label} ('{}')",
                path.display()
            )));
        }
        if let Ok(rel) = canon.strip_prefix(&ws_canon) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if is_inside_sealed_probe_run_dir(&ws_canon, &rel_str) {
                return Err(CoreError::Validation(format!(
                    "artifact_sealed: refusing to read sealed artifact for {label} ('{rel_str}')"
                )));
            }
        }
    } else if let Ok(link_target) = fs::read_link(&candidate_abs) {
        let resolved_link = if link_target.is_absolute() {
            link_target
        } else {
            candidate_abs
                .parent()
                .map_or_else(|| link_target.clone(), |p| p.join(&link_target))
        };
        let norm_link = normalize_lexical_path(&resolved_link);
        if has_sealed_path_components(&resolved_link) || has_sealed_path_components(&norm_link) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing to read sealed artifact for {label} ('{}')",
                path.display()
            )));
        }
    }
    Ok(candidate_abs)
}

pub(crate) fn reject_sealed_workspace_path(
    workspace: &Path,
    path: &Path,
    label: &str,
) -> CoreResult<()> {
    let _ = reject_sealed_workspace_path_with_base(workspace, workspace, path, label)?;
    Ok(())
}

pub fn read_non_sealed_regular_file(
    workspace: &Path,
    base_dir: &Path,
    path: &Path,
    label: &str,
) -> CoreResult<(PathBuf, Vec<u8>)> {
    let resolved = reject_sealed_workspace_path_with_base(workspace, base_dir, path, label)?;
    let bytes = read_regular_file(&resolved)?;
    Ok((resolved, bytes))
}

pub fn read_non_sealed_regular_file_any(
    workspace: Option<&Path>,
    base_dir: &Path,
    path: &Path,
    label: &str,
) -> CoreResult<(PathBuf, Vec<u8>)> {
    let resolved = reject_sealed_path_with_base(workspace, base_dir, path, label)?;
    let bytes = read_regular_file(&resolved)?;
    Ok((resolved, bytes))
}

pub(crate) fn read_non_sealed_regular_file_capped(
    workspace: &Path,
    base_dir: &Path,
    path: &Path,
    max_bytes: u64,
    label: &str,
) -> CoreResult<(PathBuf, Vec<u8>)> {
    let resolved = reject_sealed_workspace_path_with_base(workspace, base_dir, path, label)?;
    let bytes = read_regular_file_capped(&resolved, max_bytes)?;
    Ok((resolved, bytes))
}

#[derive(Debug)]
pub struct FileLockGuard(File);

impl FileLockGuard {
    pub fn from_locked_file(file: File) -> Self {
        Self(file)
    }

    pub fn try_clone_file(&self) -> io::Result<File> {
        self.0.try_clone()
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub fn acquire_workspace_init_lock(workspace_root: &Path) -> CoreResult<FileLockGuard> {
    let lock_path = workspace_root.join(WORKSPACE_INIT_LOCK_REL);
    if let Some(parent) = lock_path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let file = opts
        .open(&lock_path)
        .map_err(|e| CoreError::format_io(&lock_path, e))?;
    file.lock()
        .map_err(|e| CoreError::format_io(&lock_path, e))?;
    Ok(FileLockGuard::from_locked_file(file))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactRef {
    pub sha256: String,
    pub path: String,
    pub size: u64,
    pub media_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredRecord {
    pub value: Value,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoreChange {
    pub kind: String,
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoreEvent {
    pub revision: u64,
    pub request_id: String,
    pub operation: String,
    pub payload: Value,
    pub changes: Vec<StoreChange>,
    pub result: Value,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoreReceipt {
    pub revision: u64,
    pub response: Value,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreSnapshot {
    pub schema_version: u32,
    pub revision: u64,
    pub runtime: RuntimeStamp,
    pub records: BTreeMap<String, BTreeMap<String, StoredRecord>>,
    pub events: Vec<StoreEvent>,
    pub receipts: BTreeMap<String, StoreReceipt>,
}

impl StoreSnapshot {
    #[must_use]
    pub fn get_record(&self, kind: &str, key: &str) -> Option<&Value> {
        self.records.get(kind)?.get(key).map(|r| &r.value)
    }

    #[must_use]
    pub fn records_of_kind(&self, kind: &str) -> Option<&BTreeMap<String, StoredRecord>> {
        self.records.get(kind)
    }

    pub fn list_kind(&self, kind: &str) -> BTreeMap<String, Value> {
        self.records
            .get(kind)
            .map(|m| {
                m.iter()
                    .map(|(k, r)| (k.clone(), r.value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn find_latest_record(&self, kind: &str) -> Option<&Value> {
        self.events
            .iter()
            .rev()
            .flat_map(|event| event.changes.iter().rev())
            .filter(|change| change.kind == kind)
            .find_map(|change| self.get_record(kind, &change.key))
            .or_else(|| {
                self.records
                    .get(kind)
                    .and_then(|entries| entries.values().last())
                    .map(|record| &record.value)
            })
    }
}

#[derive(Debug, Clone)]
pub struct StoreTx {
    records: BTreeMap<String, BTreeMap<String, StoredRecord>>,
    events: Vec<StoreEvent>,
    changes: Vec<StoreChange>,
}

impl StoreTx {
    #[must_use]
    pub fn events(&self) -> &[StoreEvent] {
        &self.events
    }

    #[must_use]
    pub fn get_record(&self, kind: &str, key: &str) -> Option<&Value> {
        self.records.get(kind)?.get(key).map(|r| &r.value)
    }

    #[must_use]
    pub fn records_of_kind(&self, kind: &str) -> Option<&BTreeMap<String, StoredRecord>> {
        self.records.get(kind)
    }

    pub fn list_kind(&self, kind: &str) -> BTreeMap<String, Value> {
        self.records
            .get(kind)
            .map(|m| {
                m.iter()
                    .map(|(k, r)| (k.clone(), r.value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn put_record(&mut self, kind: &str, key: &str, value: Value) -> CoreResult<()> {
        if kind.trim().is_empty() || key.trim().is_empty() {
            return Err(CoreError::Validation(
                "record kind and key must be non-empty".into(),
            ));
        }
        if !value.is_object() {
            return Err(CoreError::Validation(format!(
                "record {kind}/{key} value must be a JSON object"
            )));
        }
        check_json_depth(&value, MAX_STORED_DEPTH)?;
        let digest = compute_canonical_digest(&value)?;
        self.records.entry(kind.to_string()).or_default().insert(
            key.to_string(),
            StoredRecord {
                value: value.clone(),
                digest,
            },
        );
        self.changes.push(StoreChange {
            kind: kind.to_string(),
            key: key.to_string(),
            value,
        });
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ArtifactStore {
    root: PathBuf,
}

impl ArtifactStore {
    #[must_use]
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            root: workspace_root,
        }
    }

    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.root
    }

    pub fn put_bytes(&self, bytes: &[u8], media_type: &str) -> CoreResult<ArtifactRef> {
        self.store_blob(bytes, media_type, OBJECTS_DIR_REL)
    }

    pub fn preview_ref(&self, bytes: &[u8], media_type: &str) -> CoreResult<ArtifactRef> {
        validate_media_type(media_type)?;
        let sha = compute_sha256_hex(bytes);
        Ok(ArtifactRef {
            path: format!("{OBJECTS_DIR_REL}/{sha}"),
            sha256: sha,
            size: bytes.len() as u64,
            media_type: media_type.to_string(),
        })
    }

    pub fn put_sealed(&self, bytes: &[u8], media_type: &str) -> CoreResult<ArtifactRef> {
        self.store_blob(bytes, media_type, SEALED_DIR_REL)
    }

    pub fn put_file(&self, src: &Path, media_type: &str) -> CoreResult<ArtifactRef> {
        let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
        let (_resolved, bytes) =
            read_non_sealed_regular_file(&self.root, &cwd, src, "CAS artifact")?;
        self.put_bytes(&bytes, media_type)
    }

    pub fn put_sealed_file(&self, src: &Path, media_type: &str) -> CoreResult<ArtifactRef> {
        let bytes = read_regular_file(src)?;
        self.put_sealed(&bytes, media_type)
    }

    pub fn read_verified(&self, artifact: &ArtifactRef) -> CoreResult<Vec<u8>> {
        if is_sealed_source_rel_path(&artifact.path) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing to read sealed artifact {}",
                artifact.path
            )));
        }
        self.load_and_verify_bytes(artifact, OBJECTS_DIR_REL)
    }

    pub fn verify_digest(&self, sha256: &str) -> CoreResult<u64> {
        validate_sha256_hex(sha256)?;
        self.reject_if_sealed_digest(sha256)?;
        let expected_rel = format!("{OBJECTS_DIR_REL}/{sha256}");
        let mut file = self.open_confined_cas_object_file(OBJECTS_DIR_REL, sha256)?;
        let (size_bytes, digest, _, _) =
            stream_open_file_sha256_and_prefix(&mut file, &expected_rel, None)?;
        if digest != sha256 {
            return Err(CoreError::Validation(format!(
                "artifact_corrupt: {expected_rel} failed SHA-256 verification (computed '{digest}')"
            )));
        }
        Ok(size_bytes)
    }

    pub fn read_verified_digest(&self, sha256: &str) -> CoreResult<Vec<u8>> {
        validate_sha256_hex(sha256)?;
        self.reject_if_sealed_digest(sha256)?;
        let expected_rel = format!("{OBJECTS_DIR_REL}/{sha256}");
        let mut file = self.open_confined_cas_object_file(OBJECTS_DIR_REL, sha256)?;
        let bytes = read_open_file_capped(&mut file, &expected_rel, None)?;
        let digest = compute_sha256_hex(&bytes);
        if digest != sha256 {
            return Err(CoreError::Validation(format!(
                "artifact_corrupt: {expected_rel} failed SHA-256 verification (computed '{digest}')"
            )));
        }
        Ok(bytes)
    }

    fn reject_if_sealed_digest(&self, sha256: &str) -> CoreResult<()> {
        let sealed_path = self.root.join(SEALED_DIR_REL).join(sha256);
        if fs::symlink_metadata(&sealed_path).is_ok() {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing sealed CAS digest '{sha256}'"
            )));
        }
        Ok(())
    }

    fn open_confined_cas_object_file(&self, expected_dir: &str, sha256: &str) -> CoreResult<File> {
        validate_sha256_hex(sha256)?;
        let expected_rel = format!("{expected_dir}/{sha256}");
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, openat};
            use rustix::io::Errno;

            let mut dir_fd = openat(
                rustix::fs::CWD,
                &self.root,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|err| {
                if err == Errno::NOENT {
                    CoreError::Validation(format!("artifact_missing: {expected_rel} not found"))
                } else {
                    CoreError::Validation(format!(
                        "artifact_corrupt: unsafe CAS root '{}': {err}",
                        self.root.display()
                    ))
                }
            })?;
            for comp in expected_dir.split('/').filter(|s| !s.is_empty()) {
                dir_fd = openat(
                    &dir_fd,
                    comp,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|err| {
                    if err == Errno::NOENT {
                        CoreError::Validation(format!("artifact_missing: {expected_rel} not found"))
                    } else if err == Errno::LOOP || err == Errno::NOTDIR {
                        CoreError::Validation(format!(
                            "artifact_corrupt: unsafe CAS ancestor directory '{comp}' in '{expected_rel}'"
                        ))
                    } else {
                        CoreError::Validation(format!(
                            "artifact_corrupt: failed to traverse CAS ancestor '{comp}' for '{expected_rel}': {err}"
                        ))
                    }
                })?;
            }
            let obj_fd = openat(
                &dir_fd,
                sha256,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|err| {
                if err == Errno::NOENT {
                    CoreError::Validation(format!("artifact_missing: {expected_rel} not found"))
                } else if err == Errno::LOOP {
                    CoreError::Validation(format!(
                        "artifact_corrupt: CAS object '{expected_rel}' is a symlink"
                    ))
                } else {
                    CoreError::Validation(format!(
                        "artifact_corrupt: failed to open CAS object '{expected_rel}': {err}"
                    ))
                }
            })?;
            let file = File::from(obj_fd);
            let meta = file.metadata().map_err(|err| {
                CoreError::Validation(format!(
                    "artifact_corrupt: failed to stat CAS object '{expected_rel}': {err}"
                ))
            })?;
            if !meta.is_file() {
                return Err(CoreError::Validation(format!(
                    "artifact_corrupt: CAS object '{expected_rel}' is not a regular file"
                )));
            }
            Ok(file)
        }
        #[cfg(not(unix))]
        {
            let mut cursor = self.root.clone();
            for comp in expected_dir.split('/').filter(|s| !s.is_empty()) {
                cursor.push(comp);
                let meta = fs::symlink_metadata(&cursor).map_err(|_| {
                    CoreError::Validation(format!("artifact_missing: {expected_rel} not found"))
                })?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(CoreError::Validation(format!(
                        "artifact_corrupt: unsafe CAS ancestor directory '{}'",
                        cursor.display()
                    )));
                }
            }
            let abs = cursor.join(sha256);
            open_verified_regular_file(&abs)
                .map_err(|err| map_artifact_read_error(err, &expected_rel))
        }
    }

    pub fn verify_sealed(&self, artifact: &ArtifactRef) -> CoreResult<()> {
        self.verify_stream(artifact, SEALED_DIR_REL)
    }

    pub fn verify_any(&self, artifact: &ArtifactRef) -> CoreResult<()> {
        let prefix = if artifact.path.starts_with(SEALED_DIR_REL) {
            SEALED_DIR_REL
        } else {
            OBJECTS_DIR_REL
        };
        self.verify_stream(artifact, prefix)
    }

    #[cfg(unix)]
    fn open_or_create_confined_cas_dir(
        &self,
        expected_dir: &str,
    ) -> CoreResult<rustix::fd::OwnedFd> {
        use rustix::fs::{Mode, OFlags, fchmod, mkdirat, openat};
        use rustix::io::Errno;

        let dir_mode = Mode::from_raw_mode(0o700);
        let mut dir_fd = openat(
            rustix::fs::CWD,
            &self.root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| {
            CoreError::Validation(format!(
                "artifact_corrupt: unsafe CAS root '{}': {err}",
                self.root.display()
            ))
        })?;
        for comp in expected_dir.split('/').filter(|s| !s.is_empty()) {
            match mkdirat(&dir_fd, comp, dir_mode) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(err) => {
                    return Err(CoreError::Validation(format!(
                        "artifact_corrupt: failed to create confined CAS directory '{comp}' in '{expected_dir}': {err}"
                    )));
                }
            }
            dir_fd = openat(
                &dir_fd,
                comp,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|err| {
                if err == Errno::LOOP || err == Errno::NOTDIR {
                    CoreError::Validation(format!(
                        "artifact_corrupt: unsafe CAS ancestor directory '{comp}' in '{expected_dir}'"
                    ))
                } else {
                    CoreError::Validation(format!(
                        "artifact_corrupt: failed to traverse confined CAS ancestor '{comp}' for '{expected_dir}': {err}"
                    ))
                }
            })?;
            let _ = fchmod(&dir_fd, dir_mode);
        }
        Ok(dir_fd)
    }

    fn store_blob(&self, bytes: &[u8], media_type: &str, dir_rel: &str) -> CoreResult<ArtifactRef> {
        validate_media_type(media_type)?;
        let sha = compute_sha256_hex(bytes);
        let rel_path = format!("{dir_rel}/{sha}");

        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, Mode, OFlags, fchmod, fsync, linkat, openat, unlinkat};
            use rustix::io::Errno;
            use std::collections::hash_map::RandomState;
            use std::hash::{BuildHasher, Hasher};
            use std::io::Write;
            use std::time::{SystemTime, UNIX_EPOCH};

            // P1-4: Descriptor-relative confined CAS creation, verification, and publication.
            let dir_fd = self.open_or_create_confined_cas_dir(dir_rel)?;
            match openat(
                &dir_fd,
                sha.as_str(),
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            ) {
                Ok(existing_fd) => {
                    let mut existing_file = File::from(existing_fd);
                    let meta = existing_file.metadata().map_err(|_| {
                        CoreError::Validation(format!(
                            "artifact_corrupt: existing object at {rel_path} failed digest check"
                        ))
                    })?;
                    if !meta.is_file() {
                        return Err(CoreError::Validation(format!(
                            "artifact_corrupt: existing object at {rel_path} is not a regular file"
                        )));
                    }
                    let existing = read_open_file_capped(
                        &mut existing_file,
                        &rel_path,
                        Some(bytes.len() as u64),
                    )
                    .map_err(|_| {
                        CoreError::Validation(format!(
                            "artifact_corrupt: existing object at {rel_path} failed digest check"
                        ))
                    })?;
                    if existing.len() != bytes.len() || compute_sha256_hex(&existing) != sha {
                        return Err(CoreError::Validation(format!(
                            "artifact_corrupt: existing object at {rel_path} failed digest check"
                        )));
                    }
                }
                Err(Errno::NOENT) => {
                    let nanos = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_nanos());
                    let mut hasher = RandomState::new().build_hasher();
                    hasher.write_u32(std::process::id());
                    hasher.write_u128(nanos);
                    let salt = hasher.finish();
                    let tmp_name = format!(".tmp-{}-{salt:016x}", std::process::id());
                    let tmp_fd = openat(
                        &dir_fd,
                        tmp_name.as_str(),
                        OFlags::WRONLY
                            | OFlags::CREATE
                            | OFlags::EXCL
                            | OFlags::NOFOLLOW
                            | OFlags::CLOEXEC,
                        Mode::from_raw_mode(0o600),
                    )
                    .map_err(|err| {
                        CoreError::Validation(format!(
                            "artifact_corrupt: failed to stage CAS object '{rel_path}': {err}"
                        ))
                    })?;
                    let write_res: CoreResult<()> = (|| {
                        let mut tmp_file = File::from(tmp_fd);
                        tmp_file.write_all(bytes).map_err(|e| {
                            CoreError::Validation(format!(
                                "artifact_corrupt: failed to write CAS object '{rel_path}': {e}"
                            ))
                        })?;
                        tmp_file.sync_all().map_err(|e| {
                            CoreError::Validation(format!(
                                "artifact_corrupt: failed to sync CAS object '{rel_path}': {e}"
                            ))
                        })?;
                        let _ = fchmod(&tmp_file, Mode::from_raw_mode(0o444));
                        Ok(())
                    })();
                    if let Err(err) = write_res {
                        let _ = unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
                        return Err(err);
                    }
                    let link_res = linkat(
                        &dir_fd,
                        tmp_name.as_str(),
                        &dir_fd,
                        sha.as_str(),
                        AtFlags::empty(),
                    );
                    let _ = unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
                    match link_res {
                        Ok(()) => {
                            let _ = fsync(&dir_fd);
                        }
                        Err(Errno::EXIST) => {
                            let mut existing_file =
                                self.open_confined_cas_object_file(dir_rel, &sha)?;
                            let existing = read_open_file_capped(
                                &mut existing_file,
                                &rel_path,
                                Some(bytes.len() as u64),
                            )?;
                            if existing.len() != bytes.len() || compute_sha256_hex(&existing) != sha
                            {
                                return Err(CoreError::Validation(format!(
                                    "artifact_corrupt: existing object at {rel_path} failed digest check"
                                )));
                            }
                        }
                        Err(err) => {
                            return Err(CoreError::Validation(format!(
                                "artifact_corrupt: failed to publish CAS object '{rel_path}': {err}"
                            )));
                        }
                    }
                }
                Err(Errno::LOOP) => {
                    return Err(CoreError::Validation(format!(
                        "artifact_corrupt: CAS object '{rel_path}' is a symlink"
                    )));
                }
                Err(err) => {
                    return Err(CoreError::Validation(format!(
                        "artifact_corrupt: failed to open CAS object '{rel_path}': {err}"
                    )));
                }
            }
        }
        #[cfg(not(unix))]
        {
            let dir = self.root.join(dir_rel);
            ensure_private_dir(&dir)?;
            let target = dir.join(&sha);
            if fs::symlink_metadata(&target).is_ok() {
                let mut existing_file = self.open_confined_cas_object_file(dir_rel, &sha).map_err(
                    |_| {
                        CoreError::Validation(format!(
                            "artifact_corrupt: existing object at {rel_path} failed digest check"
                        ))
                    },
                )?;
                let existing = read_open_file_capped(
                    &mut existing_file,
                    &rel_path,
                    Some(bytes.len() as u64),
                )
                .map_err(|_| {
                    CoreError::Validation(format!(
                        "artifact_corrupt: existing object at {rel_path} failed digest check"
                    ))
                })?;
                if existing.len() != bytes.len() || compute_sha256_hex(&existing) != sha {
                    return Err(CoreError::Validation(format!(
                        "artifact_corrupt: existing object at {rel_path} failed digest check"
                    )));
                }
            } else {
                write_atomic_bytes(&target, bytes, false)?;
            }
        }

        Ok(ArtifactRef {
            sha256: sha,
            path: rel_path,
            size: bytes.len() as u64,
            media_type: media_type.to_string(),
        })
    }

    fn validate_artifact_rel_path(
        artifact: &ArtifactRef,
        expected_dir: &str,
    ) -> CoreResult<String> {
        validate_sha256_hex(&artifact.sha256)?;
        let expected_rel = format!("{expected_dir}/{}", artifact.sha256);
        if artifact.path != expected_rel {
            return Err(CoreError::Validation(format!(
                "artifact path '{}' does not match expected '{expected_rel}'",
                artifact.path
            )));
        }
        Ok(expected_rel)
    }

    fn verify_stream(&self, artifact: &ArtifactRef, expected_dir: &str) -> CoreResult<()> {
        let expected_rel = Self::validate_artifact_rel_path(artifact, expected_dir)?;
        let mut file = self.open_confined_cas_object_file(expected_dir, &artifact.sha256)?;
        let (size_bytes, digest, _, _) =
            stream_open_file_sha256_and_prefix(&mut file, &expected_rel, Some(artifact.size))?;
        if size_bytes != artifact.size || digest != artifact.sha256 {
            return Err(CoreError::Validation(format!(
                "artifact_corrupt: {expected_rel} failed size/SHA-256 verification"
            )));
        }
        Ok(())
    }

    fn load_and_verify_bytes(
        &self,
        artifact: &ArtifactRef,
        expected_dir: &str,
    ) -> CoreResult<Vec<u8>> {
        let expected_rel = Self::validate_artifact_rel_path(artifact, expected_dir)?;
        let mut file = self.open_confined_cas_object_file(expected_dir, &artifact.sha256)?;
        let bytes = read_open_file_capped(&mut file, &expected_rel, Some(artifact.size))?;
        if bytes.len() as u64 != artifact.size || compute_sha256_hex(&bytes) != artifact.sha256 {
            return Err(CoreError::Validation(format!(
                "artifact_corrupt: {expected_rel} failed size/SHA-256 verification"
            )));
        }
        Ok(bytes)
    }
}

fn read_open_file_capped(
    file: &mut File,
    label: &str,
    max_bytes: Option<u64>,
) -> CoreResult<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; VERIFY_STREAM_BUFFER_BYTES];
    let mut total_bytes: u64 = 0;
    loop {
        let read_count = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(CoreError::Validation(format!(
                    "artifact_corrupt: failed reading {label}: {err}"
                )));
            }
        };
        let count_u64 = u64::try_from(read_count)
            .map_err(|_| CoreError::Validation("file read size overflow".into()))?;
        total_bytes = total_bytes
            .checked_add(count_u64)
            .ok_or_else(|| CoreError::Validation("file size overflow".into()))?;
        if let Some(cap) = max_bytes
            && total_bytes > cap
        {
            return Err(CoreError::Validation(format!(
                "artifact_corrupt: {label} failed size/SHA-256 verification"
            )));
        }
        out.extend_from_slice(&buf[..read_count]);
    }
    Ok(out)
}

fn stream_open_file_sha256_and_prefix(
    file: &mut File,
    label: &str,
    max_bytes: Option<u64>,
) -> CoreResult<(u64, String, [u8; 12], usize)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; VERIFY_STREAM_BUFFER_BYTES];
    let mut total_bytes: u64 = 0;
    let mut prefix = [0u8; 12];
    let mut prefix_len: usize = 0;
    loop {
        let read_count = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(CoreError::Validation(format!(
                    "artifact_corrupt: failed reading {label}: {err}"
                )));
            }
        };
        let count_u64 = u64::try_from(read_count)
            .map_err(|_| CoreError::Validation("file read size overflow".into()))?;
        total_bytes = total_bytes
            .checked_add(count_u64)
            .ok_or_else(|| CoreError::Validation("file size overflow".into()))?;
        if let Some(cap) = max_bytes
            && total_bytes > cap
        {
            return Err(CoreError::Validation(format!(
                "artifact_corrupt: {label} failed size/SHA-256 verification"
            )));
        }
        let slice = &buf[..read_count];
        if prefix_len < prefix.len() {
            let to_copy = (prefix.len() - prefix_len).min(slice.len());
            prefix[prefix_len..prefix_len + to_copy].copy_from_slice(&slice[..to_copy]);
            prefix_len += to_copy;
        }
        hasher.update(slice);
    }
    Ok((
        total_bytes,
        hex::encode(hasher.finalize()),
        prefix,
        prefix_len,
    ))
}

#[cfg(not(unix))]
fn map_artifact_read_error(err: CoreError, expected_rel: &str) -> CoreError {
    match err {
        CoreError::Io { .. } => {
            CoreError::Validation(format!("artifact_missing: {expected_rel} not found"))
        }
        CoreError::Validation(msg) if msg.contains("bytes cap") => CoreError::Validation(format!(
            "artifact_corrupt: {expected_rel} failed size/SHA-256 verification"
        )),
        other => other,
    }
}

pub(crate) fn stream_regular_file_sha256_and_prefix(
    path: &Path,
    max_bytes: Option<u64>,
) -> CoreResult<(u64, String, [u8; 12], usize)> {
    let mut file = open_verified_regular_file(path)?;
    stream_open_file_sha256_and_prefix(&mut file, &path.display().to_string(), max_bytes)
}

pub(crate) fn validate_media_type(media_type: &str) -> CoreResult<()> {
    let base = media_type.split(';').next().unwrap_or("").trim();
    let Some((left, right)) = base.split_once('/') else {
        return Err(CoreError::Validation(format!(
            "invalid media_type '{media_type}'"
        )));
    };
    if left.is_empty()
        || right.is_empty()
        || right.contains('/')
        || !media_type.chars().all(|c| ('\x20'..='\x7e').contains(&c))
    {
        return Err(CoreError::Validation(format!(
            "invalid media_type '{media_type}'"
        )));
    }
    Ok(())
}

pub fn validate_sha256_hex(raw: &str) -> CoreResult<()> {
    if raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(CoreError::Validation(format!(
            "expected 64-char lowercase hex SHA-256 digest, got '{raw}'"
        )))
    }
}

#[derive(Debug, Clone)]
pub struct ResearchStore {
    root: PathBuf,
}

impl ResearchStore {
    pub fn open(workspace_root: &Path, create: bool) -> CoreResult<Self> {
        if is_legacy_sqlite_workspace(workspace_root) {
            return Err(CoreError::Validation(
                "this workspace uses a v1 Python research.sqlite3 store; finish it with exactory-client exactory--v0.94.2"
                    .into(),
            ));
        }
        let store_path = workspace_root.join(STORE_FILE_REL);
        let store = Self {
            root: workspace_root.to_path_buf(),
        };
        if !store_path.exists() {
            if !create {
                return Err(CoreError::Validation(format!(
                    "store_missing: {} does not exist (run `exactory research init` or pass create)",
                    store_path.display()
                )));
            }
            let meta_dir = workspace_root.join(".exactory");
            ensure_private_dir(&meta_dir)?;
            let _lock = store.acquire_lock()?;
            if !store_path.exists() {
                let initial = StoreSnapshot {
                    schema_version: STORE_SCHEMA_VERSION,
                    revision: 0,
                    runtime: RuntimeStamp {
                        kind: "exactory-rust".into(),
                        version: CLI_VERSION_STR.into(),
                        constitution_sha256: compute_constitution_sha256(),
                    },
                    records: BTreeMap::new(),
                    events: Vec::new(),
                    receipts: BTreeMap::new(),
                };
                save_snapshot(&store_path, &initial)?;
            }
        }
        let _ = store.verify_integrity()?;
        Ok(store)
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn build_artifact_store(&self) -> ArtifactStore {
        ArtifactStore::new(self.root.clone())
    }

    fn acquire_lock(&self) -> CoreResult<FileLockGuard> {
        let lock_path = self.root.join(STORE_LOCK_REL);
        if let Some(parent) = lock_path.parent() {
            ensure_private_dir(parent)?;
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let file = opts
            .open(&lock_path)
            .map_err(|e| CoreError::format_io(&lock_path, e))?;
        file.lock()
            .map_err(|e| CoreError::format_io(&lock_path, e))?;
        Ok(FileLockGuard::from_locked_file(file))
    }

    pub fn load_snapshot(&self) -> CoreResult<StoreSnapshot> {
        let store_path = self.root.join(STORE_FILE_REL);
        let bytes = read_regular_file(&store_path)?;
        let raw = String::from_utf8(bytes)
            .map_err(|e| CoreError::Validation(format!("store-v2.json is invalid UTF-8: {e}")))?;
        let val = parse_strict_json(&raw, MAX_STORED_DEPTH + 16)?;
        let snapshot: StoreSnapshot = serde_json::from_value(val)
            .map_err(|e| CoreError::Validation(format!("invalid store-v2.json schema: {e}")))?;
        validate_snapshot_replay(&snapshot)?;
        Ok(snapshot)
    }

    pub fn read_committed_request(&self, request_id: &str) -> CoreResult<Option<Value>> {
        let snapshot = self.load_snapshot()?;
        Ok(snapshot
            .receipts
            .get(request_id)
            .map(|r| r.response.clone()))
    }

    pub fn read_committed_request_checked(
        &self,
        request_id: &str,
        operation: &str,
        payload: &Value,
    ) -> CoreResult<Option<Value>> {
        validate_request_id(request_id)?;
        let snapshot = self.load_snapshot()?;
        resolve_checked_receipt(&snapshot, request_id, operation, payload)
    }

    pub fn verify_integrity(&self) -> CoreResult<u64> {
        let snap = self.load_snapshot()?;
        Ok(snap.revision)
    }

    pub fn mutate<F>(
        &self,
        operation: &str,
        payload: Value,
        expected_revision: u64,
        request_id: &str,
        apply: F,
    ) -> CoreResult<Value>
    where
        F: FnOnce(&mut StoreTx) -> CoreResult<Value>,
    {
        self.mutate_inner(
            operation,
            payload,
            Some(expected_revision),
            request_id,
            |tx, _| apply(tx),
        )
    }

    pub fn mutate_serialized<F>(
        &self,
        operation: &str,
        payload: Value,
        request_id: &str,
        apply: F,
    ) -> CoreResult<Value>
    where
        F: FnOnce(&mut StoreTx, u64) -> CoreResult<Value>,
    {
        self.mutate_inner(operation, payload, None, request_id, apply)
    }

    pub fn mutate_with_revision<F>(
        &self,
        operation: &str,
        payload: Value,
        expected_revision: Option<u64>,
        request_id: &str,
        apply: F,
    ) -> CoreResult<Value>
    where
        F: FnOnce(&mut StoreTx, u64) -> CoreResult<Value>,
    {
        self.mutate_inner(operation, payload, expected_revision, request_id, apply)
    }

    pub fn mutate_current_with_retry<F>(
        &self,
        operation: &str,
        payload: Value,
        request_id: &str,
        max_retries: usize,
        mut apply: F,
    ) -> CoreResult<Value>
    where
        F: FnMut(&mut StoreTx, u64) -> CoreResult<Value>,
    {
        for _ in 0..=max_retries {
            let current_revision = self.load_snapshot()?.revision;
            match self.mutate_attempt(
                operation,
                payload.clone(),
                Some(current_revision),
                request_id,
                &mut apply,
            )? {
                MutateAttempt::Committed(response) => return Ok(response),
                MutateAttempt::StaleRevision { .. } => continue,
            }
        }
        Err(CoreError::Validation(format!(
            "contention_retry_exhausted: {operation} exceeded {max_retries} retries"
        )))
    }

    fn mutate_inner<F>(
        &self,
        operation: &str,
        payload: Value,
        expected_revision: Option<u64>,
        request_id: &str,
        apply: F,
    ) -> CoreResult<Value>
    where
        F: FnOnce(&mut StoreTx, u64) -> CoreResult<Value>,
    {
        match self.mutate_attempt(operation, payload, expected_revision, request_id, apply)? {
            MutateAttempt::Committed(response) => Ok(response),
            MutateAttempt::StaleRevision { expected, current } => {
                Err(CoreError::Validation(format!(
                    "stale_revision: expected revision {expected}, current revision is {current}"
                )))
            }
        }
    }

    fn mutate_attempt<F>(
        &self,
        operation: &str,
        payload: Value,
        expected_revision: Option<u64>,
        request_id: &str,
        apply: F,
    ) -> CoreResult<MutateAttempt>
    where
        F: FnOnce(&mut StoreTx, u64) -> CoreResult<Value>,
    {
        validate_request_id(request_id)?;
        let _lock = self.acquire_lock()?;
        let mut snapshot = self.load_snapshot()?;

        if let Some(existing_response) =
            resolve_checked_receipt(&snapshot, request_id, operation, &payload)?
        {
            return Ok(MutateAttempt::Committed(existing_response));
        }

        if let Some(expected) = expected_revision
            && snapshot.revision != expected
        {
            return Ok(MutateAttempt::StaleRevision {
                expected,
                current: snapshot.revision,
            });
        }

        check_json_depth(&payload, MAX_INPUT_DEPTH)?;
        let next_revision = snapshot
            .revision
            .checked_add(1)
            .ok_or_else(|| CoreError::Validation("revision overflow".into()))?;

        let mut tx = StoreTx {
            records: snapshot.records.clone(),
            events: snapshot.events.clone(),
            changes: Vec::new(),
        };
        let result = apply(&mut tx, next_revision)?;
        check_json_depth(&result, MAX_STORED_DEPTH)?;

        let event_digest = compute_event_digest(
            next_revision,
            request_id,
            operation,
            &payload,
            &tx.changes,
            &result,
        )?;
        let event = StoreEvent {
            revision: next_revision,
            request_id: request_id.to_string(),
            operation: operation.to_string(),
            payload,
            changes: tx.changes,
            result: result.clone(),
            digest: event_digest,
        };

        let response = json!({
            "request_id": request_id,
            "result": result,
            "revision": next_revision,
        });
        let receipt_digest = compute_canonical_digest(&response)?;
        snapshot.events.push(event);
        snapshot.receipts.insert(
            request_id.to_string(),
            StoreReceipt {
                revision: next_revision,
                response: response.clone(),
                digest: receipt_digest,
            },
        );
        snapshot.records = tx.records;
        snapshot.revision = next_revision;

        save_snapshot(&self.root.join(STORE_FILE_REL), &snapshot)?;
        Ok(MutateAttempt::Committed(response))
    }
}

enum MutateAttempt {
    Committed(Value),
    StaleRevision { expected: u64, current: u64 },
}

fn validate_request_id(request_id: &str) -> CoreResult<()> {
    if request_id.trim().is_empty() {
        return Err(CoreError::Validation("request_id must not be empty".into()));
    }
    Ok(())
}

fn resolve_checked_receipt(
    snapshot: &StoreSnapshot,
    request_id: &str,
    operation: &str,
    payload: &Value,
) -> CoreResult<Option<Value>> {
    let Some(existing_receipt) = snapshot.receipts.get(request_id) else {
        return Ok(None);
    };
    let matching_event = snapshot
        .events
        .iter()
        .find(|ev| ev.request_id == request_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "store integrity error: receipt '{request_id}' missing matching event"
            ))
        })?;
    let same_op = matching_event.operation == operation;
    let same_payload =
        encode_canonical_json(&matching_event.payload)? == encode_canonical_json(payload)?;
    if same_op && same_payload {
        return Ok(Some(existing_receipt.response.clone()));
    }
    Err(CoreError::Validation(format!(
        "request_id_conflict: '{request_id}' was already committed with a different operation or payload"
    )))
}

fn save_snapshot(path: &Path, snapshot: &StoreSnapshot) -> CoreResult<()> {
    let mut encoded = serde_json::to_string_pretty(snapshot)
        .map_err(|e| CoreError::Json(format!("failed to serialize store-v2.json: {e}")))?;
    encoded.push('\n');
    write_atomic_bytes(path, encoded.as_bytes(), false)
}

fn compute_event_digest(
    revision: u64,
    request_id: &str,
    operation: &str,
    payload: &Value,
    changes: &[StoreChange],
    result: &Value,
) -> CoreResult<String> {
    let changes_val = serde_json::to_value(changes).map_err(|e| CoreError::Json(e.to_string()))?;
    compute_canonical_digest(&json!({
        "changes": changes_val,
        "operation": operation,
        "payload": payload,
        "request_id": request_id,
        "result": result,
        "revision": revision,
    }))
}

fn validate_snapshot_replay(snapshot: &StoreSnapshot) -> CoreResult<()> {
    if snapshot.schema_version != STORE_SCHEMA_VERSION {
        return Err(CoreError::Validation(format!(
            "unsupported store schema_version {} (expected {STORE_SCHEMA_VERSION})",
            snapshot.schema_version
        )));
    }
    if snapshot.events.len() as u64 != snapshot.revision {
        return Err(CoreError::Validation(format!(
            "store integrity mismatch: revision {} does not match event count {}",
            snapshot.revision,
            snapshot.events.len()
        )));
    }
    if snapshot.receipts.len() != snapshot.events.len() {
        return Err(CoreError::Validation(
            "store integrity mismatch: receipt count differs from event count".into(),
        ));
    }

    let mut replayed: BTreeMap<String, BTreeMap<String, StoredRecord>> = BTreeMap::new();
    for (idx, ev) in snapshot.events.iter().enumerate() {
        let expected_rev = (idx + 1) as u64;
        if ev.revision != expected_rev {
            return Err(CoreError::Validation(format!(
                "store integrity mismatch: expected event revision {expected_rev}, found {}",
                ev.revision
            )));
        }
        let expected_digest = compute_event_digest(
            ev.revision,
            &ev.request_id,
            &ev.operation,
            &ev.payload,
            &ev.changes,
            &ev.result,
        )?;
        if ev.digest != expected_digest {
            return Err(CoreError::Validation(format!(
                "store integrity mismatch: event {} digest mismatch",
                ev.revision
            )));
        }
        let receipt = snapshot.receipts.get(&ev.request_id).ok_or_else(|| {
            CoreError::Validation(format!(
                "store integrity mismatch: missing receipt for '{}'",
                ev.request_id
            ))
        })?;
        let expected_resp = json!({
            "request_id": ev.request_id,
            "result": ev.result,
            "revision": ev.revision,
        });
        let expected_rcpt_digest = compute_canonical_digest(&expected_resp)?;
        if receipt.revision != ev.revision
            || receipt.digest != expected_rcpt_digest
            || encode_canonical_json(&receipt.response)? != encode_canonical_json(&expected_resp)?
        {
            return Err(CoreError::Validation(format!(
                "store integrity mismatch: receipt '{}' digest mismatch",
                ev.request_id
            )));
        }
        for ch in &ev.changes {
            let rec_digest = compute_canonical_digest(&ch.value)?;
            replayed.entry(ch.kind.clone()).or_default().insert(
                ch.key.clone(),
                StoredRecord {
                    value: ch.value.clone(),
                    digest: rec_digest,
                },
            );
        }
    }

    if snapshot.records.len() != replayed.len() {
        return Err(CoreError::Validation(
            "store integrity mismatch: record kinds differ from replayed event log".into(),
        ));
    }
    for (kind, entries) in &snapshot.records {
        let Some(rep_entries) = replayed.get(kind) else {
            return Err(CoreError::Validation(format!(
                "store integrity mismatch: unexpected record kind '{kind}'"
            )));
        };
        if entries.len() != rep_entries.len() {
            return Err(CoreError::Validation(format!(
                "store integrity mismatch: record count mismatch for kind '{kind}'"
            )));
        }
        for (key, stored) in entries {
            let Some(rep) = rep_entries.get(key) else {
                return Err(CoreError::Validation(format!(
                    "store integrity mismatch: unexpected record '{kind}/{key}'"
                )));
            };
            let live_digest = compute_canonical_digest(&stored.value)?;
            if stored.digest != live_digest || stored.digest != rep.digest {
                return Err(CoreError::Validation(format!(
                    "store integrity mismatch: tampered record '{kind}/{key}'"
                )));
            }
        }
    }

    Ok(())
}

fn canonicalize_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_value).collect()),
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.clone(), canonicalize_value(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub fn encode_canonical_json(value: &Value) -> CoreResult<String> {
    let ordered = canonicalize_value(value);
    serde_json::to_string(&ordered)
        .map_err(|e| CoreError::Json(format!("failed to encode canonical JSON: {e}")))
}

pub fn compute_canonical_digest(value: &Value) -> CoreResult<String> {
    let canonical = encode_canonical_json(value)?;
    Ok(compute_sha256_hex(canonical.as_bytes()))
}

pub fn compute_derived_id(
    op_id: &str,
    purpose: &str,
    ordinal: Option<Value>,
) -> CoreResult<String> {
    let ord = ordinal.unwrap_or(Value::Null);
    let digest = compute_canonical_digest(&json!([op_id, purpose, ord]))?;
    Ok(format!("acq:{digest}"))
}

pub fn check_json_depth(value: &Value, max_depth: usize) -> CoreResult<()> {
    let mut stack = vec![(value, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        match node {
            Value::Array(items) => {
                let next = depth + 1;
                if next > max_depth {
                    return Err(CoreError::Validation(format!(
                        "JSON nesting depth exceeds maximum {max_depth}"
                    )));
                }
                for item in items {
                    stack.push((item, next));
                }
            }
            Value::Object(map) => {
                let next = depth + 1;
                if next > max_depth {
                    return Err(CoreError::Validation(format!(
                        "JSON nesting depth exceeds maximum {max_depth}"
                    )));
                }
                for v in map.values() {
                    stack.push((v, next));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn find_research_workspace(start: &Path) -> CoreResult<PathBuf> {
    for anc in start.ancestors() {
        let meta = anc.join(".exactory");
        if meta.join("store-v2.json").is_file()
            || meta.join("study.json").is_file()
            || meta.join("draft.json").is_file()
            || meta.join("research.sqlite3").exists()
        {
            return Ok(anc.to_path_buf());
        }
    }
    Err(CoreError::Usage(
        "no Exactory workspace found in current or ancestor directory".into(),
    ))
}

pub fn format_io_not_found_err(path: &Path) -> CoreError {
    CoreError::format_io(path, io::Error::new(io::ErrorKind::NotFound, "not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    #[test]
    fn verifies_artifacts_via_streaming_and_detects_tampered_byte()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let artifacts = ArtifactStore::new(dir.path().to_path_buf());
        let mut payload = vec![b'a'; VERIFY_STREAM_BUFFER_BYTES * 2 + 137];
        payload[0] = b's';
        payload[VERIFY_STREAM_BUFFER_BYTES] = b'm';

        let pub_ref = artifacts.put_bytes(&payload, "application/octet-stream")?;
        let sealed_ref = artifacts.put_sealed(&payload, "application/octet-stream")?;
        artifacts.verify_any(&pub_ref)?;
        artifacts.verify_sealed(&sealed_ref)?;
        artifacts.verify_any(&sealed_ref)?;

        let mut tampered = payload.clone();
        tampered[VERIFY_STREAM_BUFFER_BYTES + 5] ^= 0xff;
        let pub_abs = dir.path().join(&pub_ref.path);
        let sealed_abs = dir.path().join(&sealed_ref.path);
        #[cfg(unix)]
        {
            fs::set_permissions(&pub_abs, fs::Permissions::from_mode(0o600))?;
            fs::set_permissions(&sealed_abs, fs::Permissions::from_mode(0o600))?;
        }
        fs::write(&pub_abs, &tampered)?;
        fs::write(&sealed_abs, &tampered)?;

        assert!(matches!(
            artifacts.verify_any(&pub_ref),
            Err(CoreError::Validation(msg)) if msg.starts_with("artifact_corrupt:")
        ));
        assert!(matches!(
            artifacts.verify_sealed(&sealed_ref),
            Err(CoreError::Validation(msg)) if msg.starts_with("artifact_corrupt:")
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let external = dir.path().join("external.bin");
            fs::write(&external, &payload)?;
            fs::remove_file(&pub_abs)?;
            symlink(&external, &pub_abs)?;
            assert!(artifacts.verify_any(&pub_ref).is_err());
        }
        Ok(())
    }

    #[test]
    fn replays_receipt_after_revision_advance_and_rejects_stale_cas()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let store = ResearchStore::open(dir.path(), true)?;

        let first = store.mutate_with_revision(
            "note.add",
            json!({"id": "n1"}),
            Some(0),
            "req-1",
            |tx, rev| {
                assert_eq!(rev, 1);
                tx.put_record("note", "n1", json!({"text": "one"}))?;
                Ok(json!({"saved": "n1"}))
            },
        )?;
        assert_eq!(first["revision"], 1);

        let second = store.mutate_with_revision(
            "note.add",
            json!({"id": "n2"}),
            Some(1),
            "req-2",
            |tx, rev| {
                assert_eq!(rev, 2);
                tx.put_record("note", "n2", json!({"text": "two"}))?;
                Ok(json!({"saved": "n2"}))
            },
        )?;
        assert_eq!(second["revision"], 2);

        let replayed = store.mutate_with_revision(
            "note.add",
            json!({"id": "n1"}),
            Some(0),
            "req-1",
            |_tx, _rev| {
                Err(CoreError::Validation(
                    "replay must not rerun closure".into(),
                ))
            },
        )?;
        assert_eq!(replayed, first);

        let stale = store.mutate_with_revision(
            "note.add",
            json!({"id": "n3"}),
            Some(1),
            "req-3",
            |_tx, _rev| Ok(json!({})),
        );
        assert!(matches!(
            stale,
            Err(CoreError::Validation(msg)) if msg.starts_with("stale_revision:")
        ));
        Ok(())
    }

    #[test]
    fn checks_committed_request_identity_and_rejects_conflicts()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let store = ResearchStore::open(dir.path(), true)?;
        assert!(
            store
                .read_committed_request_checked("missing", "item.put", &json!({}))?
                .is_none()
        );

        let committed = store.mutate("item.put", json!({"b": 2, "a": 1}), 0, "req-1", |tx| {
            tx.put_record("item", "i1", json!({"value": 1}))?;
            Ok(json!({"id": "i1"}))
        })?;
        let replayed =
            store.read_committed_request_checked("req-1", "item.put", &json!({"a": 1, "b": 2}))?;
        assert_eq!(replayed, Some(committed));

        let op_conflict =
            store.read_committed_request_checked("req-1", "item.delete", &json!({"a": 1, "b": 2}));
        assert!(matches!(
            op_conflict,
            Err(CoreError::Validation(msg)) if msg.starts_with("request_id_conflict:")
        ));

        let payload_conflict =
            store.read_committed_request_checked("req-1", "item.put", &json!({"a": 1, "b": 3}));
        assert!(matches!(
            payload_conflict,
            Err(CoreError::Validation(msg)) if msg.starts_with("request_id_conflict:")
        ));
        Ok(())
    }

    #[test]
    fn file_lock_guard_explicitly_unlocks_even_with_live_duplicated_descriptor()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let lock_path = dir.path().join("explicit-unlock.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        file.lock()?;
        let guard = FileLockGuard::from_locked_file(file);
        // Retain a duplicated descriptor (modeling a forked child inheriting the open fd).
        let retained_dup = guard.try_clone_file()?;

        // While the guard is held, an independently opened descriptor cannot acquire the lock.
        let probe_while_held = OpenOptions::new().read(true).write(true).open(&lock_path)?;
        assert!(probe_while_held.try_lock().is_err());

        // Drop the owning guard while keeping `retained_dup` alive; explicit unlock must release
        // the advisory lock immediately so an independently opened descriptor succeeds.
        drop(guard);
        let probe_after_drop = OpenOptions::new().read(true).write(true).open(&lock_path)?;
        probe_after_drop.try_lock()?;
        let _ = probe_after_drop.unlock();
        drop(retained_dup);
        Ok(())
    }
}
