use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::CLI_VERSION_STR;
use crate::assets::compute_constitution_sha256;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_sha256_hex, ensure_private_dir, read_regular_file, write_atomic_bytes,
};
use crate::lab::{RuntimeStamp, is_legacy_sqlite_workspace};
use crate::validation::parse_strict_json;

pub const STORE_SCHEMA_VERSION: u32 = 2;
pub const MAX_INPUT_DEPTH: usize = 32;
pub const MAX_STORED_DEPTH: usize = 100;
const STORE_FILE_REL: &str = ".exactory/store-v2.json";
const STORE_LOCK_REL: &str = ".exactory/store-v2.lock";
const OBJECTS_DIR_REL: &str = "research/sources/objects";
const SEALED_DIR_REL: &str = "research/sources/sealed";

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
}

#[derive(Debug, Clone)]
pub struct StoreTx {
    records: BTreeMap<String, BTreeMap<String, StoredRecord>>,
    changes: Vec<StoreChange>,
}

impl StoreTx {
    #[must_use]
    pub fn get_record(&self, kind: &str, key: &str) -> Option<&Value> {
        self.records.get(kind)?.get(key).map(|r| &r.value)
    }

    #[must_use]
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

    pub fn put_sealed(&self, bytes: &[u8], media_type: &str) -> CoreResult<ArtifactRef> {
        self.store_blob(bytes, media_type, SEALED_DIR_REL)
    }

    pub fn put_file(&self, src: &Path, media_type: &str) -> CoreResult<ArtifactRef> {
        let bytes = read_regular_file(src)?;
        self.put_bytes(&bytes, media_type)
    }

    pub fn put_sealed_file(&self, src: &Path, media_type: &str) -> CoreResult<ArtifactRef> {
        let bytes = read_regular_file(src)?;
        self.put_sealed(&bytes, media_type)
    }

    pub fn read_verified(&self, artifact: &ArtifactRef) -> CoreResult<Vec<u8>> {
        if artifact.path.starts_with(SEALED_DIR_REL) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing to read sealed artifact {}",
                artifact.path
            )));
        }
        self.load_and_verify_bytes(artifact, OBJECTS_DIR_REL)
    }

    pub fn verify_sealed(&self, artifact: &ArtifactRef) -> CoreResult<()> {
        let _ = self.load_and_verify_bytes(artifact, SEALED_DIR_REL)?;
        Ok(())
    }

    pub fn verify_any(&self, artifact: &ArtifactRef) -> CoreResult<()> {
        let prefix = if artifact.path.starts_with(SEALED_DIR_REL) {
            SEALED_DIR_REL
        } else {
            OBJECTS_DIR_REL
        };
        let _ = self.load_and_verify_bytes(artifact, prefix)?;
        Ok(())
    }

    fn store_blob(&self, bytes: &[u8], media_type: &str, dir_rel: &str) -> CoreResult<ArtifactRef> {
        validate_media_type(media_type)?;
        let sha = compute_sha256_hex(bytes);
        let dir = self.root.join(dir_rel);
        ensure_private_dir(&dir)?;
        let target = dir.join(&sha);
        let rel_path = format!("{dir_rel}/{sha}");

        if target.exists() {
            let existing = read_regular_file(&target)?;
            if existing.len() != bytes.len() || compute_sha256_hex(&existing) != sha {
                return Err(CoreError::Validation(format!(
                    "artifact_corrupt: existing object at {rel_path} failed digest check"
                )));
            }
        } else {
            write_atomic_bytes(&target, bytes, false)?;
            #[cfg(unix)]
            {
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o444));
            }
        }

        Ok(ArtifactRef {
            sha256: sha,
            path: rel_path,
            size: bytes.len() as u64,
            media_type: media_type.to_string(),
        })
    }

    fn load_and_verify_bytes(
        &self,
        artifact: &ArtifactRef,
        expected_dir: &str,
    ) -> CoreResult<Vec<u8>> {
        validate_sha256_hex(&artifact.sha256)?;
        let expected_rel = format!("{expected_dir}/{}", artifact.sha256);
        if artifact.path != expected_rel {
            return Err(CoreError::Validation(format!(
                "artifact path '{}' does not match expected '{expected_rel}'",
                artifact.path
            )));
        }
        let abs = self.root.join(&expected_rel);
        let bytes = read_regular_file(&abs).map_err(|_| {
            CoreError::Validation(format!("artifact_missing: {expected_rel} not found"))
        })?;
        if bytes.len() as u64 != artifact.size || compute_sha256_hex(&bytes) != artifact.sha256 {
            return Err(CoreError::Validation(format!(
                "artifact_corrupt: {expected_rel} failed size/SHA-256 verification"
            )));
        }
        Ok(bytes)
    }
}

fn validate_media_type(media_type: &str) -> CoreResult<()> {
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
        if !store_path.exists() {
            if !create {
                return Err(CoreError::Validation(format!(
                    "store_missing: {} does not exist (run `exactory research init` or pass create)",
                    store_path.display()
                )));
            }
            let meta_dir = workspace_root.join(".exactory");
            ensure_private_dir(&meta_dir)?;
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
        let store = Self {
            root: workspace_root.to_path_buf(),
        };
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

    fn acquire_lock(&self) -> CoreResult<File> {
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
        Ok(file)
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
        if request_id.trim().is_empty() {
            return Err(CoreError::Validation("request_id must not be empty".into()));
        }
        let _lock = self.acquire_lock()?;
        let mut snapshot = self.load_snapshot()?;

        if let Some(existing_receipt) = snapshot.receipts.get(request_id) {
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
                encode_canonical_json(&matching_event.payload)? == encode_canonical_json(&payload)?;
            if same_op && same_payload {
                return Ok(existing_receipt.response.clone());
            }
            return Err(CoreError::Validation(format!(
                "request_id_conflict: request_id '{request_id}' already committed with different operation or payload"
            )));
        }

        if let Some(expected) = expected_revision
            && snapshot.revision != expected
        {
            return Err(CoreError::Validation(format!(
                "stale_revision: expected revision {expected}, current revision is {}",
                snapshot.revision
            )));
        }

        check_json_depth(&payload, MAX_INPUT_DEPTH)?;
        let next_revision = snapshot
            .revision
            .checked_add(1)
            .ok_or_else(|| CoreError::Validation("revision overflow".into()))?;

        let mut tx = StoreTx {
            records: snapshot.records.clone(),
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
        Ok(response)
    }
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
