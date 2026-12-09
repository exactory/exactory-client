use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, read_regular_file};
use crate::research::collect_artifact_refs;
use crate::store::{ArtifactRef, ResearchStore, StoreSnapshot};
use crate::validation::encode_uri_component;

pub const RECORD_KINDS: &[&str] = &[
    "cycle",
    "cycle_plan",
    "development_scope",
    "strategy_account",
    "execution_admission",
    "execution_binding",
    "execution_prelaunch",
    "execution_claim",
    "execution",
    "execution_observation",
    "execution_outcome",
    "cycle_assessment",
    "checkpoint",
    "development_selection",
    "bundle_selection",
    "readiness_review",
    "manuscript_review",
    "manuscript_prediction",
    "contribution_analysis",
    "round_decision",
    "round_review",
    "source_deferral",
    "workspace_decision",
    "publication_bundle",
    "publication_selection",
    "local_artifact",
    "gate_override",
    "review_series_stop",
];

const README_BYTES: &[u8] =
    b"Read package.json for frozen runs and records, and data/INDEX.json for object names.\n";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PackageSummary {
    pub revision: u64,
    pub bundle_digest: String,
    pub runs: usize,
    pub artifacts: usize,
    pub members: usize,
    pub mechanical_only: bool,
    pub path: String,
    pub size: u64,
}

enum ArchiveEntry {
    File(Vec<u8>),
    Dir,
}

struct ArchiveCollector {
    entries: BTreeMap<String, ArchiveEntry>,
}

impl ArchiveCollector {
    fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    fn insert_file(&mut self, name: String, bytes: Vec<u8>) -> CoreResult<()> {
        if self.entries.contains_key(&name) {
            return Err(CoreError::Validation(format!(
                "package_member_conflict: duplicate archive member '{name}'"
            )));
        }
        self.entries.insert(name, ArchiveEntry::File(bytes));
        Ok(())
    }

    fn insert_dir(&mut self, mut name: String) -> CoreResult<()> {
        if !name.ends_with('/') {
            name.push('/');
        }
        if let Some(ArchiveEntry::File(_)) = self.entries.get(&name) {
            return Err(CoreError::Validation(format!(
                "package_member_conflict: directory conflicts with file '{name}'"
            )));
        }
        self.entries.insert(name, ArchiveEntry::Dir);
        Ok(())
    }
}

fn sort_json_keys(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sort_json_keys).collect()),
        Value::Object(map) => {
            let mut pairs: Vec<(&String, &Value)> = map.iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = Map::new();
            for (k, v) in pairs {
                out.insert(k.clone(), sort_json_keys(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn encode_pretty_canonical_json(value: &Value) -> CoreResult<Vec<u8>> {
    let ordered = sort_json_keys(value);
    let mut text = serde_json::to_string_pretty(&ordered)
        .map_err(|e| CoreError::Json(format!("failed to encode package JSON: {e}")))?;
    text.push('\n');
    Ok(text.into_bytes())
}

fn resolve_media_suffix(media_type: &str) -> &'static str {
    let base = media_type.split(';').next().unwrap_or("").trim();
    match base {
        "application/json" => ".json",
        "image/svg+xml" => ".svg",
        "image/png" => ".png",
        "application/pdf" => ".pdf",
        "text/plain" => ".txt",
        _ => ".bin",
    }
}

fn resolve_target_bundle(
    snap: &StoreSnapshot,
    selector: Option<&str>,
) -> CoreResult<(String, Value, String)> {
    let bundles = snap.list_kind("publication_bundle");
    if bundles.is_empty() {
        return Err(CoreError::Validation(
            "bundle_missing: no publication_bundle record exists in store".into(),
        ));
    }

    let (bundle_id, bundle_val) = if let Some(sel) = selector {
        if let Some(found) = bundles.get(sel) {
            (sel.to_string(), found.clone())
        } else {
            let matches: Vec<(&String, &Value)> = bundles
                .iter()
                .filter(|(_, v)| v.get("digest").and_then(Value::as_str) == Some(sel))
                .collect();
            match matches.as_slice() {
                [(id, val)] => ((*id).clone(), (*val).clone()),
                [] => {
                    return Err(CoreError::Validation(format!(
                        "bundle_missing: no publication_bundle matching '{sel}'"
                    )));
                }
                _ => {
                    return Err(CoreError::Validation(format!(
                        "bundle_ambiguous: multiple publication_bundle records match digest '{sel}'"
                    )));
                }
            }
        }
    } else {
        let selections = snap.list_kind("bundle_selection");
        let active = selections
            .get("active")
            .or_else(|| selections.values().last())
            .ok_or_else(|| {
                CoreError::Validation(
                    "bundle_selection_missing: no bundle_selection record exists (pass --bundle)"
                        .into(),
                )
            })?;
        let bid = active
            .get("bundle_id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation("bundle_selection missing string 'bundle_id'".into())
            })?;
        let found = bundles.get(bid).ok_or_else(|| {
            CoreError::Validation(format!(
                "bundle_missing: selected bundle '{bid}' not found in publication_bundle"
            ))
        })?;
        if let Some(sel_digest) = active.get("digest").and_then(Value::as_str)
            && found.get("digest").and_then(Value::as_str) != Some(sel_digest)
        {
            return Err(CoreError::Validation(format!(
                "bundle_digest_mismatch: selected digest '{sel_digest}' differs from bundle '{bid}'"
            )));
        }
        (bid.to_string(), found.clone())
    };

    let digest = bundle_val
        .get("digest")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "publication_bundle '{bundle_id}' missing non-empty 'digest'"
            ))
        })?
        .to_string();

    Ok((bundle_id, bundle_val, digest))
}

fn normalize_include_path(workspace: &Path, raw: &Path) -> CoreResult<(PathBuf, String)> {
    let raw_str = raw.to_str().ok_or_else(|| {
        CoreError::Usage(format!(
            "include path is not valid UTF-8: {}",
            raw.display()
        ))
    })?;
    if raw_str.is_empty() || raw_str.contains('\0') || raw_str.contains('\\') || raw.is_absolute() {
        return Err(CoreError::Usage(format!(
            "include path must be workspace-relative: '{raw_str}'"
        )));
    }
    let mut parts = Vec::new();
    for comp in raw.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    CoreError::Usage(format!("non-UTF-8 include segment: '{raw_str}'"))
                })?;
                parts.push(s.to_string());
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::Usage(format!(
                    "include path escapes workspace: '{raw_str}'"
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(CoreError::Usage(format!(
            "include path must identify a file: '{raw_str}'"
        )));
    }

    let rel = parts.join("/");
    if matches!(
        rel.as_str(),
        "package.json" | "data/INDEX.json" | "README.txt" | "claims.json" | "claim-evidence.json"
    ) || rel.starts_with("runs/")
        || rel.starts_with("data/")
        || rel.starts_with("managed-record/")
    {
        return Err(CoreError::Validation(format!(
            "package_member_conflict: include path '{rel}' collides with reserved archive location"
        )));
    }

    let mut cur = workspace.to_path_buf();
    for seg in &parts {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|e| CoreError::format_io(&cur, e))?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(format!(
                "refusing symlink in --include path: '{rel}'"
            )));
        }
    }
    let meta = fs::symlink_metadata(&cur).map_err(|e| CoreError::format_io(&cur, e))?;
    if !meta.is_file() {
        return Err(CoreError::Usage(format!(
            "include path is not a regular file: '{rel}'"
        )));
    }
    Ok((cur, rel))
}

fn collect_run_work_files(
    work_root: &Path,
    rel_prefix: &str,
    archive_prefix: &str,
    collector: &mut ArchiveCollector,
) -> CoreResult<()> {
    let dir = if rel_prefix.is_empty() {
        work_root.to_path_buf()
    } else {
        work_root.join(rel_prefix)
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| CoreError::format_io(&dir, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(&dir, e))?;
        if let Some(name) = entry.file_name().to_str() {
            names.push(name.to_string());
        }
    }
    names.sort();

    for name in names {
        let rel = if rel_prefix.is_empty() {
            name
        } else {
            format!("{rel_prefix}/{name}")
        };
        let path = work_root.join(&rel);
        let meta = fs::symlink_metadata(&path).map_err(|e| CoreError::format_io(&path, e))?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(format!(
                "refusing symlink inside run directory: {}",
                path.display()
            )));
        }
        if meta.is_dir() {
            collector.insert_dir(format!("{archive_prefix}/work/{rel}/"))?;
            collect_run_work_files(work_root, &rel, archive_prefix, collector)?;
        } else if meta.is_file() {
            let bytes = read_regular_file(&path)?;
            collector.insert_file(format!("{archive_prefix}/work/{rel}"), bytes)?;
        }
    }
    Ok(())
}

fn create_temp_zip_file(parent: &Path) -> CoreResult<(PathBuf, fs::File)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for attempt in 0..64u32 {
        let candidate = parent.join(format!(".package-{pid}-{nanos}-{attempt}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(CoreError::format_io(&candidate, err)),
        }
    }
    Err(CoreError::Validation(
        "exhausted temporary package file names".into(),
    ))
}

fn publish_zip_exclusively(tmp_path: &Path, dest_path: &Path) -> CoreResult<()> {
    match fs::hard_link(tmp_path, dest_path) {
        Ok(()) => {
            let _ = fs::remove_file(tmp_path);
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(tmp_path);
            Err(CoreError::Validation(format!(
                "package_destination_exists: {}",
                dest_path.display()
            )))
        }
        Err(err) if err.kind() == io::ErrorKind::Unsupported => {
            if fs::symlink_metadata(dest_path).is_ok() {
                let _ = fs::remove_file(tmp_path);
                return Err(CoreError::Validation(format!(
                    "package_destination_exists: {}",
                    dest_path.display()
                )));
            }
            fs::rename(tmp_path, dest_path).map_err(|e| {
                let _ = fs::remove_file(tmp_path);
                CoreError::format_io(dest_path, e)
            })
        }
        Err(err) => {
            let _ = fs::remove_file(tmp_path);
            Err(CoreError::format_io(dest_path, err))
        }
    }
}

pub fn build_deposit_package(
    workspace: &Path,
    output_path: &Path,
    bundle_selector: Option<&str>,
    includes: &[PathBuf],
) -> CoreResult<PackageSummary> {
    if fs::symlink_metadata(output_path).is_ok() {
        return Err(CoreError::Validation(format!(
            "package_destination_exists: {}",
            output_path.display()
        )));
    }

    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let artifacts = store.build_artifact_store();
    let (bundle_id, bundle_val, bundle_digest) = resolve_target_bundle(&snap, bundle_selector)?;

    let mut collector = ArchiveCollector::new();
    collector.insert_file("README.txt".into(), README_BYTES.to_vec())?;

    let mut ref_queue: VecDeque<ArtifactRef> = VecDeque::new();
    let mut seed_refs = Vec::new();
    collect_artifact_refs(&bundle_val, &mut seed_refs);

    let claims_bytes = if let Some(claims_art) = bundle_val
        .get("files")
        .and_then(|f| f.get("claims"))
        .and_then(|c| c.get("artifact"))
    {
        let aref: ArtifactRef = serde_json::from_value(claims_art.clone())
            .map_err(|e| CoreError::Validation(format!("invalid bundle claims artifact: {e}")))?;
        let raw = artifacts.read_verified(&aref)?;
        seed_refs.push(aref);
        if let Ok(val) = serde_json::from_slice::<Value>(&raw) {
            collect_artifact_refs(&val, &mut seed_refs);
            encode_pretty_canonical_json(&val)?
        } else {
            raw
        }
    } else if let Some(inline_claims) = bundle_val.get("claims") {
        collect_artifact_refs(inline_claims, &mut seed_refs);
        encode_pretty_canonical_json(inline_claims)?
    } else {
        encode_pretty_canonical_json(&json!([]))?
    };
    collector.insert_file("claims.json".into(), claims_bytes)?;

    let claim_ev_val = bundle_val
        .get("claim_evidence")
        .cloned()
        .unwrap_or_else(|| json!([]));
    collect_artifact_refs(&claim_ev_val, &mut seed_refs);
    collector.insert_file(
        "claim-evidence.json".into(),
        encode_pretty_canonical_json(&claim_ev_val)?,
    )?;

    let mut packaged_runs = Vec::new();
    let mut seen_run_admissions = BTreeSet::new();
    for exec_rec in snap.list_kind("execution").values() {
        let Some(adm_id) = exec_rec.get("admission_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(run_id) = exec_rec.get("run_id").and_then(Value::as_str) else {
            continue;
        };
        if !seen_run_admissions.insert(adm_id.to_string()) {
            continue;
        }
        let run_dir = workspace.join("research").join("runs").join(run_id);
        if !run_dir.is_dir() {
            continue;
        }
        let encoded_adm = encode_uri_component(adm_id);
        let archive_prefix = format!("runs/run-{encoded_adm}");
        for fname in [
            "config.json",
            "stdout",
            "stderr",
            "terminal.json",
            "summary.json",
        ] {
            let fpath = run_dir.join(fname);
            if fpath.is_file() {
                let bytes = read_regular_file(&fpath)?;
                collector.insert_file(format!("{archive_prefix}/{fname}"), bytes)?;
            }
        }
        let work_dir = run_dir.join("work");
        for sub in ["logs", "results", "plots"] {
            collector.insert_dir(format!("{archive_prefix}/work/{sub}/"))?;
        }
        if work_dir.is_dir() {
            collect_run_work_files(&work_dir, "", &archive_prefix, &mut collector)?;
        }
        packaged_runs.push(json!({
            "admission_id": adm_id,
            "run_id": run_id,
            "path": archive_prefix,
        }));
    }

    for (exec_id, exec_rec) in snap.list_kind("execution") {
        let Some(outputs) = exec_rec.get("outputs").and_then(Value::as_object) else {
            continue;
        };
        let enc_exec = encode_uri_component(&exec_id);
        for (out_id, out_val) in outputs {
            if let Ok(aref) = serde_json::from_value::<ArtifactRef>(out_val.clone())
                && !aref.path.starts_with("research/sources/sealed/")
            {
                let bytes = artifacts.read_verified(&aref)?;
                let enc_out = encode_uri_component(out_id);
                let ext = resolve_media_suffix(&aref.media_type);
                collector.insert_file(
                    format!("data/execution-{enc_exec}/output-{enc_out}{ext}"),
                    bytes,
                )?;
                seed_refs.push(aref);
            }
        }
    }

    let mut records_manifest = Map::new();
    for kind in RECORD_KINDS {
        let mut group = Map::new();
        for (key, value) in snap.list_kind(kind) {
            collect_artifact_refs(&value, &mut seed_refs);
            let enc_key = encode_uri_component(&key);
            let member_path = format!("managed-record/{kind}/{enc_key}.json");
            collector.insert_file(member_path.clone(), encode_pretty_canonical_json(&value)?)?;
            group.insert(key, Value::String(member_path));
        }
        if !group.is_empty() {
            records_manifest.insert((*kind).to_string(), Value::Object(group));
        }
    }

    for aref in seed_refs {
        ref_queue.push_back(aref);
    }

    let mut indexed_objects: BTreeMap<String, Value> = BTreeMap::new();
    while let Some(aref) = ref_queue.pop_front() {
        if aref.path.starts_with("research/sources/sealed/") {
            continue;
        }
        if indexed_objects.contains_key(&aref.sha256) {
            continue;
        }
        let bytes = artifacts.read_verified(&aref)?;
        if aref
            .media_type
            .split(';')
            .next()
            .is_some_and(|m| m.trim() == "application/json")
            && let Ok(parsed) = serde_json::from_slice::<Value>(&bytes)
        {
            let mut nested = Vec::new();
            collect_artifact_refs(&parsed, &mut nested);
            for n in nested {
                if !indexed_objects.contains_key(&n.sha256) {
                    ref_queue.push_back(n);
                }
            }
        }
        let member_path = format!("data/objects/{}", aref.sha256);
        collector.insert_file(member_path.clone(), bytes)?;
        indexed_objects.insert(
            aref.sha256.clone(),
            json!({
                "sha256": aref.sha256,
                "path": member_path,
                "size": aref.size,
                "media_type": aref.media_type,
            }),
        );
    }

    let mut supplements = Vec::new();
    for inc in includes {
        let (abs, rel) = normalize_include_path(workspace, inc)?;
        let bytes = read_regular_file(&abs)?;
        let sha = compute_sha256_hex(&bytes);
        let size = bytes.len() as u64;
        collector.insert_file(rel.clone(), bytes)?;
        supplements.push(json!({
            "path": rel,
            "sha256": sha,
            "size": size,
        }));
    }

    let index_entries: Vec<Value> = indexed_objects.values().cloned().collect();
    collector.insert_file(
        "data/INDEX.json".into(),
        encode_pretty_canonical_json(&json!({"objects": index_entries}))?,
    )?;

    let package_doc = json!({
        "schema": 1,
        "revision": snap.revision,
        "bundle": {
            "id": bundle_id,
            "digest": bundle_digest,
        },
        "runs": packaged_runs,
        "records": Value::Object(records_manifest),
        "supplements": supplements,
    });
    collector.insert_file(
        "package.json".into(),
        encode_pretty_canonical_json(&package_doc)?,
    )?;

    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
    }

    let fixed_time = DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0)
        .map_err(|e| CoreError::Validation(format!("invalid ZIP timestamp: {e}")))?;
    let file_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(fixed_time)
        .unix_permissions(0o100644);
    let dir_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(fixed_time)
        .unix_permissions(0o040755);

    let (tmp_path, tmp_file) = create_temp_zip_file(parent)?;
    let member_count = collector.entries.len();

    let write_res = (|| -> CoreResult<()> {
        let mut writer = ZipWriter::new(tmp_file);
        for (name, entry) in &collector.entries {
            match entry {
                ArchiveEntry::File(bytes) => {
                    writer
                        .start_file(name, file_opts)
                        .map_err(|e| CoreError::Validation(format!("ZIP start_file error: {e}")))?;
                    writer
                        .write_all(bytes)
                        .map_err(|e| CoreError::format_io(&tmp_path, e))?;
                }
                ArchiveEntry::Dir => {
                    writer
                        .add_directory(name, dir_opts)
                        .map_err(|e| CoreError::Validation(format!("ZIP add_dir error: {e}")))?;
                }
            }
        }
        let finished_file = writer
            .finish()
            .map_err(|e| CoreError::Validation(format!("ZIP finish error: {e}")))?;
        finished_file
            .sync_all()
            .map_err(|e| CoreError::format_io(&tmp_path, e))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let zip_size = fs::metadata(&tmp_path)
        .map_err(|e| CoreError::format_io(&tmp_path, e))?
        .len();
    publish_zip_exclusively(&tmp_path, output_path)?;

    Ok(PackageSummary {
        revision: snap.revision,
        bundle_digest,
        runs: packaged_runs.len(),
        artifacts: indexed_objects.len(),
        members: member_count,
        mechanical_only: true,
        path: output_path.display().to_string(),
        size: zip_size,
    })
}
