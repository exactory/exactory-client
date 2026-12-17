use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::hash::BuildHasher;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{Notify, watch};
use unicode_normalization::UnicodeNormalization;

use crate::CLI_VERSION_STR;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_sha256_hex, ensure_private_dir, open_verified_regular_file, read_confined_regular_file,
    read_regular_file, read_regular_file_capped, write_atomic_bytes,
};
use crate::research::UNVERIFIED_HISTORICAL_RECOVERY_STANDING_STR;
use crate::store::{
    ArtifactRef, ArtifactStore, ResearchStore, SEALED_PROBE_MARKER_FILE_NAME, StoreSnapshot,
    compute_canonical_digest, encode_canonical_json, is_sealed_source_rel_path,
    normalize_lexical_path, read_non_sealed_regular_file, reject_sealed_workspace_path,
};
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

pub const DEFAULT_STREAM_LIMIT_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_RUN_TIMEOUT_SECS: f64 = 1800.0;
pub const DEFAULT_COLAB_POLL_SECS: f64 = 10.0;
const STDERR_TAIL_MAX_CHARS: usize = 800;
const STREAM_CHUNK_BYTES: usize = 16 * 1024;
const STREAM_DRAIN_GRACE_SECS: u64 = 5;
const METRIC_JSON_MAX_DEPTH: usize = 32;
const BINDING_LAYOUT_VERSION_V2: u64 = 2;
pub(crate) const EXECUTION_PROTOCOL_VERSION_V2: u64 = 2;
const LAUNCH_SUPERVISION_POSIX_STDIN_GATE: &str = "posix_stdin_gate";
#[cfg(not(unix))]
const LAUNCH_SUPERVISION_DIRECT_SPAWN: &str = "direct_spawn";
const AUTHENTICATED_EXECUTION_STANDING_STR: &str = "authenticated_execution";
const STREAM_CANCEL_FLUSH_GRACE_SECS: u64 = 2;
const MAX_CONFINED_TEMP_ATTEMPTS: u32 = 64;
pub const SUPPORTED_EXECUTION_BACKENDS: &[&str] = &["local", "colab"];

const fn resolve_platform_launch_supervision() -> &'static str {
    #[cfg(unix)]
    {
        LAUNCH_SUPERVISION_POSIX_STDIN_GATE
    }
    #[cfg(not(unix))]
    {
        LAUNCH_SUPERVISION_DIRECT_SPAWN
    }
}

fn kill_process_group(pgid: u32) {
    #[cfg(unix)]
    {
        if let Ok(raw_pid) = i32::try_from(pgid)
            && raw_pid > 0
            && let Some(pid) = rustix::process::Pid::from_raw(raw_pid)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
    }
}

#[derive(Debug, Clone)]
enum LaunchClaim {
    Acquired {
        generation_id: String,
        run_id: String,
    },
    InProgress {
        owner_request_id: String,
        generation_id: String,
    },
    Completed {
        summary: Value,
    },
    RecoveryRequired {
        reason: String,
    },
}

fn generate_launch_generation_id(admission_id: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let salt = RandomState::new().hash_one((pid, nanos, admission_id));
    format!("g-{pid:x}-{nanos:x}-{salt:016x}")
}

fn try_acquire_admission_lock(
    workspace: &Path,
    admission_id: &str,
) -> CoreResult<Option<crate::store::FileLockGuard>> {
    let locks_dir = workspace.join(".exactory").join("run-locks");
    ensure_private_dir(&locks_dir)?;
    let key = compute_sha256_hex(admission_id.as_bytes());
    let lock_path = locks_dir.join(format!("{key}.lock"));
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let file = opts
        .open(&lock_path)
        .map_err(|e| CoreError::format_io(&lock_path, e))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(crate::store::FileLockGuard::from_locked_file(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(CoreError::format_io(&lock_path, err)),
    }
}

fn try_inspect_admission_lock_readonly(
    workspace: &Path,
    admission_id: &str,
) -> CoreResult<Option<crate::store::FileLockGuard>> {
    let key = compute_sha256_hex(admission_id.as_bytes());
    let lock_path = workspace
        .join(".exactory")
        .join("run-locks")
        .join(format!("{key}.lock"));
    match fs::symlink_metadata(&lock_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(CoreError::Validation(format!(
                    "execution_lock_invalid: lock path '{}' is not a regular file",
                    lock_path.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::format_io(&lock_path, err)),
    }
    let file = OpenOptions::new()
        .read(true)
        .open(&lock_path)
        .map_err(|e| CoreError::format_io(&lock_path, e))?;
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(crate::store::FileLockGuard::from_locked_file(file))),
        Err(TryLockError::WouldBlock) => Err(CoreError::Validation(format!(
            "execution_in_progress: cannot reconcile admission '{admission_id}' while its worker lock is active"
        ))),
        Err(TryLockError::Error(err)) => Err(CoreError::format_io(&lock_path, err)),
    }
}

fn check_path_exists_strict(path: &Path) -> CoreResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(CoreError::format_io(path, err)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SpawnProcessIdentity {
    pid: u32,
    start_time: Option<String>,
}

fn read_process_start_time(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    #[cfg(unix)]
    {
        let out = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if text.is_empty() { None } else { Some(text) }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

fn is_process_pid_alive(pid: u32) -> CoreResult<bool> {
    if pid == 0 {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            return Ok(false);
        };
        let Some(rustix_pid) = rustix::process::Pid::from_raw(raw_pid) else {
            return Ok(false);
        };
        match rustix::process::test_kill_process(rustix_pid) {
            Ok(()) => Ok(true),
            Err(rustix::io::Errno::SRCH) => Ok(false),
            // EPERM or any other errno: fail closed as potentially alive.
            Err(_) => Ok(true),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Ok(true)
    }
}

fn is_spawned_process_alive(identity: &SpawnProcessIdentity) -> CoreResult<bool> {
    if !is_process_pid_alive(identity.pid)? {
        return Ok(false);
    }
    if let Some(expected_start) = identity.start_time.as_deref()
        && let Some(actual_start) = read_process_start_time(identity.pid)
        && actual_start != expected_start
    {
        // PID was recycled by an unrelated process started at a different timestamp.
        return Ok(false);
    }
    Ok(true)
}

#[derive(Debug, Clone)]
struct ResolvedSpawnIdentity {
    durable: Option<SpawnProcessIdentity>,
    marker_only: Option<SpawnProcessIdentity>,
}

impl ResolvedSpawnIdentity {
    fn liveness_target(&self) -> Option<&SpawnProcessIdentity> {
        self.durable.as_ref().or(self.marker_only.as_ref())
    }
}

fn read_spawn_marker_identity(
    run_dir: Option<&Path>,
    prelaunch: &Value,
    protocol_version: u64,
) -> CoreResult<ResolvedSpawnIdentity> {
    let expected_run_id = prelaunch
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let expected_gen_id = prelaunch
        .get("generation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut marker_pid: Option<u32> = None;
    let mut marker_start: Option<String> = None;
    if let Some(dir) = run_dir
        && let Some(bytes) = read_confined_regular_file(dir, "spawn.json")?
    {
        let text = std::str::from_utf8(&bytes).map_err(|e| {
            CoreError::Validation(format!(
                "execution_spawn_marker_invalid: spawn.json invalid UTF-8: {e}"
            ))
        })?;
        let val = parse_strict_json(text, DEFAULT_JSON_MAX_DEPTH)?;
        let obj = val.as_object().ok_or_else(|| {
            CoreError::Validation(
                "execution_spawn_marker_invalid: spawn.json must be a JSON object".into(),
            )
        })?;
        // Validate generation-bound process ownership identity in spawn.json (P0-2).
        if let Some(exp_run) = expected_run_id {
            let marker_run = obj
                .get("run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if marker_run != Some(exp_run) {
                return Err(CoreError::Validation(format!(
                    "execution_spawn_marker_mismatch: spawn.json run_id {:?} does not match prelaunch run_id '{exp_run}'",
                    marker_run
                )));
            }
        }
        if let Some(exp_gen) = expected_gen_id {
            let marker_gen = obj
                .get("generation_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if marker_gen != Some(exp_gen) {
                return Err(CoreError::Validation(format!(
                    "execution_spawn_marker_mismatch: spawn.json generation_id {:?} does not match prelaunch generation_id '{exp_gen}'",
                    marker_gen
                )));
            }
        }
        let marker_status = obj
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if protocol_version >= EXECUTION_PROTOCOL_VERSION_V2 {
            let marker_proto = obj.get("protocol_version").and_then(Value::as_u64);
            if marker_proto != Some(EXECUTION_PROTOCOL_VERSION_V2) {
                return Err(CoreError::Validation(format!(
                    "execution_spawn_marker_mismatch: v2 spawn.json must declare protocol_version {}, got {:?}",
                    EXECUTION_PROTOCOL_VERSION_V2, marker_proto
                )));
            }
            if marker_status != "spawned" {
                return Err(CoreError::Validation(format!(
                    "execution_spawn_marker_mismatch: v2 spawn.json must have status 'spawned', got '{marker_status}'"
                )));
            }
        } else if !matches!(marker_status, "spawning" | "spawned") {
            return Err(CoreError::Validation(format!(
                "execution_spawn_marker_mismatch: spawn.json has unexpected status '{marker_status}'"
            )));
        }
        if let Some(pid_val) = obj.get("pid").filter(|v| !v.is_null()) {
            let parsed = pid_val
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| {
                    CoreError::Validation(
                        "execution_spawn_marker_invalid: spawn.json pid must be a positive u32"
                            .into(),
                    )
                })?;
            marker_pid = Some(parsed);
        }
        if let Some(st_val) = obj.get("start_time").filter(|v| !v.is_null()) {
            let st_str = st_val
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "execution_spawn_marker_invalid: spawn.json start_time must be a non-empty string"
                            .into(),
                    )
                })?;
            marker_start = Some(st_str.to_string());
        }
    }
    let store_pid = if let Some(pid_val) = prelaunch.get("child_pid").filter(|v| !v.is_null()) {
        let parsed = pid_val
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                CoreError::Validation(
                    "execution_spawn_marker_invalid: prelaunch child_pid must be a positive u32"
                        .into(),
                )
            })?;
        Some(parsed)
    } else {
        None
    };
    let store_start = if let Some(st_val) =
        prelaunch.get("child_start_time").filter(|v| !v.is_null())
    {
        let st_str = st_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "execution_spawn_marker_invalid: prelaunch child_start_time must be a non-empty string"
                        .into(),
                )
            })?;
        Some(st_str.to_string())
    } else {
        None
    };
    if let (Some(mp), Some(sp)) = (marker_pid, store_pid)
        && mp != sp
    {
        return Err(CoreError::Validation(format!(
            "execution_spawn_marker_mismatch: spawn.json pid '{mp}' does not match prelaunch child_pid '{sp}'"
        )));
    }
    if let (Some(ms), Some(ss)) = (marker_start.as_deref(), store_start.as_deref())
        && ms != ss
    {
        return Err(CoreError::Validation(format!(
            "execution_spawn_marker_mismatch: spawn.json start_time '{ms}' does not match prelaunch child_start_time '{ss}'"
        )));
    }
    // Durable store identity is authoritative: mutable spawn.json must never inject a start_time
    // when the durable prelaunch record has no child_start_time (P1-J).
    if store_start.is_none() && store_pid.is_some() && marker_start.is_some() {
        return Err(CoreError::Validation(
            "execution_spawn_marker_mismatch: spawn.json specifies start_time absent from durable execution_prelaunch"
                .into(),
        ));
    }
    // Durable store identity is authoritative for ownership and confirmation (P1-5).
    // A mutable spawn.json marker without durable child_pid may still justify conservative
    // liveness refusal while that PID appears alive, but never establishes durable ownership
    // or authorizes releasing an ambiguous launch.
    let durable = store_pid.map(|pid| SpawnProcessIdentity {
        pid,
        start_time: store_start,
    });
    let marker_only = if durable.is_none() {
        marker_pid.map(|pid| SpawnProcessIdentity {
            pid,
            start_time: None,
        })
    } else {
        None
    };
    Ok(ResolvedSpawnIdentity {
        durable,
        marker_only,
    })
}

fn validate_single_dir_component(comp: &str) -> CoreResult<()> {
    if comp.is_empty()
        || comp == "."
        || comp == ".."
        || comp.contains('/')
        || comp.contains('\\')
        || comp.contains('\0')
    {
        return Err(CoreError::Validation(format!(
            "unsafe_run_directory: invalid directory component '{comp}'"
        )));
    }
    Ok(())
}

fn ensure_confined_dir_chain(workspace: &Path, components: &[&str]) -> CoreResult<PathBuf> {
    let ws_canon = fs::canonicalize(workspace).map_err(|e| CoreError::format_io(workspace, e))?;
    let mut cur = ws_canon.clone();
    for comp in components {
        validate_single_dir_component(comp)?;
        cur = cur.join(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(CoreError::Validation(format!(
                        "unsafe_run_directory: '{}' must be a real non-symlink directory inside workspace",
                        cur.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if let Err(create_err) = fs::create_dir(&cur) {
                    if create_err.kind() == io::ErrorKind::AlreadyExists {
                        // Re-validate concurrently created shared directory (P2-3).
                        let meta = fs::symlink_metadata(&cur)
                            .map_err(|e| CoreError::format_io(&cur, e))?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err(CoreError::Validation(format!(
                                "unsafe_run_directory: '{}' must be a real non-symlink directory inside workspace",
                                cur.display()
                            )));
                        }
                    } else {
                        return Err(CoreError::format_io(&cur, create_err));
                    }
                }
            }
            Err(err) => return Err(CoreError::format_io(&cur, err)),
        }
        let canon_cur = fs::canonicalize(&cur).map_err(|e| CoreError::format_io(&cur, e))?;
        if !canon_cur.starts_with(&ws_canon) {
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: '{}' escapes workspace root",
                cur.display()
            )));
        }
    }
    Ok(cur)
}

fn verify_existing_confined_dir_chain(
    workspace: &Path,
    components: &[&str],
) -> CoreResult<Option<PathBuf>> {
    let ws_canon = fs::canonicalize(workspace).map_err(|e| CoreError::format_io(workspace, e))?;
    let mut cur = ws_canon.clone();
    for comp in components {
        validate_single_dir_component(comp)?;
        cur = cur.join(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(CoreError::Validation(format!(
                        "unsafe_run_directory: '{}' must be a real non-symlink directory inside workspace",
                        cur.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(CoreError::format_io(&cur, err)),
        }
        let canon_cur = fs::canonicalize(&cur).map_err(|e| CoreError::format_io(&cur, e))?;
        if !canon_cur.starts_with(&ws_canon) {
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: '{}' escapes workspace root",
                cur.display()
            )));
        }
    }
    Ok(Some(cur))
}

#[cfg(unix)]
fn open_confined_dir_fd(
    workspace: &Path,
    dir_components: &[&str],
) -> CoreResult<(rustix::fd::OwnedFd, rustix::fs::Stat)> {
    use rustix::fs::{CWD, Mode, OFlags, fstat, openat};
    use rustix::io::Errno;

    let mut cur_fd = openat(
        CWD,
        workspace,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| CoreError::format_io(workspace, io::Error::from(e)))?;
    for comp in dir_components {
        validate_single_dir_component(comp)?;
        let next_fd = openat(
            &cur_fd,
            *comp,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| match err {
            Errno::LOOP | Errno::NOTDIR => CoreError::Validation(format!(
                "unsafe_run_directory: confined path component '{comp}' is a symlink or not a directory"
            )),
            Errno::NOENT => CoreError::Validation(format!(
                "unsafe_run_directory: confined directory component '{comp}' does not exist"
            )),
            other => CoreError::format_io(&workspace.join(comp), io::Error::from(other)),
        })?;
        cur_fd = next_fd;
    }
    let st = fstat(&cur_fd).map_err(|e| CoreError::format_io(workspace, io::Error::from(e)))?;
    Ok((cur_fd, st))
}

pub type ReconcilePublishHook<'a> = dyn Fn(&str) -> CoreResult<()> + 'a;

fn write_confined_new_json_file_with_hook(
    workspace: &Path,
    dir_components: &[&str],
    file_name: &str,
    value: &Value,
    on_before_publish: Option<&ReconcilePublishHook<'_>>,
) -> CoreResult<()> {
    validate_single_dir_component(file_name)?;
    let encoded = encode_canonical_json(value)?;
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());

    #[cfg(unix)]
    {
        use rustix::fs::{
            AtFlags, FileType, Mode, OFlags, fstat, fsync, linkat, openat, statat, unlinkat,
        };
        use rustix::io::Errno;
        use std::io::{Read, Seek, SeekFrom};

        let unlink_if_same_identity = |dir_fd: &rustix::fd::OwnedFd, name: &str, expected_id| {
            if let Ok(st) = statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW)
                && FileType::from_raw_mode(st.st_mode) == FileType::RegularFile
                && (st.st_dev, st.st_ino) == expected_id
            {
                let _ = unlinkat(dir_fd, name, AtFlags::empty());
            }
        };

        // Open the confined directory capability step-by-step via openat(O_DIRECTORY | O_NOFOLLOW),
        // keep the staged file descriptor open across publication, and verify exact inode,
        // permissions, and bytes so neither parent directory replacement nor staged leaf replacement
        // can divert publication (P1-G, P1-B, P1-5).
        let (dir_fd, dir_stat) = open_confined_dir_fd(workspace, dir_components)?;
        let pinned_dir_identity = (dir_stat.st_dev, dir_stat.st_ino);

        let mut created_tmp: Option<(String, File)> = None;
        for attempt in 0..MAX_CONFINED_TEMP_ATTEMPTS {
            let tmp_name = format!(".{file_name}.{pid}.{nanos}.{attempt}.recover.tmp");
            match openat(
                &dir_fd,
                &tmp_name,
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(fd) => {
                    created_tmp = Some((tmp_name, File::from(fd)));
                    break;
                }
                Err(Errno::EXIST) => continue,
                Err(err) => {
                    return Err(CoreError::format_io(
                        &PathBuf::from(&tmp_name),
                        io::Error::from(err),
                    ));
                }
            }
        }
        let (tmp_name, mut tmp_file) = created_tmp.ok_or_else(|| {
            CoreError::Validation(format!(
                "failed to allocate unique recovery temp file for '{file_name}'"
            ))
        })?;

        let stage_result = (|| -> io::Result<()> {
            tmp_file.write_all(encoded.as_bytes())?;
            tmp_file.sync_all()?;
            tmp_file.set_permissions(fs::Permissions::from_mode(0o400))?;
            Ok(())
        })();
        if let Err(err) = stage_result {
            drop(tmp_file);
            let _ = unlinkat(&dir_fd, &tmp_name, AtFlags::empty());
            return Err(CoreError::format_io(&PathBuf::from(&tmp_name), err));
        }
        let staged_stat = fstat(&tmp_file)
            .map_err(|err| CoreError::format_io(&PathBuf::from(&tmp_name), io::Error::from(err)))?;
        let staged_identity = (staged_stat.st_dev, staged_stat.st_ino);

        if let Some(hook) = on_before_publish
            && let Err(err) = hook(file_name)
        {
            unlink_if_same_identity(&dir_fd, &tmp_name, staged_identity);
            drop(tmp_file);
            return Err(err);
        }

        // Re-verify the confined chain resolves to the exact pinned directory descriptor BEFORE
        // publishing so a directory replacement or disappearance aborts with zero unintended writes.
        match open_confined_dir_fd(workspace, dir_components) {
            Ok((_recheck_fd, recheck_stat))
                if (recheck_stat.st_dev, recheck_stat.st_ino) == pinned_dir_identity => {}
            Ok(_) => {
                unlink_if_same_identity(&dir_fd, &tmp_name, staged_identity);
                drop(tmp_file);
                return Err(CoreError::Validation(format!(
                    "unsafe_run_directory: confined directory for '{file_name}' changed before publication"
                )));
            }
            Err(err) => {
                unlink_if_same_identity(&dir_fd, &tmp_name, staged_identity);
                drop(tmp_file);
                return Err(err);
            }
        }

        // Verify the staged temporary directory entry still refers to our open staged inode AND
        // verify the exact staged bytes directly through our retained descriptor BEFORE linkat (P1-6).
        let pre_link_stat = match statat(&dir_fd, &tmp_name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(err) => {
                drop(tmp_file);
                return Err(CoreError::Validation(format!(
                    "unsafe_run_directory: staged temp leaf '{tmp_name}' disappeared before publication: {err}"
                )));
            }
        };
        if FileType::from_raw_mode(pre_link_stat.st_mode) != FileType::RegularFile
            || (pre_link_stat.st_dev, pre_link_stat.st_ino) != staged_identity
            || (pre_link_stat.st_mode & 0o777) != 0o400
        {
            drop(tmp_file);
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: staged temp leaf '{tmp_name}' identity or permissions drifted before publication"
            )));
        }
        let mut pre_link_bytes = Vec::with_capacity(encoded.len());
        if let Err(err) = tmp_file
            .seek(SeekFrom::Start(0))
            .and_then(|_| tmp_file.read_to_end(&mut pre_link_bytes))
        {
            unlink_if_same_identity(&dir_fd, &tmp_name, staged_identity);
            drop(tmp_file);
            return Err(CoreError::format_io(&PathBuf::from(&tmp_name), err));
        }
        if pre_link_bytes != encoded.as_bytes() {
            unlink_if_same_identity(&dir_fd, &tmp_name, staged_identity);
            drop(tmp_file);
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: staged temp leaf '{tmp_name}' bytes drifted before publication"
            )));
        }

        if let Err(err) = linkat(&dir_fd, &tmp_name, &dir_fd, file_name, AtFlags::empty()) {
            unlink_if_same_identity(&dir_fd, &tmp_name, staged_identity);
            drop(tmp_file);
            return Err(CoreError::format_io(
                &PathBuf::from(file_name),
                io::Error::from(err),
            ));
        }
        unlink_if_same_identity(&dir_fd, &tmp_name, staged_identity);

        let rollback_published_staged_inode = || {
            unlink_if_same_identity(&dir_fd, file_name, staged_identity);
            let _ = fsync(&dir_fd);
        };

        if let Err(err) = fsync(&dir_fd)
            && !matches!(err, Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP)
        {
            rollback_published_staged_inode();
            drop(tmp_file);
            return Err(CoreError::format_io(
                &PathBuf::from(file_name),
                io::Error::from(err),
            ));
        }

        let (_post_fd, post_stat) = match open_confined_dir_fd(workspace, dir_components) {
            Ok(pair) => pair,
            Err(err) => {
                rollback_published_staged_inode();
                drop(tmp_file);
                return Err(err);
            }
        };
        if (post_stat.st_dev, post_stat.st_ino) != pinned_dir_identity {
            rollback_published_staged_inode();
            drop(tmp_file);
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: confined directory for '{file_name}' changed during publication"
            )));
        }
        let pub_fd = match openat(
            &dir_fd,
            file_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(err) => {
                rollback_published_staged_inode();
                drop(tmp_file);
                return Err(CoreError::format_io(
                    &PathBuf::from(file_name),
                    io::Error::from(err),
                ));
            }
        };
        let mut pub_file = File::from(pub_fd);
        let pub_stat = match fstat(&pub_file) {
            Ok(st) => st,
            Err(err) => {
                drop(pub_file);
                rollback_published_staged_inode();
                drop(tmp_file);
                return Err(CoreError::format_io(
                    &PathBuf::from(file_name),
                    io::Error::from(err),
                ));
            }
        };
        if FileType::from_raw_mode(pub_stat.st_mode) != FileType::RegularFile
            || (pub_stat.st_dev, pub_stat.st_ino) != staged_identity
            || (pub_stat.st_mode & 0o777) != 0o400
        {
            drop(pub_file);
            rollback_published_staged_inode();
            drop(tmp_file);
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: published '{file_name}' identity or permissions do not match staged descriptor"
            )));
        }
        let mut published_bytes = Vec::with_capacity(encoded.len());
        if let Err(err) = pub_file.read_to_end(&mut published_bytes) {
            drop(pub_file);
            rollback_published_staged_inode();
            drop(tmp_file);
            return Err(CoreError::format_io(&PathBuf::from(file_name), err));
        }
        drop(pub_file);
        if published_bytes != encoded.as_bytes() {
            rollback_published_staged_inode();
            drop(tmp_file);
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: published '{file_name}' bytes do not match canonical staged content"
            )));
        }
        drop(tmp_file);
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let verified_dir = verify_existing_confined_dir_chain(workspace, dir_components)?
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "unsafe_run_directory: target directory for '{file_name}' does not exist"
                ))
            })?;
        let dir_handle =
            File::open(&verified_dir).map_err(|e| CoreError::format_io(&verified_dir, e))?;
        if !dir_handle
            .metadata()
            .map_err(|e| CoreError::format_io(&verified_dir, e))?
            .is_dir()
        {
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: '{}' is not a directory",
                verified_dir.display()
            )));
        }
        let mut created_tmp: Option<(PathBuf, File)> = None;
        for attempt in 0..MAX_CONFINED_TEMP_ATTEMPTS {
            let candidate =
                verified_dir.join(format!(".{file_name}.{pid}.{nanos}.{attempt}.recover.tmp"));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            match opts.open(&candidate) {
                Ok(file) => {
                    created_tmp = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(CoreError::format_io(&candidate, err)),
            }
        }
        let (tmp_path, mut tmp_file) = created_tmp.ok_or_else(|| {
            CoreError::Validation(format!(
                "failed to allocate unique recovery temp file for '{file_name}'"
            ))
        })?;
        let stage_result = (|| -> io::Result<()> {
            tmp_file.write_all(encoded.as_bytes())?;
            tmp_file.sync_all()?;
            Ok(())
        })();
        drop(tmp_file);
        if let Err(err) = stage_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(CoreError::format_io(&tmp_path, err));
        }
        if let Some(hook) = on_before_publish
            && let Err(err) = hook(file_name)
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        let pre_dir = match verify_existing_confined_dir_chain(workspace, dir_components) {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(CoreError::Validation(format!(
                    "unsafe_run_directory: target directory for '{file_name}' disappeared before publication"
                )));
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        };
        if pre_dir != verified_dir {
            let _ = fs::remove_file(&tmp_path);
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: confined directory for '{file_name}' changed before publication"
            )));
        }
        let target = verified_dir.join(file_name);
        if let Err(err) = fs::hard_link(&tmp_path, &target) {
            let _ = fs::remove_file(&tmp_path);
            return Err(CoreError::format_io(&target, err));
        }
        let _ = fs::remove_file(&tmp_path);
        let post_dir =
            verify_existing_confined_dir_chain(workspace, dir_components)?.ok_or_else(|| {
                CoreError::Validation(format!(
                    "unsafe_run_directory: target directory for '{file_name}' disappeared after write"
                ))
            })?;
        let canon_target =
            fs::canonicalize(&target).map_err(|e| CoreError::format_io(&target, e))?;
        if !canon_target.starts_with(&post_dir) {
            return Err(CoreError::Validation(format!(
                "unsafe_run_directory: reconstructed '{}' escapes confined run directory",
                target.display()
            )));
        }
        Ok(())
    }
}

const RESERVED_STAGING_DIRS: &[&str] = &["logs", "results", "plots"];

fn validate_not_reserved_staging_dir(label: &str, rel_path: &str) -> CoreResult<()> {
    let key = normalize_stage_collision_key(rel_path);
    if RESERVED_STAGING_DIRS.contains(&key.as_str()) {
        return Err(CoreError::Validation(format!(
            "staging_collision: {label} '{rel_path}' collides with precreated staging directory '{key}'"
        )));
    }
    Ok(())
}

fn validate_staging_and_output_namespaces(
    staged_paths: &[String],
    declared_outputs: &[String],
    metric_output: Option<&str>,
    stem: &str,
) -> CoreResult<()> {
    for staged in staged_paths {
        validate_not_reserved_staging_dir("staged path", staged)?;
    }
    let mut output_collision_pool: Vec<String> = Vec::new();
    for out_path in declared_outputs
        .iter()
        .filter(|p| *p != "stdout" && *p != "stderr")
    {
        validate_not_reserved_staging_dir("output path", out_path)?;
        if staged_paths
            .iter()
            .any(|staged| paths_collide_in_stage_tree(staged, out_path))
        {
            return Err(CoreError::Validation(format!(
                "staging_collision: output path '{out_path}' collides with staged script or input"
            )));
        }
        if output_collision_pool
            .iter()
            .any(|existing| paths_collide_in_stage_tree(existing, out_path))
        {
            return Err(CoreError::Validation(format!(
                "output_collision: output path '{out_path}' collides with another declared output"
            )));
        }
        output_collision_pool.push(out_path.clone());
    }
    if let Some(metric_rel) = metric_output {
        validate_not_reserved_staging_dir("metric_output", metric_rel)?;
        if staged_paths
            .iter()
            .any(|staged| paths_collide_in_stage_tree(staged, metric_rel))
        {
            return Err(CoreError::Validation(format!(
                "staging_collision: metric_output '{metric_rel}' collides with staged script or input"
            )));
        }
        let metric_exact_declared = declared_outputs.iter().any(|p| p == metric_rel);
        if !metric_exact_declared {
            if output_collision_pool
                .iter()
                .any(|existing| paths_collide_in_stage_tree(existing, metric_rel))
            {
                return Err(CoreError::Validation(format!(
                    "output_collision: metric_output '{metric_rel}' collides with a different declared output path"
                )));
            }
            // Include explicit metric_output in the effective output pool before checking implicit metric collisions (P2-1).
            output_collision_pool.push(metric_rel.to_string());
        }
    }
    // Always reserve the implicit fallback metric output path `results/{stem}.json` against staged inputs
    // and conflicting output prefixes so a staged historical file can never supply a run metric (P0-B).
    let implicit_metric_rel = format!("results/{stem}.json");
    if staged_paths
        .iter()
        .any(|staged| paths_collide_in_stage_tree(staged, &implicit_metric_rel))
    {
        return Err(CoreError::Validation(format!(
            "staging_collision: implicit fallback metric path '{implicit_metric_rel}' collides with staged script or input"
        )));
    }
    let implicit_exact_declared = declared_outputs.iter().any(|p| p == &implicit_metric_rel)
        || metric_output == Some(implicit_metric_rel.as_str());
    if !implicit_exact_declared
        && output_collision_pool
            .iter()
            .any(|existing| paths_collide_in_stage_tree(existing, &implicit_metric_rel))
    {
        return Err(CoreError::Validation(format!(
            "output_collision: implicit fallback metric path '{implicit_metric_rel}' collides with a declared output path"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunBindingInput {
    pub admission_id: String,
    pub cycle_id: String,
    pub script: String,
    pub backend: String,
    pub timeout_seconds: f64,
    pub seed: Option<i64>,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub declared_outputs: Vec<String>,
    pub metric_output: Option<String>,
    pub interpreter: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredOutputSpec {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub requirement_id: Option<String>,
    pub path: String,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RunOutputEntry {
    Path(String),
    Spec(DeclaredOutputSpec),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunBindingRequest {
    pub admission_id: String,
    #[serde(default)]
    pub cycle_id: Option<String>,
    pub script: String,
    pub backend: String,
    pub timeout_seconds: f64,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub declared_outputs: Option<Vec<String>>,
    #[serde(default)]
    pub outputs: Option<Vec<RunOutputEntry>>,
    #[serde(default)]
    pub metric_output: Option<String>,
    #[serde(default)]
    pub interpreter: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub usage_unit: Option<String>,
}

impl From<&RunBindingInput> for RunBindingRequest {
    fn from(input: &RunBindingInput) -> Self {
        Self {
            admission_id: input.admission_id.clone(),
            cycle_id: Some(input.cycle_id.clone()),
            script: input.script.clone(),
            backend: input.backend.clone(),
            timeout_seconds: input.timeout_seconds,
            seed: input.seed,
            inputs: input.inputs.clone(),
            declared_outputs: Some(input.declared_outputs.clone()),
            outputs: None,
            metric_output: input.metric_output.clone(),
            interpreter: input.interpreter.clone(),
            args: None,
            usage_unit: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunExperimentOptions {
    pub script: String,
    pub backend: String,
    pub timeout_seconds: f64,
    pub seed: Option<i64>,
    pub admission_id: String,
    pub expected_revision: Option<u64>,
    pub request_id: String,
    pub stream_limit_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ProbeOptions {
    pub id: String,
    pub question: String,
    pub script: PathBuf,
    pub inputs: Vec<PathBuf>,
    pub output_dir: String,
    pub timeout_seconds: f64,
    pub observation: String,
    pub cycle_id: Option<String>,
    pub program_path: Option<String>,
    pub read_outputs: Vec<String>,
    pub stream_limit_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ColabScanResult {
    pub claimed: Vec<String>,
    pub executed: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_reservations: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_errors: Vec<Value>,
}

type SpawnPersistHook<'a> = Box<dyn FnOnce(u32, Option<String>) -> CoreResult<()> + Send + 'a>;

struct SpawnMarkerSpec<'a> {
    path: &'a Path,
    run_id: &'a str,
    generation_id: &'a str,
    on_pid_persisted: Option<SpawnPersistHook<'a>>,
}

struct CappedCommandParams<'a> {
    program: &'a str,
    args: &'a [String],
    work_dir: &'a Path,
    stdout_path: &'a Path,
    stderr_path: &'a Path,
    timeout_seconds: f64,
    stream_limit_bytes: u64,
    seed: Option<i64>,
    spawn_marker: Option<SpawnMarkerSpec<'a>>,
}

#[derive(Clone, Debug)]
struct StreamCaptureEvidence {
    bytes: Vec<u8>,
    bytes_written: u64,
    sha256: String,
    drain_incomplete: bool,
    #[cfg(unix)]
    file_identity: Option<(u64, u64)>,
}

struct StreamPumpOutcome {
    overflow: bool,
    io_error: Option<String>,
    capture: StreamCaptureEvidence,
}

struct CommandOutcome {
    status: String,
    exit_code: Option<i32>,
    duration_s: f64,
    spawned_pid: Option<u32>,
    spawned_start_time: Option<String>,
    stdout_capture: StreamCaptureEvidence,
    stderr_capture: StreamCaptureEvidence,
}

pub(crate) fn verify_execution_binding_digest(binding: &Value) -> CoreResult<String> {
    let obj = binding.as_object().ok_or_else(|| {
        CoreError::Validation(
            "binding_digest_invalid: execution_binding must be a JSON object".into(),
        )
    })?;
    let declared_digest = obj
        .get("binding_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(
                "binding_digest_missing: execution_binding is missing binding_digest".into(),
            )
        })?;
    crate::store::validate_sha256_hex(declared_digest)?;
    let mut core_map = obj.clone();
    core_map.remove("id");
    core_map.remove("binding_digest");
    let computed_digest = compute_canonical_digest(&Value::Object(core_map))?;
    if computed_digest != declared_digest {
        return Err(CoreError::Validation(format!(
            "binding_digest_mismatch: execution_binding contents digest '{computed_digest}' disagrees with committed binding_digest '{declared_digest}'"
        )));
    }
    Ok(declared_digest.to_string())
}

fn validate_positive_timeout(timeout_seconds: f64) -> CoreResult<Duration> {
    if !timeout_seconds.is_finite() || timeout_seconds <= 0.0 {
        return Err(CoreError::Usage(format!(
            "timeout must be a finite positive number (got {timeout_seconds})"
        )));
    }
    Duration::try_from_secs_f64(timeout_seconds).map_err(|_| {
        CoreError::Usage(format!(
            "timeout exceeds representable duration range (got {timeout_seconds})"
        ))
    })
}

fn validate_execution_backend(backend: &str) -> CoreResult<&'static str> {
    let trimmed = backend.trim();
    SUPPORTED_EXECUTION_BACKENDS
        .iter()
        .copied()
        .find(|allowed| *allowed == trimmed)
        .ok_or_else(|| {
            CoreError::Usage(format!(
                "unsupported execution backend '{backend}' (expected one of: {})",
                SUPPORTED_EXECUTION_BACKENDS.join(", ")
            ))
        })
}

fn normalize_stage_collision_key(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

fn paths_collide_in_stage_tree(a: &str, b: &str) -> bool {
    let norm_a = normalize_stage_collision_key(a);
    let norm_b = normalize_stage_collision_key(b);
    if norm_a == norm_b {
        return true;
    }
    let prefix_a = format!("{norm_a}/");
    let prefix_b = format!("{norm_b}/");
    norm_b.starts_with(&prefix_a) || norm_a.starts_with(&prefix_b)
}

fn resolve_input_file_for_staging(workspace: &Path, raw_in: &str) -> CoreResult<(String, PathBuf)> {
    let rel = normalize_safe_rel_path("input", raw_in, false)?;
    if is_sealed_source_rel_path(&rel) {
        return Err(CoreError::Validation(format!(
            "artifact_sealed: refusing to stage sealed artifact '{rel}'"
        )));
    }
    let direct_candidate = workspace.join(&rel);
    if fs::symlink_metadata(&direct_candidate).is_ok() {
        let abs = verify_no_symlink_components(workspace, &rel)?;
        reject_sealed_workspace_path(workspace, &abs, "experiment input")?;
        return Ok((rel, abs));
    }
    if !rel.starts_with("experiment/") {
        let exp_rel = format!("experiment/{rel}");
        let exp_candidate = workspace.join(&exp_rel);
        if fs::symlink_metadata(&exp_candidate).is_ok() {
            let abs = verify_no_symlink_components(workspace, &exp_rel)?;
            reject_sealed_workspace_path(workspace, &abs, "experiment input")?;
            return Ok((rel, abs));
        }
    }
    let abs = verify_no_symlink_components(workspace, &rel)?;
    reject_sealed_workspace_path(workspace, &abs, "experiment input")?;
    Ok((rel, abs))
}

fn resolve_staged_input_rel(rel: &str) -> &str {
    rel.strip_prefix("experiment/").unwrap_or(rel)
}

fn normalize_run_outputs(
    declared_outputs: Option<&[String]>,
    outputs: Option<&[RunOutputEntry]>,
) -> CoreResult<(Vec<String>, Vec<DeclaredOutputSpec>)> {
    let normalize_output_path = |raw: &str| -> CoreResult<String> {
        if raw == "stdout" || raw == "stderr" {
            Ok(raw.to_string())
        } else {
            normalize_safe_rel_path("declared_output", raw, false)
        }
    };

    let mut norm_declared = Vec::new();
    let mut declared_norm_paths: Vec<String> = Vec::new();
    if let Some(items) = declared_outputs {
        let mut seen = BTreeSet::new();
        for raw_out in items {
            let norm = normalize_output_path(raw_out)?;
            if !seen.insert(norm.clone()) {
                return Err(CoreError::Validation(format!(
                    "duplicate declared output path '{norm}'"
                )));
            }
            if norm != "stdout" && norm != "stderr" {
                if declared_norm_paths
                    .iter()
                    .any(|existing| paths_collide_in_stage_tree(existing, &norm))
                {
                    return Err(CoreError::Validation(format!(
                        "output_collision: declared output path '{norm}' collides with another declared output path"
                    )));
                }
                declared_norm_paths.push(norm.clone());
            }
            norm_declared.push(norm);
        }
    }

    let mut norm_specs = Vec::new();
    let mut paths_from_outputs = Vec::new();
    if let Some(entries) = outputs {
        let mut seen_paths = BTreeSet::new();
        let mut seen_ids = BTreeSet::new();
        let mut seen_effective_keys = BTreeSet::new();
        let mut output_norm_paths: Vec<String> = Vec::new();
        for entry in entries {
            let mut spec = match entry {
                RunOutputEntry::Path(p) => DeclaredOutputSpec {
                    id: None,
                    requirement_id: None,
                    path: p.clone(),
                    media_type: None,
                    optional: false,
                },
                RunOutputEntry::Spec(s) => s.clone(),
            };
            spec.path = normalize_output_path(&spec.path)?;
            if !seen_paths.insert(spec.path.clone()) {
                return Err(CoreError::Validation(format!(
                    "duplicate output path '{}'",
                    spec.path
                )));
            }
            if spec.path != "stdout" && spec.path != "stderr" {
                if output_norm_paths
                    .iter()
                    .any(|existing| paths_collide_in_stage_tree(existing, &spec.path))
                {
                    return Err(CoreError::Validation(format!(
                        "output_collision: output path '{}' collides with another output path",
                        spec.path
                    )));
                }
                output_norm_paths.push(spec.path.clone());
            }
            if let Some(ref id) = spec.id {
                let trimmed = id.trim();
                if trimmed.is_empty() {
                    return Err(CoreError::Validation(
                        "outputs[].id must not be empty".into(),
                    ));
                }
                if !seen_ids.insert(trimmed.to_string()) {
                    return Err(CoreError::Validation(format!(
                        "duplicate output id '{trimmed}'"
                    )));
                }
                spec.id = Some(trimmed.to_string());
            }
            let effective_key = spec.id.as_deref().unwrap_or(spec.path.as_str()).to_string();
            if !seen_effective_keys.insert(effective_key.clone()) {
                return Err(CoreError::Validation(format!(
                    "output_key_collision: output effective key '{effective_key}' collides with another output id or path"
                )));
            }
            if let Some(ref req_id) = spec.requirement_id {
                let trimmed = req_id.trim();
                if trimmed.is_empty() {
                    return Err(CoreError::Validation(
                        "outputs[].requirement_id must not be empty".into(),
                    ));
                }
                spec.requirement_id = Some(trimmed.to_string());
            }
            if let Some(ref media_type) = spec.media_type {
                let trimmed = media_type.trim();
                if trimmed.is_empty() {
                    return Err(CoreError::Validation(
                        "outputs[].media_type must not be empty".into(),
                    ));
                }
                spec.media_type = Some(trimmed.to_string());
            }
            paths_from_outputs.push(spec.path.clone());
            norm_specs.push(spec);
        }
    }

    match (declared_outputs.is_some(), outputs.is_some()) {
        (true, true) => {
            if norm_declared != paths_from_outputs {
                return Err(CoreError::Validation(
                    "conflicting 'declared_outputs' and 'outputs' in bind-run payload".into(),
                ));
            }
            Ok((norm_declared, norm_specs))
        }
        (true, false) => Ok((norm_declared, Vec::new())),
        (false, true) => Ok((paths_from_outputs, norm_specs)),
        (false, false) => Ok((Vec::new(), Vec::new())),
    }
}

fn validate_identifier_token(field: &str, raw: &str) -> CoreResult<()> {
    static ID_RE: OnceLock<Result<Regex, String>> = OnceLock::new();
    let re = ID_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$").map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| CoreError::Validation(e.clone()))?;
    if !re.is_match(raw) {
        return Err(CoreError::Usage(format!(
            "invalid {field} '{raw}': expected [A-Za-z0-9][A-Za-z0-9_.-]*"
        )));
    }
    Ok(())
}

fn normalize_safe_rel_path(field: &str, raw: &str, allow_dot: bool) -> CoreResult<String> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err(CoreError::Usage(format!(
            "invalid relative path for {field}: '{raw}'"
        )));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(CoreError::Usage(format!(
            "{field} must be a relative path: '{raw}'"
        )));
    }
    let mut parts: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    CoreError::Usage(format!("{field} contains non-UTF-8 segment: '{raw}'"))
                })?;
                if s.is_empty() {
                    return Err(CoreError::Usage(format!(
                        "invalid relative path for {field}: '{raw}'"
                    )));
                }
                parts.push(s.to_string());
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::Usage(format!(
                    "{field} escapes workspace root: '{raw}'"
                )));
            }
        }
    }
    if parts.is_empty() {
        if allow_dot {
            return Ok(".".to_string());
        }
        return Err(CoreError::Usage(format!(
            "{field} must point to a file path: '{raw}'"
        )));
    }
    Ok(parts.join("/"))
}

fn verify_no_symlink_components(base: &Path, rel: &str) -> CoreResult<PathBuf> {
    let mut cur = base.to_path_buf();
    if rel == "." {
        return Ok(cur);
    }
    for seg in rel.split('/') {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|_| {
            CoreError::Usage(format!(
                "path does not exist under {}: '{rel}'",
                base.display()
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::Usage(format!(
                "refusing symlink path component: {}",
                cur.display()
            )));
        }
    }
    Ok(cur)
}

fn normalize_experiment_script_for_binding(
    workspace: &Path,
    raw: &str,
    bound_script: &str,
    is_layout_v2: bool,
) -> CoreResult<String> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err(CoreError::Usage(format!(
            "invalid relative path for script: '{raw}'"
        )));
    }
    let exp_root = workspace.join("experiment");
    let candidate = Path::new(raw);
    let lexical = if candidate.is_absolute() {
        let stripped = candidate.strip_prefix(&exp_root).or_else(|_| {
            let canon_exp = fs::canonicalize(&exp_root).map_err(|_| ())?;
            candidate.strip_prefix(&canon_exp).map_err(|_| ())
        });
        let rel_path = stripped.map_err(|_| {
            CoreError::Usage(format!(
                "script path escapes experiment/: {}",
                candidate.display()
            ))
        })?;
        let rel_str = rel_path
            .to_str()
            .ok_or_else(|| CoreError::Usage(format!("script path is not valid UTF-8: '{raw}'")))?;
        normalize_safe_rel_path("script", rel_str, false)?
    } else {
        normalize_safe_rel_path("script", raw, false)?
    };
    let effective_bound = if is_layout_v2 {
        bound_script
    } else {
        bound_script
            .strip_prefix("experiment/")
            .unwrap_or(bound_script)
    };
    if lexical == effective_bound {
        return Ok(effective_bound.to_string());
    }
    if let Some(stripped) = lexical.strip_prefix("experiment/")
        && stripped == effective_bound
    {
        return Ok(effective_bound.to_string());
    }
    Ok(lexical)
}

fn normalize_experiment_script_rel(workspace: &Path, raw: &str) -> CoreResult<String> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err(CoreError::Usage(format!(
            "invalid relative path for script: '{raw}'"
        )));
    }
    let exp_root = workspace.join("experiment");
    let candidate = Path::new(raw);
    let trimmed_rel: String = if candidate.is_absolute() {
        let stripped = candidate.strip_prefix(&exp_root).or_else(|_| {
            let canon_exp = fs::canonicalize(&exp_root).map_err(|_| ())?;
            candidate.strip_prefix(&canon_exp).map_err(|_| ())
        });
        let rel_path = stripped.map_err(|_| {
            CoreError::Usage(format!(
                "script path escapes experiment/: {}",
                candidate.display()
            ))
        })?;
        rel_path
            .to_str()
            .ok_or_else(|| CoreError::Usage(format!("script path is not valid UTF-8: '{raw}'")))?
            .to_string()
    } else {
        let pre = normalize_safe_rel_path("script", raw, false)?;
        if let Some(stripped) = pre.strip_prefix("experiment/")
            && !exp_root.join(&pre).exists()
            && exp_root.join(stripped).exists()
        {
            stripped.to_string()
        } else {
            pre
        }
    };
    normalize_safe_rel_path("script", &trimmed_rel, false)
}

fn resolve_experiment_script(workspace: &Path, raw: &str) -> CoreResult<(PathBuf, String, String)> {
    let exp_root = workspace.join("experiment");
    let exp_meta = fs::symlink_metadata(&exp_root).map_err(|_| {
        CoreError::Usage(format!(
            "experiment directory does not exist: {}",
            exp_root.display()
        ))
    })?;
    if exp_meta.file_type().is_symlink() || !exp_meta.is_dir() {
        return Err(CoreError::Usage(format!(
            "experiment directory must be a real directory: {}",
            exp_root.display()
        )));
    }

    let rel = normalize_experiment_script_rel(workspace, raw)?;
    let abs = verify_no_symlink_components(&exp_root, &rel)?;
    reject_sealed_workspace_path(workspace, &abs, "experiment script")?;
    let meta = fs::symlink_metadata(&abs).map_err(|e| CoreError::format_io(&abs, e))?;
    if !meta.is_file() {
        return Err(CoreError::Usage(format!(
            "script is not a regular file: {}",
            abs.display()
        )));
    }
    let stem = abs
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Usage(format!("script has no valid file stem: '{rel}'")))?
        .to_string();
    Ok((abs, rel, stem))
}

fn stage_readonly_file(dest: &Path, bytes: &[u8]) -> CoreResult<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
    }
    write_atomic_bytes(dest, bytes, false)?;
    #[cfg(unix)]
    fs::set_permissions(dest, fs::Permissions::from_mode(0o444))
        .map_err(|e| CoreError::format_io(dest, e))?;
    Ok(())
}

fn stage_readonly_file_exclusive(dest: &Path, bytes: &[u8]) -> CoreResult<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o444);
    let mut file = opts.open(dest).map_err(|err| {
        if err.kind() == io::ErrorKind::AlreadyExists {
            CoreError::Validation(format!(
                "staging_collision: destination '{}' already exists in staging tree",
                dest.display()
            ))
        } else {
            CoreError::format_io(dest, err)
        }
    })?;
    file.write_all(bytes)
        .map_err(|e| CoreError::format_io(dest, e))?;
    file.sync_all().map_err(|e| CoreError::format_io(dest, e))?;
    #[cfg(unix)]
    fs::set_permissions(dest, fs::Permissions::from_mode(0o444))
        .map_err(|e| CoreError::format_io(dest, e))?;
    Ok(())
}

fn detect_probe_interpreter(script_path: &Path, script_bytes: &[u8]) -> String {
    if let Some(first_line) = script_bytes.split(|b| *b == b'\n').next()
        && let Some(rest) = first_line.strip_prefix(b"#!")
        && let Ok(text) = std::str::from_utf8(rest)
    {
        let mut parts = text.split_whitespace();
        if let Some(bin) = parts.next() {
            if bin.ends_with("/env")
                && let Some(target) = parts.next()
            {
                return target.to_string();
            }
            if !bin.is_empty() {
                return bin.to_string();
            }
        }
    }
    match script_path.extension().and_then(|e| e.to_str()) {
        Some("sh") => "sh".to_string(),
        _ => "python3".to_string(),
    }
}

async fn pump_capped_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    mut file: File,
    dest_path: PathBuf,
    limit_bytes: u64,
    overflow_tx: watch::Sender<bool>,
    cancel_notify: Arc<Notify>,
) -> StreamPumpOutcome {
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut written: u64 = 0;
    let mut overflow = false;
    let mut drain_incomplete = false;
    let mut hasher = Sha256::new();
    let mut captured: Vec<u8> = Vec::new();
    #[cfg(unix)]
    let file_identity = file.metadata().ok().map(|m| (m.dev(), m.ino()));

    let make_capture = |bytes: Vec<u8>,
                        bytes_written: u64,
                        h: Sha256,
                        incomplete: bool|
     -> StreamCaptureEvidence {
        let mut digest = String::with_capacity(64);
        for b in h.finalize() {
            use std::fmt::Write as _;
            let _ = write!(digest, "{b:02x}");
        }
        StreamCaptureEvidence {
            bytes,
            bytes_written,
            sha256: digest,
            drain_incomplete: incomplete,
            #[cfg(unix)]
            file_identity,
        }
    };

    loop {
        let read_outcome = tokio::select! {
            biased;
            () = cancel_notify.notified() => {
                drain_incomplete = true;
                break;
            }
            res = reader.read(&mut buf) => res,
        };
        match read_outcome {
            Ok(0) => break,
            Ok(n) => {
                let remaining = limit_bytes.saturating_sub(written);
                let to_write = (n as u64).min(remaining) as usize;
                if to_write > 0 {
                    let slice = &buf[..to_write];
                    if let Err(err) = file.write_all(slice) {
                        return StreamPumpOutcome {
                            overflow,
                            io_error: Some(format!(
                                "failed to write {}: {err}",
                                dest_path.display()
                            )),
                            capture: make_capture(captured, written, hasher, drain_incomplete),
                        };
                    }
                    hasher.update(slice);
                    captured.extend_from_slice(slice);
                }
                written = written.saturating_add(to_write as u64);
                if (n as u64) > remaining {
                    overflow = true;
                    let _ = overflow_tx.send(true);
                    break;
                }
            }
            Err(err) => {
                return StreamPumpOutcome {
                    overflow,
                    io_error: Some(format!("stream read error: {err}")),
                    capture: make_capture(captured, written, hasher, drain_incomplete),
                };
            }
        }
    }

    if let Err(err) = file.sync_all() {
        return StreamPumpOutcome {
            overflow,
            io_error: Some(format!("failed to sync {}: {err}", dest_path.display())),
            capture: make_capture(captured, written, hasher, drain_incomplete),
        };
    }

    StreamPumpOutcome {
        overflow,
        io_error: None,
        capture: make_capture(captured, written, hasher, drain_incomplete),
    }
}

async fn wait_for_stream_overflow(overflow_rx: &mut watch::Receiver<bool>) {
    if overflow_rx.wait_for(|&exceeded| exceeded).await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn execute_capped_command(params: CappedCommandParams<'_>) -> CoreResult<CommandOutcome> {
    // Supervised launch handshake (P0-2): when spawn_marker is provided on Unix, start a minimal POSIX
    // stdin-gated wrapper that blocks before `exec "$@"` until `spawn.json` is durably written with the
    // exact PID and released via `"GO\n"`. If the launcher dies before PID persistence, EOF on stdin causes
    // the child to exit 126 without running the workload.
    #[cfg(unix)]
    let use_supervised_gate = params.spawn_marker.is_some();
    #[cfg(not(unix))]
    let use_supervised_gate = false;

    let mut cmd = if use_supervised_gate {
        let mut gate_cmd = Command::new("/bin/sh");
        gate_cmd
            .arg("-c")
            .arg("IFS= read -r g && [ \"$g\" = \"GO\" ] || exit 126; exec \"$@\" </dev/null")
            .arg("_")
            .arg(params.program)
            .args(params.args);
        gate_cmd
    } else {
        let mut direct_cmd = Command::new(params.program);
        direct_cmd.args(params.args);
        direct_cmd
    };
    // Place the child in its own process group on Unix so timeout/overflow kills clean up
    // non-detached descendants holding inherited stdio pipes (P1-H).
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.current_dir(params.work_dir)
        .stdin(if use_supervised_gate {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("PYTHONPATH");

    if let Some(seed) = params.seed {
        cmd.env("EXACTORY_LAB_SEED", seed.to_string());
    } else {
        cmd.env_remove("EXACTORY_LAB_SEED");
    }
    if let Some(ref marker) = params.spawn_marker {
        cmd.env("EXACTORY_RUN_ID", marker.run_id);
        cmd.env("EXACTORY_GENERATION_ID", marker.generation_id);
    }

    // Create stdout and stderr log files exclusively BEFORE spawning or releasing the supervised gate (P1-K).
    let open_exclusive_log = |path: &Path| -> CoreResult<File> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(path).map_err(|e| CoreError::format_io(path, e))
    };
    let stdout_file = open_exclusive_log(params.stdout_path)?;
    let stderr_file = open_exclusive_log(params.stderr_path)?;

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|err| {
        CoreError::Validation(format!("failed to spawn '{}': {err}", params.program))
    })?;

    let spawned_pid = child.id().filter(|pid| *pid > 0);
    let spawned_start_time = spawned_pid.and_then(read_process_start_time);
    if let Some(marker) = params.spawn_marker {
        let Some(child_pid) = spawned_pid else {
            drop(child.stdin.take());
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(CoreError::Validation(
                "execution_spawn_failed: spawned child process returned no valid PID".into(),
            ));
        };
        let mut marker_doc = json!({
            "protocol_version": EXECUTION_PROTOCOL_VERSION_V2,
            "run_id": marker.run_id,
            "generation_id": marker.generation_id,
            "status": "spawned",
            "pid": child_pid,
        });
        if let (Some(st), Some(obj)) = (spawned_start_time.as_deref(), marker_doc.as_object_mut()) {
            obj.insert("start_time".into(), Value::String(st.to_string()));
        }
        if let Err(err) = write_canonical_json_file(marker.path, &marker_doc, true) {
            drop(child.stdin.take());
            kill_process_group(child_pid);
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(err);
        }
        if let Some(persist_fn) = marker.on_pid_persisted
            && let Err(err) = persist_fn(child_pid, spawned_start_time.clone())
        {
            drop(child.stdin.take());
            kill_process_group(child_pid);
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(err);
        }
    }
    if use_supervised_gate {
        let mut gate_stdin = child.stdin.take().ok_or_else(|| {
            CoreError::Validation("supervised launch gate stdin pipe unavailable".into())
        })?;
        if let Err(err) = gate_stdin.write_all(b"GO\n").await {
            drop(gate_stdin);
            if let Some(pid) = spawned_pid {
                kill_process_group(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(CoreError::Validation(format!(
                "failed to release supervised launch gate: {err}"
            )));
        }
        let _ = gate_stdin.flush().await;
        let _ = gate_stdin.shutdown().await;
        drop(gate_stdin);
    }

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::Validation("child stdout pipe unavailable".into()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CoreError::Validation("child stderr pipe unavailable".into()))?;

    // Use a stateful watch channel so an early overflow occurring before select! starts
    // can never be lost (P1-H).
    let (overflow_tx, mut overflow_rx) = watch::channel(false);
    let stdout_cancel = Arc::new(Notify::new());
    let stderr_cancel = Arc::new(Notify::new());
    let out_handle = tokio::spawn(pump_capped_stream(
        stdout_pipe,
        stdout_file,
        params.stdout_path.to_path_buf(),
        params.stream_limit_bytes,
        overflow_tx.clone(),
        Arc::clone(&stdout_cancel),
    ));
    let err_handle = tokio::spawn(pump_capped_stream(
        stderr_pipe,
        stderr_file,
        params.stderr_path.to_path_buf(),
        params.stream_limit_bytes,
        overflow_tx,
        Arc::clone(&stderr_cancel),
    ));

    let timeout_dur = validate_positive_timeout(params.timeout_seconds)?;
    let mut timed_out = false;
    let mut stream_exceeded = false;
    let mut exit_code: Option<i32> = None;

    tokio::select! {
        wait_res = child.wait() => {
            let status = wait_res.map_err(|e| CoreError::format_io(params.work_dir, e))?;
            exit_code = status.code();
        }
        () = tokio::time::sleep(timeout_dur) => {
            timed_out = true;
            if let Some(pid) = spawned_pid {
                kill_process_group(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        () = wait_for_stream_overflow(&mut overflow_rx) => {
            stream_exceeded = true;
            if let Some(pid) = spawned_pid {
                kill_process_group(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    let drain_stream = |handle: tokio::task::JoinHandle<StreamPumpOutcome>,
                        cancel: Arc<Notify>,
                        label: &'static str,
                        pgid: Option<u32>| async move {
        let mut handle = handle;
        match tokio::time::timeout(Duration::from_secs(STREAM_DRAIN_GRACE_SECS), &mut handle).await
        {
            Ok(Ok(res)) => Ok(res),
            Ok(Err(e)) => Err(CoreError::Validation(format!("{label} task failed: {e}"))),
            Err(_) => {
                // First terminate any lingering same-pgrp descendants, then cooperatively cancel
                // the pump so it flushes/syncs and returns its exact accumulated capture (P1-H).
                if let Some(pid) = pgid {
                    kill_process_group(pid);
                }
                cancel.notify_one();
                match tokio::time::timeout(
                    Duration::from_secs(STREAM_CANCEL_FLUSH_GRACE_SECS),
                    &mut handle,
                )
                .await
                {
                    Ok(Ok(res)) => Ok(res),
                    Ok(Err(e)) => Err(CoreError::Validation(format!(
                        "{label} task failed during cooperative drain shutdown: {e}"
                    ))),
                    Err(_) => {
                        handle.abort();
                        Err(CoreError::Validation(format!(
                            "{label} stream pump failed to flush within {STREAM_CANCEL_FLUSH_GRACE_SECS}s after cooperative cancellation"
                        )))
                    }
                }
            }
        }
    };
    let (out_res, err_res) = tokio::join!(
        drain_stream(out_handle, stdout_cancel, "stdout", spawned_pid),
        drain_stream(err_handle, stderr_cancel, "stderr", spawned_pid),
    );
    let out_res = out_res?;
    let err_res = err_res?;

    if out_res.overflow || err_res.overflow {
        stream_exceeded = true;
    }
    if let Some(msg) = out_res.io_error.or(err_res.io_error) {
        return Err(CoreError::Validation(msg));
    }
    let drain_incomplete = out_res.capture.drain_incomplete || err_res.capture.drain_incomplete;

    let status = if timed_out {
        "timed_out"
    } else if stream_exceeded || drain_incomplete {
        "partial"
    } else if exit_code == Some(0) {
        "completed"
    } else {
        "failed"
    };

    Ok(CommandOutcome {
        status: status.to_string(),
        exit_code,
        duration_s: started.elapsed().as_secs_f64(),
        spawned_pid,
        spawned_start_time,
        stdout_capture: out_res.capture,
        stderr_capture: err_res.capture,
    })
}

fn extract_metric_from_json_text(raw: &str) -> Option<Value> {
    let val = parse_strict_json(raw.trim(), METRIC_JSON_MAX_DEPTH).ok()?;
    let obj = val.as_object()?;
    let metric = obj.get("metric")?;
    if metric.is_number() {
        Some(metric.clone())
    } else {
        None
    }
}

struct CapturedOutputSeal {
    sealed_files: Vec<Value>,
    captured_bytes: BTreeMap<String, Vec<u8>>,
    missing_outputs: Vec<String>,
}

fn extract_run_metric_from_captured(
    stdout_bytes: &[u8],
    captured_bytes: &BTreeMap<String, Vec<u8>>,
    stem: &str,
    metric_output: Option<&str>,
) -> Option<Value> {
    if let Some(rel) = metric_output {
        let key = format!("work/{rel}");
        let bytes = captured_bytes.get(&key)?;
        let text = std::str::from_utf8(bytes).ok()?;
        return extract_metric_from_json_text(text);
    }

    let stdout_text = String::from_utf8_lossy(stdout_bytes);
    for line in stdout_text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('{')
            && trimmed.ends_with('}')
            && let Some(metric) = extract_metric_from_json_text(trimmed)
        {
            return Some(metric);
        }
    }

    let default_key = format!("work/results/{stem}.json");
    if let Some(bytes) = captured_bytes.get(&default_key)
        && let Ok(text) = std::str::from_utf8(bytes)
        && let Some(metric) = extract_metric_from_json_text(text)
    {
        return Some(metric);
    }

    None
}

fn extract_legacy_v0950_metric(
    run_dir: &Path,
    stdout_bytes: &[u8],
    captured_bytes: &BTreeMap<String, Vec<u8>>,
    stem: &str,
    metric_output: Option<&str>,
) -> CoreResult<Option<Value>> {
    // Reproduce exact 0.95.0 metric precedence:
    // (1) last stdout JSON line with finite numeric `metric`,
    // (2) conventional fallback `work/results/{stem}.json`,
    // (3) explicit `metric_output` (reading confined file if 0.95.0 omitted it from output_seal).
    let stdout_text = String::from_utf8_lossy(stdout_bytes);
    for line in stdout_text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('{')
            && trimmed.ends_with('}')
            && let Some(metric) = extract_metric_from_json_text(trimmed)
        {
            return Ok(Some(metric));
        }
    }

    let default_key = format!("work/results/{stem}.json");
    if let Some(bytes) = captured_bytes.get(&default_key)
        && let Ok(text) = std::str::from_utf8(bytes)
        && let Some(metric) = extract_metric_from_json_text(text)
    {
        return Ok(Some(metric));
    }

    if let Some(rel) = metric_output {
        let key = format!("work/{rel}");
        if let Some(bytes) = captured_bytes.get(&key) {
            if let Ok(text) = std::str::from_utf8(bytes)
                && let Some(metric) = extract_metric_from_json_text(text)
            {
                return Ok(Some(metric));
            }
        } else if let Some(disk_bytes) = read_confined_regular_file(run_dir, &key)?
            && let Ok(text) = std::str::from_utf8(&disk_bytes)
            && let Some(metric) = extract_metric_from_json_text(text)
        {
            return Ok(Some(metric));
        }
    }

    Ok(None)
}

fn verify_pumped_log_file_integrity(
    run_root: &Path,
    rel: &str,
    expected: &StreamCaptureEvidence,
) -> CoreResult<()> {
    let target = run_root.join(rel);
    let link_meta = fs::symlink_metadata(&target).map_err(|e| {
        CoreError::Validation(format!(
            "execution_log_tampered: captured log '{rel}' missing or unreadable: {e}"
        ))
    })?;
    if link_meta.file_type().is_symlink() || !link_meta.file_type().is_file() {
        return Err(CoreError::Validation(format!(
            "execution_log_tampered: captured log '{rel}' is no longer a regular file"
        )));
    }
    let canon_root = fs::canonicalize(run_root).map_err(|e| CoreError::format_io(run_root, e))?;
    let canon_target = fs::canonicalize(&target).map_err(|e| CoreError::format_io(&target, e))?;
    if !canon_target.starts_with(&canon_root) {
        return Err(CoreError::Validation(format!(
            "execution_log_tampered: captured log '{rel}' escapes run root"
        )));
    }
    let opened = open_verified_regular_file(&target).map_err(|e| {
        CoreError::Validation(format!(
            "execution_log_tampered: failed to open captured log '{rel}': {e}"
        ))
    })?;
    let meta = opened
        .metadata()
        .map_err(|e| CoreError::format_io(&target, e))?;
    #[cfg(unix)]
    if let Some((exp_dev, exp_ino)) = expected.file_identity
        && (meta.dev(), meta.ino()) != (exp_dev, exp_ino)
    {
        return Err(CoreError::Validation(format!(
            "execution_log_tampered: captured log '{rel}' was replaced on disk after execution"
        )));
    }
    if meta.len() != expected.bytes_written {
        return Err(CoreError::Validation(format!(
            "execution_log_tampered: captured log '{rel}' size {} disagrees with pump-captured size {}",
            meta.len(),
            expected.bytes_written
        )));
    }
    drop(opened);
    let disk_bytes = read_regular_file_capped(&target, expected.bytes_written).map_err(|e| {
        CoreError::Validation(format!(
            "execution_log_tampered: captured log '{rel}' exceeded pump-captured cap ({e})"
        ))
    })?;
    let disk_sha = compute_sha256_hex(&disk_bytes);
    if disk_sha != expected.sha256 || disk_bytes != expected.bytes {
        return Err(CoreError::Validation(format!(
            "execution_log_tampered: captured log '{rel}' digest '{disk_sha}' disagrees with pump-captured digest '{}'",
            expected.sha256
        )));
    }
    Ok(())
}

struct ColabExpectedInventory {
    all_paths: BTreeSet<String>,
    required_paths: BTreeSet<String>,
}

fn build_colab_expected_inventory_from_parts(
    stem: &str,
    declared_outputs: &[String],
    output_specs: &[DeclaredOutputSpec],
    metric_output: Option<&str>,
) -> CoreResult<ColabExpectedInventory> {
    let optional_paths: BTreeSet<String> = output_specs
        .iter()
        .filter(|spec| spec.optional)
        .filter_map(|spec| {
            if spec.path == "stdout" || spec.path == "stderr" {
                Some(spec.path.clone())
            } else {
                normalize_safe_rel_path("declared_output", &spec.path, false)
                    .ok()
                    .map(|norm| format!("work/{norm}"))
            }
        })
        .collect();
    let mut all_paths = BTreeSet::new();
    let mut required_paths = BTreeSet::new();
    // stdout and stderr are ALWAYS sealed unconditionally (never permitted in missing_outputs).
    all_paths.insert("stdout".to_string());
    all_paths.insert("stderr".to_string());
    all_paths.insert(format!("work/results/{stem}.json"));
    for item in declared_outputs {
        if item == "stdout" || item == "stderr" {
            all_paths.insert(item.clone());
        } else {
            let norm = normalize_safe_rel_path("declared_output", item, false)?;
            let rel = format!("work/{norm}");
            all_paths.insert(rel.clone());
            if !optional_paths.contains(&rel) {
                required_paths.insert(rel);
            }
        }
    }
    if let Some(metric_rel) = metric_output {
        validate_not_reserved_staging_dir("metric_output", metric_rel)?;
        let norm = normalize_safe_rel_path("metric_output", metric_rel, false)?;
        let rel = format!("work/{norm}");
        all_paths.insert(rel.clone());
        required_paths.insert(rel);
    }
    Ok(ColabExpectedInventory {
        all_paths,
        required_paths,
    })
}

fn parse_colab_config_expected_inventory(config: &Value) -> CoreResult<ColabExpectedInventory> {
    let script_raw = config
        .get("script")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Validation("colab config missing script".into()))?;
    let script_rel = normalize_safe_rel_path("config.script", script_raw, false)?;
    let stem = Path::new(&script_rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("run")
        .to_string();
    let raw_declared_outputs: Option<Vec<String>> = match config.get("declared_outputs") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => Some(
            arr.iter()
                .map(|v| {
                    v.as_str().map(str::to_string).ok_or_else(|| {
                        CoreError::Validation(
                            "colab config declared_outputs entries must be strings".into(),
                        )
                    })
                })
                .collect::<CoreResult<Vec<String>>>()?,
        ),
        Some(_) => {
            return Err(CoreError::Validation(
                "colab config declared_outputs must be an array".into(),
            ));
        }
    };
    let raw_outputs: Option<Vec<RunOutputEntry>> = match config.get("outputs") {
        None | Some(Value::Null) => None,
        Some(val) => Some(
            serde_json::from_value(val.clone())
                .map_err(|e| CoreError::Validation(format!("colab config outputs invalid: {e}")))?,
        ),
    };
    let (declared_outputs, output_specs) =
        normalize_run_outputs(raw_declared_outputs.as_deref(), raw_outputs.as_deref())?;
    let metric_output = match config.get("metric_output").filter(|v| !v.is_null()) {
        Some(val) => {
            let raw = val.as_str().ok_or_else(|| {
                CoreError::Validation("colab config metric_output must be a string".into())
            })?;
            Some(normalize_safe_rel_path("config.metric_output", raw, false)?)
        }
        None => None,
    };
    build_colab_expected_inventory_from_parts(
        &stem,
        &declared_outputs,
        &output_specs,
        metric_output.as_deref(),
    )
}

fn derive_colab_terminal_status(outcome_status: &str, missing_outputs: &[String]) -> &'static str {
    match outcome_status {
        "timed_out" => "timed_out",
        "partial" => "partial",
        "completed" if missing_outputs.is_empty() => "completed",
        _ => "failed",
    }
}

fn validate_colab_terminal_status(
    term_status: &str,
    term_exit_code: Option<i64>,
    missing_output_paths: &[String],
    stream_drain_incomplete: bool,
) -> bool {
    match term_status {
        "completed" => {
            !stream_drain_incomplete && term_exit_code == Some(0) && missing_output_paths.is_empty()
        }
        "failed" => {
            !stream_drain_incomplete
                && (matches!(term_exit_code, Some(c) if c != 0)
                    || term_exit_code.is_none()
                    || (term_exit_code == Some(0) && !missing_output_paths.is_empty()))
        }
        "timed_out" => term_exit_code.is_none() || matches!(term_exit_code, Some(c) if c != 0),
        "partial" => true,
        _ => false,
    }
}

fn capture_and_seal_outputs(
    run_root: &Path,
    stem: &str,
    declared_outputs: &[String],
    output_specs: &[DeclaredOutputSpec],
    metric_output: Option<&str>,
    pumped_streams: Option<(&StreamCaptureEvidence, &StreamCaptureEvidence)>,
) -> CoreResult<CapturedOutputSeal> {
    let inventory = build_colab_expected_inventory_from_parts(
        stem,
        declared_outputs,
        output_specs,
        metric_output,
    )?;
    let rel_paths = inventory.all_paths;
    let required_paths = inventory.required_paths;

    let mut sealed_files = Vec::new();
    let mut captured_bytes = BTreeMap::new();
    let mut missing_outputs = Vec::new();
    for rel in rel_paths {
        if let Some((out_cap, err_cap)) = pumped_streams {
            if rel == "stdout" {
                verify_pumped_log_file_integrity(run_root, "stdout", out_cap)?;
                sealed_files.push(json!({
                    "path": "stdout",
                    "sha256": out_cap.sha256,
                    "size": out_cap.bytes_written,
                }));
                captured_bytes.insert(rel, out_cap.bytes.clone());
                continue;
            }
            if rel == "stderr" {
                verify_pumped_log_file_integrity(run_root, "stderr", err_cap)?;
                sealed_files.push(json!({
                    "path": "stderr",
                    "sha256": err_cap.sha256,
                    "size": err_cap.bytes_written,
                }));
                captured_bytes.insert(rel, err_cap.bytes.clone());
                continue;
            }
        }
        match read_confined_regular_file(run_root, &rel)? {
            Some(bytes) => {
                sealed_files.push(json!({
                    "path": rel,
                    "sha256": compute_sha256_hex(&bytes),
                    "size": bytes.len() as u64,
                }));
                captured_bytes.insert(rel, bytes);
            }
            None => {
                if required_paths.contains(&rel) {
                    missing_outputs.push(rel);
                }
            }
        }
    }
    Ok(CapturedOutputSeal {
        sealed_files,
        captured_bytes,
        missing_outputs,
    })
}

fn validate_plan_matches_admission(
    plan_id: &str,
    plan: &Value,
    cycle_id: &str,
    admission_id: &str,
) -> CoreResult<()> {
    let plan_obj = plan.as_object().ok_or_else(|| {
        CoreError::Validation(format!(
            "cycle_plan_invalid: cycle_plan '{plan_id}' must be a JSON object"
        ))
    })?;
    let mut cycle_bound = false;
    if let Some(cycle_val) = plan_obj.get("cycle_id").filter(|v| !v.is_null()) {
        let plan_cycle = cycle_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "cycle_plan_invalid: cycle_plan '{plan_id}' cycle_id must be a non-empty string"
                ))
            })?;
        if plan_cycle != cycle_id {
            return Err(CoreError::Validation(format!(
                "cycle_plan_mismatch: cycle_plan '{plan_id}' belongs to cycle '{plan_cycle}', not '{cycle_id}'"
            )));
        }
        cycle_bound = true;
    }
    let mut admission_explicitly_checked = false;
    if let Some(adm_val) = plan_obj.get("admissions").filter(|v| !v.is_null()) {
        let adm_arr = adm_val.as_array().ok_or_else(|| {
            CoreError::Validation(format!(
                "cycle_plan_invalid: cycle_plan '{plan_id}' admissions must be an array of strings"
            ))
        })?;
        let mut admitted_ids: Vec<&str> = Vec::with_capacity(adm_arr.len());
        for entry in adm_arr {
            let aid = entry
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "cycle_plan_invalid: cycle_plan '{plan_id}' admissions entries must be non-empty strings"
                    ))
                })?;
            admitted_ids.push(aid);
        }
        if !admitted_ids.contains(&admission_id) {
            return Err(CoreError::Validation(format!(
                "cycle_plan_admission_excluded: cycle_plan '{plan_id}' does not admit '{admission_id}'"
            )));
        }
        admission_explicitly_checked = true;
    }
    if !cycle_bound && plan_id != cycle_id && !admission_explicitly_checked {
        return Err(CoreError::Validation(format!(
            "cycle_plan_mismatch: cycle_plan '{plan_id}' declares neither cycle_id '{cycle_id}' nor admission '{admission_id}'"
        )));
    }
    Ok(())
}

fn validate_typed_admission_command_shape(cmd: &Value) -> CoreResult<()> {
    let argv_opt = if let Some(cmd_obj) = cmd.as_object() {
        if let Some(prog_val) = cmd_obj.get("program").filter(|v| !v.is_null()) {
            let prog_obj = prog_val.as_object().ok_or_else(|| {
                CoreError::Validation(
                    "execution_admission_invalid: execution_admission command.program must be a JSON object".into(),
                )
            })?;
            if let Some(sha_val) = prog_obj.get("sha256").filter(|v| !v.is_null()) {
                let sha = sha_val
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "execution_admission_invalid: execution_admission command.program.sha256 must be a non-empty string".into(),
                        )
                    })?;
                crate::store::validate_sha256_hex(sha)?;
            }
        }
        if let Some(seed_val) = cmd_obj.get("seed").filter(|v| !v.is_null())
            && seed_val.as_i64().is_none()
        {
            return Err(CoreError::Validation(
                "execution_admission_invalid: execution_admission command.seed must be an integer"
                    .into(),
            ));
        }
        match cmd_obj.get("argv").filter(|v| !v.is_null()) {
            Some(argv_val) => Some(argv_val.as_array().ok_or_else(|| {
                CoreError::Validation(
                    "execution_admission_invalid: execution_admission command.argv must be an array of strings".into(),
                )
            })?),
            None => None,
        }
    } else if let Some(cmd_arr) = cmd.as_array() {
        Some(cmd_arr)
    } else {
        return Err(CoreError::Validation(
            "execution_admission_invalid: execution_admission command must be a JSON object or argv array".into(),
        ));
    };
    if let Some(argv) = argv_opt {
        if argv.len() < 2 {
            return Err(CoreError::Validation(
                "command_argv_invalid: execution_admission command.argv must include non-empty interpreter and script".into(),
            ));
        }
        for (idx, item) in argv.iter().enumerate() {
            let s = item.as_str().ok_or_else(|| {
                CoreError::Validation(format!(
                    "execution_admission_invalid: execution_admission command.argv[{idx}] must be a string"
                ))
            })?;
            if idx < 2 && s.trim().is_empty() {
                return Err(CoreError::Validation(format!(
                    "command_argv_invalid: execution_admission command.argv[{idx}] must be a non-empty string"
                )));
            }
        }
    }
    if let Some(cmd_obj) = cmd.as_object()
        && let Some(inputs_val) = cmd_obj.get("inputs").filter(|v| !v.is_null())
    {
        validate_admitted_inputs_shape(inputs_val)?;
    }
    Ok(())
}

enum ParsedAdmittedInput {
    WorkspacePath {
        norm_path: String,
        expected_sha256: Option<String>,
    },
    DigestOnly {
        expected_sha256: String,
    },
}

fn parse_admitted_input_entry(idx: usize, item: &Value) -> CoreResult<ParsedAdmittedInput> {
    if let Some(s) = item.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Validation(format!(
                "execution_admission_invalid: inputs[{idx}] must be a non-empty string"
            )));
        }
        let norm_path = normalize_safe_rel_path("input", trimmed, false)?;
        if is_sealed_source_rel_path(&norm_path) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing sealed probe artifact '{norm_path}' in execution_admission inputs[{idx}]"
            )));
        }
        if norm_path.starts_with("research/sources/") {
            return Err(CoreError::Validation(format!(
                "execution_admission_invalid: CAS input inputs[{idx}] under 'research/sources/' requires an object with a valid 64-hex 'sha256'"
            )));
        }
        Ok(ParsedAdmittedInput::WorkspacePath {
            norm_path,
            expected_sha256: None,
        })
    } else if let Some(obj) = item.as_object() {
        let norm_path = match obj.get("path") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => {
                Some(normalize_safe_rel_path("input", s.trim(), false)?)
            }
            Some(_) => {
                return Err(CoreError::Validation(format!(
                    "execution_admission_invalid: inputs[{idx}].path must be a non-empty string"
                )));
            }
        };
        if let Some(ref sealed_path) = norm_path
            && is_sealed_source_rel_path(sealed_path)
        {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing sealed probe artifact '{sealed_path}' in execution_admission inputs[{idx}]"
            )));
        }
        let expected_sha256 = if let Some(sha_val) = obj.get("sha256").filter(|v| !v.is_null()) {
            let sha = sha_val
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "execution_admission_invalid: inputs[{idx}].sha256 must be a valid SHA-256 hex string"
                    ))
                })?;
            crate::store::validate_sha256_hex(sha)?;
            Some(sha.to_string())
        } else {
            None
        };
        let is_cas_ref = norm_path
            .as_deref()
            .is_some_and(|p| p.starts_with("research/sources/"));
        if is_cas_ref {
            let Some(sha) = expected_sha256 else {
                return Err(CoreError::Validation(format!(
                    "execution_admission_invalid: CAS input inputs[{idx}] under 'research/sources/' requires a valid 64-hex 'sha256'"
                )));
            };
            return Ok(ParsedAdmittedInput::DigestOnly {
                expected_sha256: sha,
            });
        }
        match (norm_path, expected_sha256) {
            (Some(norm_path), expected_sha256) => Ok(ParsedAdmittedInput::WorkspacePath {
                norm_path,
                expected_sha256,
            }),
            (None, Some(expected_sha256)) => {
                Ok(ParsedAdmittedInput::DigestOnly { expected_sha256 })
            }
            (None, None) => Err(CoreError::Validation(format!(
                "execution_admission_invalid: inputs[{idx}] must specify 'path' or 'sha256'"
            ))),
        }
    } else {
        Err(CoreError::Validation(format!(
            "execution_admission_invalid: inputs[{idx}] must be a string or object"
        )))
    }
}

fn validate_admitted_inputs_shape(inputs_val: &Value) -> CoreResult<()> {
    let arr = inputs_val.as_array().ok_or_else(|| {
        CoreError::Validation(
            "execution_admission_invalid: execution_admission inputs must be an array".into(),
        )
    })?;
    for (idx, item) in arr.iter().enumerate() {
        let _ = parse_admitted_input_entry(idx, item)?;
    }
    Ok(())
}

fn plan_admits_admission_id(plan_val: &Value, admission_id: &str) -> bool {
    plan_val
        .get("admissions")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .any(|aid| aid == admission_id)
        })
}

pub(crate) fn cycle_plan_owns_cycle(
    plan_id: &str,
    plan_val: &Value,
    cycle_id: &str,
    admissions: &BTreeMap<String, Value>,
) -> bool {
    // P1-2: An explicit contradictory or malformed cycle_id on the plan ALWAYS disqualifies
    // ownership, regardless of plan key or admission references.
    if let Some(cycle_val) = plan_val.get("cycle_id").filter(|v| !v.is_null()) {
        return cycle_val.as_str().map(str::trim).filter(|s| !s.is_empty()) == Some(cycle_id);
    }
    if plan_id == cycle_id {
        return true;
    }
    if let Some(adm_arr) = plan_val.get("admissions").and_then(Value::as_array) {
        for entry in adm_arr {
            if let Some(adm_id) = entry.as_str().map(str::trim).filter(|s| !s.is_empty())
                && admissions
                    .get(adm_id)
                    .and_then(|adm| adm.get("cycle_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    == Some(cycle_id)
            {
                return true;
            }
        }
    }
    admissions.values().any(|adm| {
        adm.get("cycle_id").and_then(Value::as_str).map(str::trim) == Some(cycle_id)
            && adm.get("plan_id").and_then(Value::as_str).map(str::trim) == Some(plan_id)
    })
}

/// Resolves the single authoritative governing `cycle_plan` for a cited execution (P1-2),
/// reusing the same admission/plan validation contract as execution launch.
pub(crate) fn resolve_governing_cycle_plan_for_execution(
    plans: &BTreeMap<String, Value>,
    admissions: &BTreeMap<String, Value>,
    cycle_id: &str,
    exec_rec: &Value,
) -> CoreResult<Option<(String, Value)>> {
    if let Some(admission_id) = exec_rec
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let admission = admissions.get(admission_id).ok_or_else(|| {
            CoreError::Validation(format!(
                "execution_admission_missing: execution references unknown admission '{admission_id}'"
            ))
        })?;
        let adm_cycle = admission
            .get("cycle_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !adm_cycle.is_empty() && adm_cycle != cycle_id {
            return Err(CoreError::Validation(format!(
                "execution_cycle_mismatch: admission '{admission_id}' belongs to cycle '{adm_cycle}', not '{cycle_id}'"
            )));
        }
        let resolved = resolve_committed_cycle_plan(plans, admission, cycle_id, admission_id)?;
        if let (Some((_, plan_val)), Some(digest_val)) = (
            resolved.as_ref(),
            admission.get("plan_digest").filter(|v| !v.is_null()),
        ) {
            let adm_plan_digest = digest_val
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "execution_admission_invalid: execution_admission '{admission_id}' plan_digest must be a non-empty string"
                    ))
                })?;
            let canonical_plan_digest = compute_canonical_digest(plan_val)?;
            if canonical_plan_digest != adm_plan_digest {
                return Err(CoreError::Validation(format!(
                    "plan_digest_mismatch: execution_admission '{admission_id}' plan_digest '{adm_plan_digest}' does not match committed cycle_plan canonical digest '{canonical_plan_digest}'"
                )));
            }
        }
        return Ok(resolved);
    }

    // Imported execution without an admission_id: resolve a unique non-contradictory cycle plan.
    // Also fail closed if a plan whose key equals cycle_id carries a contradictory explicit cycle_id.
    if let Some(keyed_plan) = plans.get(cycle_id)
        && let Some(cycle_val) = keyed_plan.get("cycle_id").filter(|v| !v.is_null())
        && cycle_val.as_str().map(str::trim).filter(|s| !s.is_empty()) != Some(cycle_id)
    {
        return Err(CoreError::Validation(format!(
            "cycle_plan_mismatch: cycle_plan '{cycle_id}' carries a contradictory explicit cycle_id"
        )));
    }
    let mut matching: Vec<(String, Value)> = Vec::new();
    for (pid, pval) in plans {
        if cycle_plan_owns_cycle(pid, pval, cycle_id, admissions) {
            matching.push((pid.clone(), pval.clone()));
        }
    }
    match matching.len() {
        0 => Ok(None),
        1 => Ok(matching.into_iter().next()),
        _ => Err(CoreError::Validation(format!(
            "cycle_plan_ambiguous: multiple cycle_plan records match cycle '{cycle_id}' for imported execution without admission_id"
        ))),
    }
}

fn resolve_committed_cycle_plan(
    plans: &BTreeMap<String, Value>,
    admission: &Value,
    cycle_id: &str,
    admission_id: &str,
) -> CoreResult<Option<(String, Value)>> {
    if let Some(plan_id_val) = admission.get("plan_id").filter(|v| !v.is_null()) {
        let plan_id = plan_id_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "execution_admission_invalid: execution_admission '{admission_id}' plan_id must be a non-empty string"
                ))
            })?;
        let plan = plans.get(plan_id).ok_or_else(|| {
            CoreError::Validation(format!(
                "cycle_plan_missing: execution_admission '{admission_id}' references unknown cycle_plan '{plan_id}'"
            ))
        })?;
        validate_plan_matches_admission(plan_id, plan, cycle_id, admission_id)?;
        return Ok(Some((plan_id.to_string(), plan.clone())));
    }
    let mut matches: Vec<(String, Value)> = Vec::new();
    for (key, val) in plans {
        // Explicit contradictory or malformed cycle_id on a plan disqualifies it even if key == cycle_id
        // or admissions lists admission_id, and fails closed when the plan directly claims this key/admission (P1-2).
        if let Some(cycle_val) = val.get("cycle_id").filter(|v| !v.is_null()) {
            let explicit_cycle = cycle_val.as_str().map(str::trim).filter(|s| !s.is_empty());
            if explicit_cycle == Some(cycle_id) {
                matches.push((key.clone(), val.clone()));
            } else if key == cycle_id || plan_admits_admission_id(val, admission_id) {
                return Err(CoreError::Validation(format!(
                    "cycle_plan_mismatch: cycle_plan '{key}' carries contradictory explicit cycle_id for cycle '{cycle_id}' / admission '{admission_id}'"
                )));
            }
            continue;
        }
        let matches_id = key == cycle_id;
        let matches_membership = plan_admits_admission_id(val, admission_id);
        if matches_id || matches_membership {
            matches.push((key.clone(), val.clone()));
        }
    }
    if matches.len() > 1 {
        let mut narrowed: Vec<(String, Value)> = Vec::new();
        for (pid, val) in &matches {
            if let Some(adm_val) = val.get("admissions").filter(|v| !v.is_null()) {
                let adm_arr = adm_val.as_array().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "cycle_plan_invalid: cycle_plan '{pid}' admissions must be an array of strings"
                    ))
                })?;
                let mut contains = false;
                for entry in adm_arr {
                    let aid = entry
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            CoreError::Validation(format!(
                                "cycle_plan_invalid: cycle_plan '{pid}' admissions entries must be non-empty strings"
                            ))
                        })?;
                    if aid == admission_id {
                        contains = true;
                    }
                }
                if contains {
                    narrowed.push((pid.clone(), val.clone()));
                }
            }
        }
        if narrowed.len() == 1 {
            let (pid, val) = narrowed.into_iter().next().ok_or_else(|| {
                CoreError::Validation("cycle_plan_missing: unexpected empty narrowed plan".into())
            })?;
            validate_plan_matches_admission(&pid, &val, cycle_id, admission_id)?;
            return Ok(Some((pid, val)));
        }
        return Err(CoreError::Validation(format!(
            "cycle_plan_ambiguous: multiple cycle_plan records match cycle_id '{cycle_id}' for admission '{admission_id}'; specify explicit 'plan_id'"
        )));
    }
    if let Some((pid, val)) = matches.into_iter().next() {
        validate_plan_matches_admission(&pid, &val, cycle_id, admission_id)?;
        return Ok(Some((pid, val)));
    }
    if let Some(digest_val) = admission.get("plan_digest").filter(|v| !v.is_null()) {
        let digest_str = digest_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "execution_admission_invalid: execution_admission '{admission_id}' plan_digest must be a non-empty string"
                ))
            })?;
        let _ = digest_str;
        return Err(CoreError::Validation(format!(
            "cycle_plan_missing: execution_admission '{admission_id}' specifies 'plan_digest' for cycle '{cycle_id}' but no committed cycle_plan matches"
        )));
    }
    Ok(None)
}

fn executables_strictly_match(admitted_prog: &str, bound_interpreter: &str) -> bool {
    let a = admitted_prog.trim();
    let b = bound_interpreter.trim();
    if a == b {
        return true;
    }
    let a_has_sep = a.contains('/') || a.contains('\\');
    let b_has_sep = b.contains('/') || b.contains('\\');
    if a_has_sep && b_has_sep {
        return fs::canonicalize(a)
            .ok()
            .zip(fs::canonicalize(b).ok())
            .is_some_and(|(ca, cb)| ca == cb);
    }
    if !a_has_sep && !b_has_sep {
        return false;
    }
    // One is bare and one is a path: only match when the bare name resolves on PATH to the exact same canonical file.
    let (bare, path_str) = if a_has_sep { (b, a) } else { (a, b) };
    let Ok(target_canon) = fs::canonicalize(path_str) else {
        return false;
    };
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bare);
        if let Ok(cand_canon) = fs::canonicalize(&candidate) {
            return cand_canon == target_canon;
        }
    }
    false
}

struct BindingVerificationContext<'a> {
    workspace: &'a Path,
    admission_id: &'a str,
    cycle_id: &'a str,
    script_rel: &'a str,
    backend: &'a str,
    program_sha256: &'a str,
    seed: Option<i64>,
    interpreter: Option<&'a str>,
    extra_args: Option<&'a [String]>,
    bound_input_digests: Option<&'a BTreeMap<String, String>>,
}

struct VerifiedAdmissionCommand {
    resolved_plan_id: Option<String>,
    resolved_interpreter: Option<String>,
    resolved_args: Vec<String>,
}

fn verify_binding_against_admission(
    ctx: &BindingVerificationContext<'_>,
    existing_admission: &Value,
    cycle_plans: &BTreeMap<String, Value>,
) -> CoreResult<VerifiedAdmissionCommand> {
    let resolved_plan = resolve_committed_cycle_plan(
        cycle_plans,
        existing_admission,
        ctx.cycle_id,
        ctx.admission_id,
    )?;
    let resolved_plan_id = resolved_plan.as_ref().map(|(pid, _)| pid.clone());
    if let Some((_, ref plan_val)) = resolved_plan
        && let Some(digest_val) = existing_admission
            .get("plan_digest")
            .filter(|v| !v.is_null())
    {
        let adm_plan_digest = digest_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "execution_admission_invalid: execution_admission plan_digest must be a non-empty string".into(),
                )
            })?;
        let canonical_plan_digest = compute_canonical_digest(plan_val)?;
        if canonical_plan_digest != adm_plan_digest {
            return Err(CoreError::Validation(format!(
                "plan_digest_mismatch: execution_admission plan_digest '{adm_plan_digest}' does not match committed cycle_plan canonical digest '{canonical_plan_digest}'"
            )));
        }
    }
    let mut resolved_interpreter = ctx
        .interpreter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut resolved_args = ctx.extra_args.map(<[String]>::to_vec).unwrap_or_default();

    let cmd_opt = existing_admission.get("command").filter(|v| !v.is_null());
    let cmd_obj_opt = cmd_opt.and_then(Value::as_object);

    // Canonicalize duplicate seed / inputs constraints across command.* and top-level fields and reject disagreement (P0-D).
    let resolved_seed_val: Option<&Value> = match (
        cmd_obj_opt.and_then(|o| o.get("seed")),
        existing_admission.get("seed"),
    ) {
        (Some(cs), Some(ts)) => {
            if cs != ts {
                return Err(CoreError::Validation(
                    "execution_admission_invalid: execution_admission command.seed disagrees with top-level seed"
                        .into(),
                ));
            }
            Some(cs)
        }
        (Some(cs), None) => Some(cs),
        (None, Some(ts)) => Some(ts),
        (None, None) => None,
    };
    if let Some(seed_val) = resolved_seed_val {
        if seed_val.is_null() {
            if ctx.seed.is_some() {
                return Err(CoreError::Validation(format!(
                    "seed_mismatch: bind-run seed {:?} violates explicit null execution_admission seed",
                    ctx.seed
                )));
            }
        } else {
            let expected_seed = seed_val.as_i64().ok_or_else(|| {
                CoreError::Validation(
                    "execution_admission_invalid: execution_admission seed must be an integer or null"
                        .into(),
                )
            })?;
            if ctx.seed != Some(expected_seed) {
                return Err(CoreError::Validation(format!(
                    "seed_mismatch: bind-run seed {:?} does not match execution_admission seed {expected_seed}",
                    ctx.seed
                )));
            }
        }
    }

    let admitted_inputs_val: Option<&Value> = match (
        cmd_obj_opt.and_then(|o| o.get("inputs")),
        existing_admission.get("inputs"),
    ) {
        (Some(ci), Some(ti)) => {
            if compute_canonical_digest(ci)? != compute_canonical_digest(ti)? {
                return Err(CoreError::Validation(
                    "execution_admission_invalid: execution_admission command.inputs disagrees with top-level inputs"
                        .into(),
                ));
            }
            (!ci.is_null()).then_some(ci)
        }
        (Some(ci), None) => (!ci.is_null()).then_some(ci),
        (None, Some(ti)) => (!ti.is_null()).then_some(ti),
        (None, None) => None,
    };
    if let (Some(adm_inputs_val), Some(bound_digests)) =
        (admitted_inputs_val, ctx.bound_input_digests)
    {
        validate_admitted_inputs_shape(adm_inputs_val)?;
        let adm_arr = adm_inputs_val.as_array().ok_or_else(|| {
            CoreError::Validation(
                "execution_admission_invalid: admitted inputs must be an array".into(),
            )
        })?;
        if bound_digests.len() != adm_arr.len() {
            return Err(CoreError::Validation(format!(
                "input_mismatch: bind-run supplies {} input(s), but execution_admission admits {}",
                bound_digests.len(),
                adm_arr.len()
            )));
        }
        let mut remaining: BTreeMap<String, String> = bound_digests.clone();
        // Match path-constrained inputs FIRST, then digest-only / CAS inputs through one unified parser (P0-D, P2-1).
        let mut digest_only_requirements: Vec<String> = Vec::new();
        for (idx, item) in adm_arr.iter().enumerate() {
            match parse_admitted_input_entry(idx, item)? {
                ParsedAdmittedInput::WorkspacePath {
                    norm_path,
                    expected_sha256,
                } => {
                    let Some(actual_sha) = remaining.remove(&norm_path) else {
                        return Err(CoreError::Validation(format!(
                            "input_mismatch: admitted input '{norm_path}' is missing from bind-run inputs"
                        )));
                    };
                    if let Some(exp_sha) = expected_sha256
                        && actual_sha != exp_sha
                    {
                        return Err(CoreError::Validation(format!(
                            "input_digest_mismatch: bind-run input '{norm_path}' SHA-256 '{actual_sha}' does not match admitted '{exp_sha}'"
                        )));
                    }
                }
                ParsedAdmittedInput::DigestOnly { expected_sha256 } => {
                    digest_only_requirements.push(expected_sha256);
                }
            }
        }
        for exp_sha in digest_only_requirements {
            let matched_key = remaining
                .iter()
                .find(|(_, sha)| sha.as_str() == exp_sha.as_str())
                .map(|(k, _)| k.clone());
            let Some(k) = matched_key else {
                return Err(CoreError::Validation(format!(
                    "input_digest_mismatch: no bound input matches admitted artifact SHA-256 '{exp_sha}'"
                )));
            };
            remaining.remove(&k);
        }
        if !remaining.is_empty() {
            return Err(CoreError::Validation(format!(
                "input_mismatch: unmatched bound input(s) remain after matching admitted inputs: {:?}",
                remaining.keys().collect::<Vec<_>>()
            )));
        }
    }

    // Enforce top-level admitted script and backend constraints even when command.argv is omitted (P2-2).
    if let Some(raw_script_val) = existing_admission.get("script").filter(|v| !v.is_null()) {
        let raw_script = raw_script_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "execution_admission_invalid: execution_admission script must be a non-empty string"
                        .into(),
                )
            })?;
        let admitted_script_rel = normalize_experiment_script_rel(ctx.workspace, raw_script)
            .map_err(|_| {
                CoreError::Validation(format!(
                    "script_mismatch: execution_admission script '{raw_script}' is not a valid experiment script path matching '{}'",
                    ctx.script_rel
                ))
            })?;
        if admitted_script_rel != ctx.script_rel {
            return Err(CoreError::Validation(format!(
                "script_mismatch: bind-run script '{}' does not match execution_admission script '{raw_script}' ('{admitted_script_rel}')",
                ctx.script_rel
            )));
        }
    }
    if let Some(raw_backend_val) = existing_admission.get("backend").filter(|v| !v.is_null()) {
        let raw_backend = raw_backend_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(
                    "execution_admission_invalid: execution_admission backend must be a non-empty string"
                        .into(),
                )
            })?;
        let admitted_backend = validate_execution_backend(raw_backend)?;
        if admitted_backend != ctx.backend {
            return Err(CoreError::Validation(format!(
                "backend_mismatch: bind-run backend '{}' does not match execution_admission backend '{admitted_backend}'",
                ctx.backend
            )));
        }
    }

    let Some(cmd) = cmd_opt else {
        return Ok(VerifiedAdmissionCommand {
            resolved_plan_id,
            resolved_interpreter,
            resolved_args,
        });
    };
    let argv_opt: Option<&Vec<Value>> = if let Some(cmd_obj) = cmd.as_object() {
        if let Some(prog_val) = cmd_obj.get("program").filter(|v| !v.is_null()) {
            let prog_obj = prog_val.as_object().ok_or_else(|| {
                CoreError::Validation(
                    "execution_admission_invalid: execution_admission command.program must be a JSON object".into(),
                )
            })?;
            if let Some(sha_val) = prog_obj.get("sha256").filter(|v| !v.is_null()) {
                let expected_prog_sha = sha_val
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "execution_admission_invalid: execution_admission command.program.sha256 must be a non-empty string".into(),
                        )
                    })?;
                crate::store::validate_sha256_hex(expected_prog_sha)?;
                if expected_prog_sha != ctx.program_sha256 {
                    return Err(CoreError::Validation(format!(
                        "program_digest_mismatch: experiment script '{}' SHA-256 '{}' does not match execution_admission command.program.sha256 '{expected_prog_sha}'",
                        ctx.script_rel, ctx.program_sha256
                    )));
                }
            }
        }
        match cmd_obj.get("argv").filter(|v| !v.is_null()) {
            Some(argv_val) => Some(argv_val.as_array().ok_or_else(|| {
                CoreError::Validation(
                    "execution_admission_invalid: execution_admission command.argv must be an array of strings".into(),
                )
            })?),
            None => None,
        }
    } else if let Some(cmd_arr) = cmd.as_array() {
        Some(cmd_arr)
    } else {
        return Err(CoreError::Validation(
            "execution_admission_invalid: execution_admission command must be a JSON object or argv array".into(),
        ));
    };

    if let Some(argv) = argv_opt {
        if argv.len() < 2 {
            return Err(CoreError::Validation(
                "command_argv_invalid: execution_admission command argv must include interpreter and script".into(),
            ));
        }
        let argv_raw: Vec<&str> = argv
            .iter()
            .map(|v| {
                v.as_str().ok_or_else(|| {
                    CoreError::Validation(
                        "command_argv_invalid: execution_admission command argv entries must be strings".into(),
                    )
                })
            })
            .collect::<CoreResult<Vec<&str>>>()?;

        let admitted_prog = argv_raw[0].trim();
        let admitted_script_raw = argv_raw[1].trim();
        if admitted_prog.is_empty() || admitted_script_raw.is_empty() {
            return Err(CoreError::Validation(
                "command_argv_invalid: execution_admission command argv interpreter and script must be non-empty strings".into(),
            ));
        }
        if let Some(ref bound_interp) = resolved_interpreter {
            if !executables_strictly_match(admitted_prog, bound_interp) {
                return Err(CoreError::Validation(format!(
                    "interpreter_mismatch: bind-run interpreter '{bound_interp}' does not match execution_admission command.argv[0] '{admitted_prog}'"
                )));
            }
        } else {
            resolved_interpreter = Some(admitted_prog.to_string());
        }

        let admitted_script_rel = normalize_experiment_script_rel(ctx.workspace, admitted_script_raw)
            .map_err(|_| {
                CoreError::Validation(format!(
                    "script_mismatch: execution_admission command.argv[1] '{}' is not a valid experiment script path matching '{}'",
                    admitted_script_raw, ctx.script_rel
                ))
            })?;
        if admitted_script_rel != ctx.script_rel {
            return Err(CoreError::Validation(format!(
                "script_mismatch: bind-run script '{}' does not match execution_admission command.argv[1] '{}' ('{admitted_script_rel}')",
                ctx.script_rel, admitted_script_raw
            )));
        }

        // Preserve exact raw bytes of admitted extra arguments without trimming (P1-J).
        let admitted_extra: Vec<String> = argv_raw[2..].iter().map(|s| (*s).to_string()).collect();
        if let Some(bound_args) = ctx.extra_args {
            if bound_args != admitted_extra.as_slice() {
                return Err(CoreError::Validation(format!(
                    "command_args_mismatch: bind-run args {bound_args:?} do not match execution_admission command.argv[2..] {admitted_extra:?}"
                )));
            }
        } else {
            resolved_args = admitted_extra;
        }
    }

    Ok(VerifiedAdmissionCommand {
        resolved_plan_id,
        resolved_interpreter,
        resolved_args,
    })
}

pub fn record_cycle_plan(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = payload
        .as_object()
        .ok_or_else(|| CoreError::Validation("cycle_plan payload must be a JSON object".into()))?;
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation("missing or empty string field 'id'".into()))?
        .to_string();
    validate_identifier_token("id", &id)?;
    if let Some(cycle_id) = obj.get("cycle_id").and_then(Value::as_str) {
        validate_identifier_token("cycle_id", cycle_id.trim())?;
    }
    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "cycle_plan.record",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if let Some(existing) = tx.get_record("cycle_plan", &id)
                && existing != &payload
            {
                return Err(CoreError::Validation(format!(
                    "cycle_plan_conflict: cycle_plan '{id}' already exists and is immutable"
                )));
            }
            tx.put_record("cycle_plan", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

pub fn record_execution_admission(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = payload.as_object().ok_or_else(|| {
        CoreError::Validation("execution_admission payload must be a JSON object".into())
    })?;
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation("missing or empty string field 'id'".into()))?
        .to_string();
    validate_identifier_token("id", &id)?;
    let cycle_id = obj
        .get("cycle_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation("missing or empty string field 'cycle_id'".into()))?
        .to_string();
    validate_identifier_token("cycle_id", &cycle_id)?;

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "execution.admit",
        payload.clone(),
        expected_revision,
        request_id,
        |tx| {
            if tx.get_record("execution_prelaunch", &id).is_some()
                || tx.get_record("execution_observation", &id).is_some()
            {
                return Err(CoreError::Validation(format!(
                    "admission_already_claimed: execution_admission '{id}' cannot be modified after launch"
                )));
            }
            if let Some(existing) = tx.get_record("execution_admission", &id)
                && existing != &payload
            {
                return Err(CoreError::Validation(format!(
                    "execution_admission_conflict: execution_admission '{id}' already exists and is immutable"
                )));
            }
            let mut top_script_norm: Option<String> = None;
            if let Some(script_val) = payload.get("script").filter(|v| !v.is_null()) {
                let raw_script = script_val
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "execution_admission_invalid: script must be a non-empty string".into(),
                        )
                    })?;
                top_script_norm = Some(normalize_experiment_script_rel(workspace, raw_script)?);
            }
            if let Some(backend_val) = payload.get("backend").filter(|v| !v.is_null()) {
                let raw_backend = backend_val
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "execution_admission_invalid: backend must be a non-empty string"
                                .into(),
                        )
                    })?;
                let _ = validate_execution_backend(raw_backend)?;
            }
            if let Some(cmd) = payload.get("command").filter(|v| !v.is_null()) {
                validate_typed_admission_command_shape(cmd)?;
                if let Some(ref top_s) = top_script_norm {
                    let cmd_argv = cmd
                        .as_array()
                        .or_else(|| cmd.get("argv").and_then(Value::as_array));
                    if let Some(argv) = cmd_argv
                        && let Some(cmd_script_raw) = argv.get(1).and_then(Value::as_str)
                    {
                        let cmd_s =
                            normalize_experiment_script_rel(workspace, cmd_script_raw.trim())?;
                        if &cmd_s != top_s {
                            return Err(CoreError::Validation(format!(
                                "execution_admission_invalid: command.argv[1] '{cmd_s}' disagrees with top-level script '{top_s}'"
                            )));
                        }
                    }
                }
            }
            if let Some(inputs_val) = payload.get("inputs").filter(|v| !v.is_null()) {
                validate_admitted_inputs_shape(inputs_val)?;
            }
            if let Some(seed_val) = payload.get("seed").filter(|v| !v.is_null())
                && seed_val.as_i64().is_none()
            {
                return Err(CoreError::Validation(
                    "execution_admission_invalid: seed must be an integer or null".into(),
                ));
            }
            if let Some(cmd_obj) = payload.get("command").and_then(Value::as_object) {
                if let (Some(cs), Some(ts)) = (cmd_obj.get("seed"), payload.get("seed"))
                    && cs != ts
                {
                    return Err(CoreError::Validation(
                        "execution_admission_invalid: command.seed disagrees with top-level seed"
                            .into(),
                    ));
                }
                if let (Some(ci), Some(ti)) = (cmd_obj.get("inputs"), payload.get("inputs"))
                    && compute_canonical_digest(ci)? != compute_canonical_digest(ti)?
                {
                    return Err(CoreError::Validation(
                        "execution_admission_invalid: command.inputs disagrees with top-level inputs"
                            .into(),
                    ));
                }
            }
            if let Some(pd_val) = payload.get("plan_digest").filter(|v| !v.is_null()) {
                let pd_str = pd_val
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "execution_admission_invalid: plan_digest must be a valid SHA-256 hex string".into(),
                        )
                    })?;
                crate::store::validate_sha256_hex(pd_str)?;
            }
            let plans = tx.list_kind("cycle_plan");
            if let Some((_, plan_val)) =
                resolve_committed_cycle_plan(&plans, &payload, &cycle_id, &id)?
                && let Some(adm_plan_digest) = payload
                    .get("plan_digest")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let canonical = compute_canonical_digest(&plan_val)?;
                if canonical != adm_plan_digest {
                    return Err(CoreError::Validation(format!(
                        "plan_digest_mismatch: execution_admission plan_digest '{adm_plan_digest}' does not match committed cycle_plan canonical digest '{canonical}'"
                    )));
                }
            }
            tx.put_record("execution_admission", &id, payload.clone())?;
            Ok(payload)
        },
    )
}

struct VerifiedExecutionFinalization {
    exec_key: String,
    exec_doc: Value,
    obs_doc: Value,
    summary_doc: Value,
    terminal_doc: Value,
    terminal_missing_on_disk: bool,
    summary_missing_on_disk: bool,
    authenticated_completion: bool,
    evidence_standing: &'static str,
    legacy_missing_outputs: Vec<String>,
}

struct FinalizationStoreContext<'a> {
    artifacts: &'a ArtifactStore,
    allow_cas_write: bool,
    protocol_version: u64,
    plans: &'a BTreeMap<String, Value>,
    admissions: &'a BTreeMap<String, Value>,
    cycle_opt: Option<&'a Value>,
    events: &'a [crate::store::StoreEvent],
}

fn verify_and_build_execution_finalization(
    run_dir: &Path,
    prelaunch: &Value,
    store_ctx: &FinalizationStoreContext<'_>,
) -> CoreResult<VerifiedExecutionFinalization> {
    let artifacts = store_ctx.artifacts;
    let allow_cas_write = store_ctx.allow_cas_write;
    let protocol_version = store_ctx.protocol_version;
    let plans = store_ctx.plans;
    let admissions = store_ctx.admissions;
    let cycle_opt = store_ctx.cycle_opt;
    let events = store_ctx.events;
    let req_str = |obj: &Value, field: &str, ctx: &str| -> CoreResult<String> {
        obj.get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: {ctx} missing required string field '{field}'"
                ))
            })
    };
    let opt_str = |obj: &Value, field: &str, ctx: &str| -> CoreResult<Option<String>> {
        match obj.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Some(s.to_string()))
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: {ctx} field '{field}' must be a non-empty string"
                    ))
                }),
        }
    };

    let is_v2 = protocol_version >= EXECUTION_PROTOCOL_VERSION_V2;

    let admission_id = req_str(prelaunch, "admission_id", "execution_prelaunch")?;
    let run_id = req_str(prelaunch, "run_id", "execution_prelaunch")?;
    let expected_config_sha = req_str(prelaunch, "config_sha256", "execution_prelaunch")?;
    let expected_binding_digest = req_str(prelaunch, "binding_digest", "execution_prelaunch")?;
    let expected_program_sha = req_str(prelaunch, "program_sha256", "execution_prelaunch")?;
    let expected_backend = req_str(prelaunch, "backend", "execution_prelaunch")?;

    // 1. Verify staged config.json bytes and canonical digest against prelaunch.config_sha256 FIRST
    // so genuine 0.95.0 (protocol_version < 2) prelaunch records can derive missing metadata
    // strictly from the SHA-256-pinned config.json (P1-F).
    let config_bytes = read_confined_regular_file(run_dir, "config.json")?.ok_or_else(|| {
        CoreError::Validation(
            "execution_terminal_evidence_invalid: missing staged config.json in run directory"
                .into(),
        )
    })?;
    let config_raw_sha = compute_sha256_hex(&config_bytes);
    let config_str = std::str::from_utf8(&config_bytes).map_err(|e| {
        CoreError::Validation(format!(
            "execution_terminal_evidence_invalid: config.json invalid UTF-8: {e}"
        ))
    })?;
    let config_val = parse_strict_json(config_str, DEFAULT_JSON_MAX_DEPTH)?;
    let config_canon_sha = compute_canonical_digest(&config_val)?;
    if config_raw_sha != expected_config_sha || config_canon_sha != expected_config_sha {
        return Err(CoreError::Validation(format!(
            "execution_terminal_evidence_invalid: staged config.json digest '{config_canon_sha}' (raw '{config_raw_sha}') does not match prelaunch config_sha256 '{expected_config_sha}'"
        )));
    }
    if req_str(&config_val, "admission_id", "config.json")? != admission_id
        || req_str(&config_val, "binding_digest", "config.json")? != expected_binding_digest
        || req_str(&config_val, "program_sha256", "config.json")? != expected_program_sha
        || req_str(&config_val, "backend", "config.json")? != expected_backend
    {
        return Err(CoreError::Validation(
            "execution_terminal_evidence_invalid: config.json identity fields do not match execution_prelaunch".into(),
        ));
    }

    let cycle_id = if is_v2 {
        req_str(prelaunch, "cycle_id", "execution_prelaunch")?
    } else if let Some(cid) = opt_str(prelaunch, "cycle_id", "execution_prelaunch")? {
        cid
    } else {
        req_str(&config_val, "cycle_id", "config.json")?
    };
    let stem = if is_v2 {
        req_str(prelaunch, "node", "execution_prelaunch")?
    } else if let Some(node) = opt_str(prelaunch, "node", "execution_prelaunch")? {
        node
    } else {
        let script_rel = req_str(&config_val, "script", "config.json")?;
        Path::new(&script_rel)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: config.json script '{script_rel}' has no file stem"
                ))
            })?
            .to_string()
    };
    let generation_id = if is_v2 {
        Some(req_str(prelaunch, "generation_id", "execution_prelaunch")?)
    } else {
        opt_str(prelaunch, "generation_id", "execution_prelaunch")?
    };
    let owner_request_id = if is_v2 {
        Some(req_str(prelaunch, "request_id", "execution_prelaunch")?)
    } else {
        opt_str(prelaunch, "request_id", "execution_prelaunch")?
    };
    let invocation_digest = if is_v2 {
        Some(req_str(
            prelaunch,
            "invocation_digest",
            "execution_prelaunch",
        )?)
    } else {
        opt_str(prelaunch, "invocation_digest", "execution_prelaunch")?
    };
    let expected_timeout = prelaunch
        .get("timeout_seconds")
        .or_else(|| (!is_v2).then(|| config_val.get("timeout_seconds")).flatten())
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| {
            CoreError::Validation(
                "execution_terminal_evidence_invalid: missing valid 'timeout_seconds' in execution_prelaunch/config.json".into(),
            )
        })?;
    let expected_seed = prelaunch
        .get("seed")
        .or_else(|| (!is_v2).then(|| config_val.get("seed")).flatten())
        .and_then(Value::as_i64);
    let expected_argv: Vec<String> = prelaunch
        .get("actual_argv")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_else(|| {
            if !is_v2
                && let (Some(interp), Some(script_rel)) = (
                    config_val.get("interpreter").and_then(Value::as_str),
                    config_val.get("script").and_then(Value::as_str),
                )
            {
                let mut argv = vec![interp.to_string(), script_rel.to_string()];
                if let Some(extra) = config_val.get("args").and_then(Value::as_array) {
                    argv.extend(extra.iter().filter_map(Value::as_str).map(str::to_string));
                }
                argv
            } else {
                Vec::new()
            }
        });
    let declared_outputs: Vec<String> = prelaunch
        .get("declared_outputs")
        .or_else(|| {
            (!is_v2)
                .then(|| config_val.get("declared_outputs"))
                .flatten()
        })
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let output_specs: Vec<DeclaredOutputSpec> = prelaunch
        .get("outputs")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let metric_output = prelaunch
        .get("metric_output")
        .or_else(|| (!is_v2).then(|| config_val.get("metric_output")).flatten())
        .and_then(Value::as_str)
        .map(str::to_string);

    // 2. Read and strictly validate terminal.json + independently pinned completion receipt (P0-1, P1-A).
    let pinned_receipt: Option<(ArtifactRef, Value)> = match prelaunch
        .get("terminal_receipt")
        .filter(|v| !v.is_null())
    {
        Some(ref_val) => {
            let aref: ArtifactRef = serde_json::from_value(ref_val.clone()).map_err(|e| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: invalid prelaunch terminal_receipt: {e}"
                ))
            })?;
            let cas_bytes = artifacts.read_verified(&aref).map_err(|e| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: pinned terminal_receipt CAS verification failed: {e}"
                ))
            })?;
            let cas_str = std::str::from_utf8(&cas_bytes).map_err(|e| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: pinned terminal_receipt invalid UTF-8: {e}"
                ))
            })?;
            let core_val = parse_strict_json(cas_str, DEFAULT_JSON_MAX_DEPTH)?;
            Some((aref, core_val))
        }
        None => None,
    };
    let is_authenticated_completion = is_v2 || pinned_receipt.is_some();
    let evidence_standing = if is_authenticated_completion {
        AUTHENTICATED_EXECUTION_STANDING_STR
    } else {
        UNVERIFIED_HISTORICAL_RECOVERY_STANDING_STR
    };
    if is_v2 && pinned_receipt.is_none() {
        return Err(CoreError::Validation(
            "execution_terminal_evidence_invalid: v2 execution requires independently store-pinned terminal_receipt".into(),
        ));
    }

    let disk_term_opt = read_confined_regular_file(run_dir, "terminal.json")?;
    let terminal_missing_on_disk = disk_term_opt.is_none();
    let terminal_doc: Value = match (disk_term_opt, pinned_receipt) {
        (Some(term_bytes), pinned_opt) => {
            let term_str = std::str::from_utf8(&term_bytes).map_err(|e| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: terminal.json invalid UTF-8: {e}"
                ))
            })?;
            let disk_doc = parse_strict_json(term_str, DEFAULT_JSON_MAX_DEPTH)?;
            let mut core_without_receipt = disk_doc
                .as_object()
                .ok_or_else(|| {
                    CoreError::Validation(
                        "execution_terminal_evidence_invalid: terminal.json must be a JSON object"
                            .into(),
                    )
                })?
                .clone();
            let disk_receipt_val = core_without_receipt.remove("receipt_artifact");
            let core_doc = Value::Object(core_without_receipt);
            let core_canonical = encode_canonical_json(&core_doc)?;

            if let Some((ref pinned_ref, ref pinned_core)) = pinned_opt {
                let pinned_canonical = encode_canonical_json(pinned_core)?;
                if core_canonical != pinned_canonical {
                    return Err(CoreError::Validation(
                        "execution_terminal_evidence_invalid: terminal.json does not match independently pinned terminal_receipt".into(),
                    ));
                }
                let disk_ref_val = disk_receipt_val.ok_or_else(|| {
                    CoreError::Validation(
                        "execution_terminal_evidence_invalid: terminal.json missing receipt_artifact matching pinned terminal_receipt".into(),
                    )
                })?;
                let disk_ref: ArtifactRef = serde_json::from_value(disk_ref_val).map_err(|e| {
                    CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: invalid terminal.json receipt_artifact: {e}"
                    ))
                })?;
                if disk_ref != *pinned_ref {
                    return Err(CoreError::Validation(
                        "execution_terminal_evidence_invalid: terminal.json receipt_artifact differs from pinned terminal_receipt".into(),
                    ));
                }
            } else if let Some(disk_ref_val) = disk_receipt_val.filter(|v| !v.is_null()) {
                let disk_ref: ArtifactRef = serde_json::from_value(disk_ref_val).map_err(|e| {
                    CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: invalid terminal.json receipt_artifact: {e}"
                    ))
                })?;
                let cas_bytes = artifacts.read_verified(&disk_ref).map_err(|e| {
                    CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: terminal.json receipt_artifact CAS verification failed: {e}"
                    ))
                })?;
                if cas_bytes != core_canonical.as_bytes() {
                    return Err(CoreError::Validation(
                        "execution_terminal_evidence_invalid: terminal.json fields diverge from verified receipt_artifact".into(),
                    ));
                }
            }
            disk_doc
        }
        (None, Some((pinned_ref, pinned_core))) => {
            let mut reconstructed = pinned_core
                .as_object()
                .ok_or_else(|| {
                    CoreError::Validation(
                        "execution_terminal_evidence_invalid: pinned terminal_receipt must be a JSON object".into(),
                    )
                })?
                .clone();
            reconstructed.insert(
                "receipt_artifact".into(),
                serde_json::to_value(&pinned_ref).map_err(|e| CoreError::Json(e.to_string()))?,
            );
            Value::Object(reconstructed)
        }
        (None, None) => {
            return Err(CoreError::Validation(
                "execution_terminal_evidence_invalid: missing terminal.json in run directory"
                    .into(),
            ));
        }
    };

    // Always verify core binding fields present in both 0.95.0 and v2 terminal.json.
    if req_str(&terminal_doc, "binding_digest", "terminal.json")? != expected_binding_digest
        || req_str(&terminal_doc, "config_sha256", "terminal.json")? != expected_config_sha
        || req_str(&terminal_doc, "backend", "terminal.json")? != expected_backend
    {
        return Err(CoreError::Validation(
            "execution_terminal_evidence_invalid: terminal.json identity fields do not match execution_prelaunch".into(),
        ));
    }
    let check_terminal_identity_field = |field: &str, expected: Option<&str>| -> CoreResult<()> {
        if is_v2 {
            let exp = expected.ok_or_else(|| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: execution_prelaunch missing '{field}'"
                ))
            })?;
            if req_str(&terminal_doc, field, "terminal.json")? != exp {
                return Err(CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: terminal.json '{field}' does not match execution_prelaunch"
                )));
            }
        } else if let Some(actual) = opt_str(&terminal_doc, field, "terminal.json")?
            && let Some(exp) = expected
            && actual != exp
        {
            return Err(CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: terminal.json '{field}' does not match execution_prelaunch"
            )));
        }
        Ok(())
    };
    check_terminal_identity_field("admission_id", Some(admission_id.as_str()))?;
    check_terminal_identity_field("cycle_id", Some(cycle_id.as_str()))?;
    check_terminal_identity_field("run_id", Some(run_id.as_str()))?;
    check_terminal_identity_field("generation_id", generation_id.as_deref())?;
    check_terminal_identity_field("request_id", owner_request_id.as_deref())?;
    check_terminal_identity_field("invocation_digest", invocation_digest.as_deref())?;
    check_terminal_identity_field("program_sha256", Some(expected_program_sha.as_str()))?;

    let term_argv: Vec<String> = terminal_doc
        .get("actual_argv")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !expected_argv.is_empty() && term_argv != expected_argv {
        return Err(CoreError::Validation(
            "execution_terminal_evidence_invalid: terminal.json actual_argv does not match execution_prelaunch".into(),
        ));
    }

    let status = req_str(&terminal_doc, "status", "terminal.json")?;
    if !matches!(
        status.as_str(),
        "completed" | "failed" | "timed_out" | "partial"
    ) {
        return Err(CoreError::Validation(format!(
            "execution_terminal_evidence_invalid: unrecognized terminal status '{status}'"
        )));
    }
    let stream_drain_incomplete = match terminal_doc.get("stream_drain_incomplete") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            CoreError::Validation(
                "execution_terminal_evidence_invalid: terminal.json stream_drain_incomplete must be a boolean".into(),
            )
        })?,
    };
    if status == "completed" && stream_drain_incomplete {
        return Err(CoreError::Validation(
            "execution_terminal_evidence_invalid: terminal status 'completed' is incompatible with stream_drain_incomplete=true".into(),
        ));
    }
    let exit_code: Option<i32> = match terminal_doc.get("exit_code") {
        Some(Value::Null) => None,
        Some(v) => Some(i32::try_from(v.as_i64().ok_or_else(|| {
            CoreError::Validation(
                "execution_terminal_evidence_invalid: terminal.json exit_code must be integer or null".into(),
            )
        })?).map_err(|_| {
            CoreError::Validation(
                "execution_terminal_evidence_invalid: terminal.json exit_code out of i32 range".into(),
            )
        })?),
        None => {
            return Err(CoreError::Validation(
                "execution_terminal_evidence_invalid: terminal.json missing 'exit_code'".into(),
            ));
        }
    };
    if status == "completed" && exit_code != Some(0) {
        return Err(CoreError::Validation(format!(
            "execution_terminal_evidence_invalid: terminal status 'completed' requires exit_code 0 (got {exit_code:?})"
        )));
    }
    let duration_s = terminal_doc
        .get("duration_s")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or_else(|| {
            CoreError::Validation(
                "execution_terminal_evidence_invalid: terminal.json missing valid 'duration_s'"
                    .into(),
            )
        })?;

    // 3. Validate output_seal files, on-disk confined files, and required outputs completeness.
    let sealed_entries = terminal_doc
        .pointer("/output_seal/files")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation(
                "execution_terminal_evidence_invalid: terminal.json missing output_seal.files array".into(),
            )
        })?;
    let mut seal_map: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut verified_disk_bytes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for entry in sealed_entries {
        let path = req_str(entry, "path", "output_seal.files[]")?;
        let sha = req_str(entry, "sha256", "output_seal.files[]")?;
        let size = entry.get("size").and_then(Value::as_u64).ok_or_else(|| {
            CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: output_seal entry '{path}' missing u64 'size'"
            ))
        })?;
        crate::store::validate_sha256_hex(&sha)?;
        if seal_map.insert(path.clone(), (sha.clone(), size)).is_some() {
            return Err(CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: duplicate output_seal entry '{path}'"
            )));
        }
        let disk_bytes = read_confined_regular_file(run_dir, &path)?.ok_or_else(|| {
            CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: sealed file '{path}' missing on disk"
            ))
        })?;
        if compute_sha256_hex(&disk_bytes) != sha || disk_bytes.len() as u64 != size {
            return Err(CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: sealed file '{path}' bytes drifted from output_seal"
            )));
        }
        verified_disk_bytes.insert(path, disk_bytes);
    }
    let stdout_bytes = verified_disk_bytes.get("stdout").ok_or_else(|| {
        CoreError::Validation(
            "execution_terminal_evidence_invalid: output_seal missing 'stdout'".into(),
        )
    })?;
    let stderr_bytes = verified_disk_bytes.get("stderr").ok_or_else(|| {
        CoreError::Validation(
            "execution_terminal_evidence_invalid: output_seal missing 'stderr'".into(),
        )
    })?;

    let has_terminal_missing_outputs = terminal_doc.get("missing_outputs").is_some();
    let legacy_0950_summary_shape =
        !is_v2 && generation_id.is_none() && !has_terminal_missing_outputs;

    // Recompute the complete expected output inventory and verify both required missing_outputs
    // AND that no previously absent inventory output has been newly introduced on disk (P1-C, P1-9).
    // Historical 0.95.0 did not automatically seal `metric_output` unless also in `declared_outputs`.
    let optional_paths: BTreeSet<String> = output_specs
        .iter()
        .filter(|s| s.optional)
        .map(|s| {
            if s.path == "stdout" || s.path == "stderr" {
                s.path.clone()
            } else {
                format!("work/{}", s.path)
            }
        })
        .collect();
    let expected_stem = prelaunch
        .get("script")
        .or_else(|| config_val.get("script"))
        .and_then(Value::as_str)
        .or_else(|| expected_argv.get(1).map(String::as_str))
        .and_then(|s| Path::new(s).file_stem())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("run");
    let mut expected_inventory: BTreeSet<String> = BTreeSet::new();
    expected_inventory.insert("stdout".to_string());
    expected_inventory.insert("stderr".to_string());
    expected_inventory.insert(format!("work/results/{expected_stem}.json"));
    let mut required_paths = BTreeSet::new();
    for item in &declared_outputs {
        let key = if item == "stdout" || item == "stderr" {
            item.clone()
        } else {
            format!("work/{item}")
        };
        expected_inventory.insert(key.clone());
        if !optional_paths.contains(&key) {
            required_paths.insert(key);
        }
    }
    if !legacy_0950_summary_shape && let Some(ref metric_rel) = metric_output {
        let key = format!("work/{metric_rel}");
        expected_inventory.insert(key.clone());
        required_paths.insert(key);
    }
    for inv_path in &expected_inventory {
        if !seal_map.contains_key(inv_path) {
            verify_confined_path_absent(run_dir, inv_path)?;
        }
    }
    let expected_missing: Vec<String> = required_paths
        .iter()
        .filter(|p| !seal_map.contains_key(*p))
        .cloned()
        .collect();
    if is_v2 || has_terminal_missing_outputs {
        let declared_missing: Vec<String> = terminal_doc
            .get("missing_outputs")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CoreError::Validation(
                    "execution_terminal_evidence_invalid: terminal.json missing 'missing_outputs' array".into(),
                )
            })?
            .iter()
            .map(|v| {
                v.as_str().map(str::to_string).ok_or_else(|| {
                    CoreError::Validation(
                        "execution_terminal_evidence_invalid: missing_outputs entries must be strings".into(),
                    )
                })
            })
            .collect::<CoreResult<Vec<String>>>()?;
        if declared_missing != expected_missing {
            return Err(CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: terminal.json missing_outputs {declared_missing:?} disagrees with expected {expected_missing:?}"
            )));
        }
    }

    // 4. Verify log_artifact in CAS and match against verified stdout + stderr bytes.
    // Historical 0.95.0 terminal.json omitted log_artifact (which was stored when writing summary.json).
    let mut expected_log = Vec::with_capacity(stdout_bytes.len() + stderr_bytes.len() + 48);
    expected_log.extend_from_slice(b"----- STDOUT -----\n");
    expected_log.extend_from_slice(stdout_bytes);
    expected_log.extend_from_slice(b"\n----- STDERR -----\n");
    expected_log.extend_from_slice(stderr_bytes);

    let disk_summary_opt: Option<Value> =
        if let Some(sum_bytes) = read_confined_regular_file(run_dir, "summary.json")? {
            let sum_str = std::str::from_utf8(&sum_bytes).map_err(|e| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: summary.json invalid UTF-8: {e}"
                ))
            })?;
            Some(parse_strict_json(sum_str, DEFAULT_JSON_MAX_DEPTH)?)
        } else {
            None
        };

    let log_ref: ArtifactRef = if let Some(log_val) = terminal_doc
        .get("log_artifact")
        .filter(|v| !v.is_null())
        .cloned()
    {
        let parsed: ArtifactRef = serde_json::from_value(log_val).map_err(|e| {
            CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: invalid terminal.json log_artifact: {e}"
            ))
        })?;
        let verified_log_bytes = artifacts.read_verified(&parsed).map_err(|e| {
            CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: log_artifact CAS verification failed: {e}"
            ))
        })?;
        if verified_log_bytes != expected_log {
            return Err(CoreError::Validation(
                "execution_terminal_evidence_invalid: log_artifact CAS bytes do not match verified stdout/stderr".into(),
            ));
        }
        parsed
    } else if !is_v2 {
        if let Some(sum_log_val) = disk_summary_opt
            .as_ref()
            .and_then(|s| s.get("log_artifact"))
            .filter(|v| !v.is_null())
            .cloned()
        {
            let parsed: ArtifactRef = serde_json::from_value(sum_log_val).map_err(|e| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: invalid legacy summary.json log_artifact: {e}"
                ))
            })?;
            let verified_log_bytes = artifacts.read_verified(&parsed).map_err(|e| {
                CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: legacy log_artifact CAS verification failed: {e}"
                ))
            })?;
            if verified_log_bytes != expected_log {
                return Err(CoreError::Validation(
                    "execution_terminal_evidence_invalid: legacy log_artifact CAS bytes do not match verified stdout/stderr".into(),
                ));
            }
            parsed
        } else if allow_cas_write {
            artifacts.put_bytes(&expected_log, "text/plain")?
        } else {
            artifacts.preview_ref(&expected_log, "text/plain")?
        }
    } else {
        return Err(CoreError::Validation(
            "execution_terminal_evidence_invalid: terminal.json missing 'log_artifact'".into(),
        ));
    };

    // 5. Verify structured outputs CAS descriptors and match against output_specs and output_seal.
    let mut verified_output_artifacts: Map<String, Value> = Map::new();
    let terminal_outputs_opt = terminal_doc.get("outputs").filter(|v| !v.is_null());
    if is_v2 || terminal_outputs_opt.is_some() {
        let terminal_outputs_map =
            terminal_outputs_opt
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    CoreError::Validation(
                    "execution_terminal_evidence_invalid: terminal.json missing 'outputs' object"
                        .into(),
                )
                })?;
        for spec in &output_specs {
            let seal_key = if spec.path == "stdout" || spec.path == "stderr" {
                spec.path.clone()
            } else {
                format!("work/{}", spec.path)
            };
            let out_key = spec
                .id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(spec.path.as_str())
                .to_string();
            if let Some((expected_sha, expected_size)) = seal_map.get(&seal_key) {
                let desc = terminal_outputs_map.get(&out_key).ok_or_else(|| {
                    CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: terminal.json outputs missing descriptor for '{out_key}'"
                    ))
                })?;
                let aref: ArtifactRef = serde_json::from_value(desc.clone()).map_err(|e| {
                    CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: invalid output ArtifactRef for '{out_key}': {e}"
                    ))
                })?;
                let cas_bytes = artifacts.read_verified(&aref).map_err(|e| {
                    CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: CAS verification failed for output '{out_key}': {e}"
                    ))
                })?;
                if &aref.sha256 != expected_sha
                    || aref.size != *expected_size
                    || cas_bytes.len() as u64 != *expected_size
                {
                    return Err(CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: output '{out_key}' CAS digest/size mismatches output_seal"
                    )));
                }
                let expected_media = spec
                    .media_type
                    .as_deref()
                    .unwrap_or("application/octet-stream");
                if aref.media_type != expected_media {
                    return Err(CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: output '{out_key}' media_type '{}' mismatches declared '{expected_media}'",
                        aref.media_type
                    )));
                }
                let mut normalized_desc =
                    serde_json::to_value(&aref).map_err(|e| CoreError::Json(e.to_string()))?;
                if let Some(obj) = normalized_desc.as_object_mut() {
                    if let Some(ref req_id) = spec.requirement_id {
                        obj.insert("requirement_id".into(), Value::String(req_id.clone()));
                    }
                    obj.insert("declared_path".into(), Value::String(spec.path.clone()));
                }
                verified_output_artifacts.insert(out_key, normalized_desc);
            } else if terminal_outputs_map.contains_key(&out_key) {
                return Err(CoreError::Validation(format!(
                    "execution_terminal_evidence_invalid: terminal.json outputs includes unsealed descriptor '{out_key}'"
                )));
            }
        }
        if terminal_outputs_map.len() != verified_output_artifacts.len() {
            return Err(CoreError::Validation(
                "execution_terminal_evidence_invalid: terminal.json outputs contains undeclared descriptors".into(),
            ));
        }
    }

    // 6. Deterministically derive metric, ok, returncode, stderr_tail from verified bytes.
    // Preserve exact 0.95.0 metric precedence and ok semantics for historical 0.95.0 runs (P1-C),
    // while classifying unanchored recoveries as unverified_historical_recovery (P0-A).
    let metric = if status == "completed" {
        if legacy_0950_summary_shape {
            extract_legacy_v0950_metric(
                run_dir,
                stdout_bytes,
                &verified_disk_bytes,
                &stem,
                metric_output.as_deref(),
            )?
        } else {
            extract_run_metric_from_captured(
                stdout_bytes,
                &verified_disk_bytes,
                &stem,
                metric_output.as_deref(),
            )
        }
    } else {
        None
    };
    let timed_out = status == "timed_out";
    let ok = if legacy_0950_summary_shape {
        status == "completed" && metric.is_some() && !stream_drain_incomplete
    } else {
        status == "completed"
            && metric.is_some()
            && expected_missing.is_empty()
            && !stream_drain_incomplete
    };
    let returncode = if timed_out {
        -1
    } else {
        exit_code.unwrap_or(-1)
    };
    let stderr_tail = format_stderr_tail(stderr_bytes);

    let mut summary_doc = if legacy_0950_summary_shape {
        json!({
            "admission_id": admission_id,
            "cycle_id": cycle_id,
            "node": stem,
            "ok": ok,
            "is_buggy": !ok,
            "returncode": returncode,
            "timed_out": timed_out,
            "duration_s": duration_s,
            "metric": metric,
            "seed": expected_seed,
            "log": log_ref.path,
            "log_artifact": log_ref,
            "stderr_tail": stderr_tail,
            "backend": expected_backend,
            "program_sha256": expected_program_sha,
            "timeout_seconds": expected_timeout,
            "scientific_validation": false,
            "status": status,
        })
    } else {
        json!({
            "admission_id": admission_id,
            "cycle_id": cycle_id,
            "node": stem,
            "run_id": run_id,
            "generation_id": generation_id.as_deref().unwrap_or(""),
            "ok": ok,
            "is_buggy": !ok,
            "returncode": returncode,
            "timed_out": timed_out,
            "duration_s": duration_s,
            "metric": metric,
            "missing_outputs": expected_missing,
            "seed": expected_seed,
            "log": log_ref.path,
            "log_artifact": log_ref,
            "stderr_tail": stderr_tail,
            "backend": expected_backend,
            "program_sha256": expected_program_sha,
            "timeout_seconds": expected_timeout,
            "scientific_validation": false,
            "status": status,
        })
    };
    if stream_drain_incomplete && let Some(obj) = summary_doc.as_object_mut() {
        obj.insert("stream_drain_incomplete".into(), Value::Bool(true));
    }

    let summary_sha256 = compute_canonical_digest(&summary_doc)?;
    if let Some(expected_summary_sha_val) =
        terminal_doc.get("summary_sha256").filter(|v| !v.is_null())
    {
        let expected_summary_sha = expected_summary_sha_val.as_str().ok_or_else(|| {
            CoreError::Validation(
                "execution_terminal_evidence_invalid: terminal.json summary_sha256 must be a string"
                    .into(),
            )
        })?;
        crate::store::validate_sha256_hex(expected_summary_sha)?;
        if expected_summary_sha != summary_sha256 {
            return Err(CoreError::Validation(format!(
                "execution_terminal_evidence_invalid: terminal.json summary_sha256 '{expected_summary_sha}' does not match recomputed summary digest '{summary_sha256}'"
            )));
        }
    }

    let summary_missing_on_disk = if let Some(ref disk_summary) = disk_summary_opt {
        if encode_canonical_json(disk_summary)? != encode_canonical_json(&summary_doc)? {
            return Err(CoreError::Validation(
                "execution_terminal_evidence_invalid: summary.json does not match deterministically verified terminal evidence".into(),
            ));
        }
        false
    } else {
        true
    };

    let exec_key = format!("launched-{run_id}");
    let mut exec_doc = json!({
        "id": exec_key,
        "admission_id": admission_id,
        "cycle_id": cycle_id,
        "run_id": run_id,
        "status": status,
        "terminal": terminal_doc,
        "log_artifact": log_ref,
    });
    if let Some(ref gen_id) = generation_id
        && let Some(obj) = exec_doc.as_object_mut()
    {
        obj.insert("generation_id".into(), Value::String(gen_id.clone()));
    }
    if !verified_output_artifacts.is_empty()
        && let Some(obj) = exec_doc.as_object_mut()
    {
        obj.insert("outputs".into(), Value::Object(verified_output_artifacts));
    }
    if let Some(obj) = exec_doc.as_object_mut() {
        obj.insert(
            "evidence_standing".into(),
            Value::String(evidence_standing.into()),
        );
        obj.insert(
            "authenticated_completion".into(),
            Value::Bool(is_authenticated_completion),
        );
        if legacy_0950_summary_shape && !expected_missing.is_empty() {
            obj.insert("legacy_missing_outputs".into(), json!(expected_missing));
        }
        if protocol_version >= EXECUTION_PROTOCOL_VERSION_V2 {
            obj.insert("protocol_version".into(), json!(protocol_version));
        }
        if is_v2
            || prelaunch
                .get("prospective_plan_pinned")
                .and_then(Value::as_bool)
                == Some(true)
        {
            validate_prospective_prelaunch_consistency(
                &admission_id,
                &cycle_id,
                prelaunch,
                plans,
                admissions,
                cycle_opt,
                events,
            )?;
            obj.insert("prospective_plan_pinned".into(), Value::Bool(true));
            for field in [
                "prospective_plan_id",
                "prospective_plan_digest",
                "prospective_requirements_source",
                "prospective_cycle_requirements_projection",
                "prospective_cycle_requirements_digest",
                "prospective_validation_requirement_ids",
                "prospective_non_validation_requirement_ids",
            ] {
                if let Some(val) = prelaunch.get(field) {
                    obj.insert(field.into(), val.clone());
                }
            }
        }
    }
    let mut obs_doc = json!({
        "id": admission_id,
        "admission_id": admission_id,
        "execution_id": exec_key,
        "summary": summary_doc,
        "evidence_standing": evidence_standing,
        "authenticated_completion": is_authenticated_completion,
    });
    if let Some(obj) = obs_doc.as_object_mut() {
        if let Some(gen_id) = generation_id {
            obj.insert("generation_id".into(), Value::String(gen_id));
        }
        if let Some(req_id) = owner_request_id {
            obj.insert("request_id".into(), Value::String(req_id));
        }
        if let Some(inv_dig) = invocation_digest {
            obj.insert("invocation_digest".into(), Value::String(inv_dig));
        }
    }

    Ok(VerifiedExecutionFinalization {
        exec_key,
        exec_doc,
        obs_doc,
        summary_doc,
        terminal_doc,
        terminal_missing_on_disk,
        summary_missing_on_disk,
        authenticated_completion: is_authenticated_completion,
        evidence_standing,
        legacy_missing_outputs: if legacy_0950_summary_shape {
            expected_missing
        } else {
            Vec::new()
        },
    })
}

fn verify_confined_path_absent(run_dir: &Path, rel: &str) -> CoreResult<()> {
    let norm = normalize_safe_rel_path("expected_output", rel, false)?;
    let mut cur = run_dir.to_path_buf();
    let components: Vec<&str> = norm.split('/').collect();
    for (idx, comp) in components.iter().enumerate() {
        cur.push(comp);
        let is_last = idx + 1 == components.len();
        match fs::symlink_metadata(&cur) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(CoreError::format_io(&cur, err)),
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CoreError::Validation(format!(
                        "unsafe_run_directory: symlink encountered along unsealed expected output path '{rel}'"
                    )));
                }
                if is_last {
                    return Err(CoreError::Validation(format!(
                        "execution_terminal_evidence_invalid: newly introduced unsealed output '{rel}' found on disk"
                    )));
                }
                if !meta.is_dir() {
                    return Err(CoreError::Validation(format!(
                        "unsafe_run_directory: non-directory component in unsealed expected output path '{rel}'"
                    )));
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InterruptedRunDirState {
    has_terminal_or_summary: bool,
    may_have_spawned: bool,
    has_staging_artifacts: bool,
}

impl InterruptedRunDirState {
    const fn default_claimed() -> Self {
        Self {
            has_terminal_or_summary: false,
            may_have_spawned: false,
            has_staging_artifacts: false,
        }
    }

    const fn interrupted_stage(self) -> &'static str {
        if self.may_have_spawned {
            "spawned"
        } else if self.has_terminal_or_summary {
            "terminal_present"
        } else if self.has_staging_artifacts {
            "staged"
        } else {
            "claimed"
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReconcileRecoveryPlan {
    is_sealed_terminal: bool,
    can_recover_terminal: bool,
    was_spawned: bool,
    interrupted_stage: &'static str,
}

fn classify_reconcile_recovery(
    existing_status: &str,
    protocol_version: u64,
    has_pinned_receipt: bool,
    dir_state: InterruptedRunDirState,
) -> ReconcileRecoveryPlan {
    // Evaluate terminal recovery eligibility and possible child launch independently so an
    // unsealed terminal file can never suppress conservative spawned-run classification (P1-4).
    let is_sealed_terminal = existing_status == "terminal_sealed" && has_pinned_receipt;
    let can_recover_terminal = if protocol_version >= EXECUTION_PROTOCOL_VERSION_V2 {
        is_sealed_terminal
    } else {
        dir_state.has_terminal_or_summary || has_pinned_receipt
    };
    let was_spawned =
        dir_state.may_have_spawned || matches!(existing_status, "spawned" | "recovery_required");
    let interrupted_stage = if was_spawned {
        "spawned"
    } else {
        dir_state.interrupted_stage()
    };
    ReconcileRecoveryPlan {
        is_sealed_terminal,
        can_recover_terminal,
        was_spawned,
        interrupted_stage,
    }
}

fn inspect_interrupted_run_dir(
    run_dir: &Path,
    protocol_version: u64,
    launch_supervision: Option<&str>,
) -> CoreResult<InterruptedRunDirState> {
    match fs::symlink_metadata(run_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(CoreError::Validation(format!(
                    "execution_run_dir_invalid: run path '{}' is not a real directory",
                    run_dir.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(InterruptedRunDirState::default_claimed());
        }
        Err(err) => return Err(CoreError::format_io(run_dir, err)),
    }
    let has_terminal_or_summary = check_path_exists_strict(&run_dir.join("terminal.json"))?
        || check_path_exists_strict(&run_dir.join("summary.json"))?;
    let has_spawn_marker = check_path_exists_strict(&run_dir.join("spawn.json"))?;
    // For legacy v1 runs or non-supervised/missing/unknown launch_supervision metadata,
    // log presence conservatively indicates possible child execution. Pre-spawn log files
    // classify as non-spawned ONLY when protocol_version >= 2 AND launch_supervision explicitly
    // confirms the POSIX stdin gate (P1-1, P2-A, P2-C, P1-4).
    let has_stdout_or_stderr = check_path_exists_strict(&run_dir.join("stdout"))?
        || check_path_exists_strict(&run_dir.join("stderr"))?;
    let is_supervised_pre_spawn = protocol_version >= EXECUTION_PROTOCOL_VERSION_V2
        && launch_supervision == Some(LAUNCH_SUPERVISION_POSIX_STDIN_GATE);
    let may_have_spawned = has_spawn_marker || (has_stdout_or_stderr && !is_supervised_pre_spawn);
    let has_staging_artifacts = has_stdout_or_stderr
        || check_path_exists_strict(&run_dir.join("config.json"))?
        || check_path_exists_strict(&run_dir.join("work"))?;
    Ok(InterruptedRunDirState {
        has_terminal_or_summary,
        may_have_spawned,
        has_staging_artifacts,
    })
}

struct ReconcileTerminationConfirmation {
    confirm_terminated: bool,
    termination_evidence: Option<String>,
}

fn parse_reconcile_termination_confirmation(
    obj: &Map<String, Value>,
) -> CoreResult<ReconcileTerminationConfirmation> {
    let confirm_terminated = match obj.get("confirm_terminated").filter(|v| !v.is_null()) {
        Some(v) => v.as_bool().ok_or_else(|| {
            CoreError::Validation(
                "reconcile_payload_invalid: 'confirm_terminated' must be a boolean".into(),
            )
        })?,
        None => false,
    };
    let termination_evidence = match obj.get("termination_evidence").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(
                        "reconcile_payload_invalid: 'termination_evidence' must be a non-empty string".into(),
                    )
                })?;
            Some(s.to_string())
        }
        None => None,
    };
    if confirm_terminated && termination_evidence.is_none() {
        return Err(CoreError::Validation(
            "reconcile_payload_invalid: 'confirm_terminated: true' requires non-empty 'termination_evidence'".into(),
        ));
    }
    Ok(ReconcileTerminationConfirmation {
        confirm_terminated,
        termination_evidence,
    })
}

pub fn preview_reconcile_experiment_run(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let obj = payload.as_object().ok_or_else(|| {
        CoreError::Validation("reconcile-run payload must be a JSON object".into())
    })?;
    let admission_id = obj
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation("missing or empty string field 'admission_id'".into())
        })?
        .to_string();
    validate_identifier_token("admission_id", &admission_id)?;
    let confirm = parse_reconcile_termination_confirmation(obj)?;

    // Inspect lock non-destructively BEFORE loading snapshot so preview never mutates the filesystem (P2-A)
    // and evaluates consistent ownership state.
    let initial_lock = try_inspect_admission_lock_readonly(workspace, &admission_id)?;
    let store = ResearchStore::open(workspace, false)?;
    let snap = store.load_snapshot()?;
    let _post_lock = if initial_lock.is_none() {
        try_inspect_admission_lock_readonly(workspace, &admission_id)?
    } else {
        None
    };

    if snap.revision != expected_revision {
        return Err(CoreError::Validation(format!(
            "stale_revision: expected revision {expected_revision}, current revision is {}",
            snap.revision
        )));
    }
    if !request_id.starts_with("__check") {
        let _ =
            store.read_committed_request_checked(request_id, "execution.reconcile", &payload)?;
    }
    if let Some(obs) = snap.get_record("execution_observation", &admission_id) {
        return Ok(json!({
            "valid": true,
            "check_only": true,
            "operation": "research reconcile-run",
            "preview": {
                "admission_id": admission_id,
                "status": "already_observed",
                "observation": obs.clone(),
            }
        }));
    }
    let existing = snap
        .get_record("execution_prelaunch", &admission_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "prelaunch_missing: no execution_prelaunch claim exists for admission '{admission_id}'"
            ))
        })?;

    let existing_status = existing
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("claimed");
    let binding_opt = snap.get_record("execution_binding", &admission_id);
    let admission_opt = snap.get_record("execution_admission", &admission_id);
    let protocol_version = resolve_managed_prelaunch_protocol_version(existing, binding_opt)?;
    let _ = validate_managed_recovery_claim_identity(
        &admission_id,
        binding_opt,
        admission_opt,
        existing,
        protocol_version,
        None,
    )?;
    let owner_request_id = existing
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let req_claim_opt =
        owner_request_id.and_then(|rid| snap.get_record("execution_request_claim", rid));
    validate_managed_reconcile_request_claim(
        &admission_id,
        existing,
        req_claim_opt,
        protocol_version,
    )?;
    let has_pinned_receipt = existing
        .get("terminal_receipt")
        .is_some_and(|v| !v.is_null());
    let run_id = existing.get("run_id").and_then(Value::as_str).unwrap_or("");
    let run_dir_opt = if run_id.is_empty() {
        None
    } else {
        verify_existing_confined_dir_chain(workspace, &["research", "runs", run_id])?
    };
    let launch_supervision = existing.get("launch_supervision").and_then(Value::as_str);
    let dir_state = match run_dir_opt {
        Some(ref rdir) => inspect_interrupted_run_dir(rdir, protocol_version, launch_supervision)?,
        None => InterruptedRunDirState::default_claimed(),
    };
    let recovery = classify_reconcile_recovery(
        existing_status,
        protocol_version,
        has_pinned_receipt,
        dir_state,
    );
    // Run liveness check BEFORE accepting any unsealed terminal evidence (P0-1, P1-5).
    if !recovery.is_sealed_terminal {
        let spawn_ident =
            read_spawn_marker_identity(run_dir_opt.as_deref(), existing, protocol_version)?;
        if let Some(ident) = spawn_ident.liveness_target()
            && is_spawned_process_alive(ident)?
        {
            return Err(CoreError::Validation(format!(
                "execution_in_progress: cannot reconcile admission '{admission_id}' while spawned child process {} is still running",
                ident.pid
            )));
        }
    }
    if recovery.can_recover_terminal {
        let rdir = run_dir_opt.as_ref().ok_or_else(|| {
            CoreError::Validation(
                "execution_terminal_evidence_invalid: missing run directory for terminal recovery"
                    .into(),
            )
        })?;
        let artifacts = store.build_artifact_store();
        let plans = snap.list_kind("cycle_plan");
        let admissions = snap.list_kind("execution_admission");
        let cycle_id_opt = existing
            .get("cycle_id")
            .and_then(Value::as_str)
            .or_else(|| {
                binding_opt
                    .and_then(|b| b.get("cycle_id"))
                    .and_then(Value::as_str)
            });
        let cycle_opt = cycle_id_opt.and_then(|cid| snap.get_record("cycle", cid));
        let verified = verify_and_build_execution_finalization(
            rdir,
            existing,
            &FinalizationStoreContext {
                artifacts: &artifacts,
                allow_cas_write: false,
                protocol_version,
                plans: &plans,
                admissions: &admissions,
                cycle_opt,
                events: &snap.events,
            },
        )?;
        let mut preview_map = Map::new();
        preview_map.insert("admission_id".into(), Value::String(admission_id));
        preview_map.insert("status".into(), Value::String("recovered_terminal".into()));
        preview_map.insert("execution_id".into(), Value::String(verified.exec_key));
        preview_map.insert("summary".into(), verified.summary_doc);
        preview_map.insert(
            "summary_reconstructed".into(),
            Value::Bool(verified.summary_missing_on_disk),
        );
        preview_map.insert(
            "evidence_standing".into(),
            Value::String(verified.evidence_standing.into()),
        );
        preview_map.insert(
            "authenticated_completion".into(),
            Value::Bool(verified.authenticated_completion),
        );
        if !verified.legacy_missing_outputs.is_empty() {
            preview_map.insert(
                "legacy_missing_outputs".into(),
                json!(verified.legacy_missing_outputs),
            );
        }
        return Ok(json!({
            "valid": true,
            "check_only": true,
            "operation": "research reconcile-run",
            "preview": Value::Object(preview_map),
        }));
    }

    if recovery.was_spawned {
        let spawn_ident =
            read_spawn_marker_identity(run_dir_opt.as_deref(), existing, protocol_version)?;
        if let Some(ident) = spawn_ident.liveness_target()
            && is_spawned_process_alive(ident)?
        {
            return Err(CoreError::Validation(format!(
                "execution_in_progress: cannot reconcile admission '{admission_id}' while spawned child process {} is still running",
                ident.pid
            )));
        }
        let durable_pid = spawn_ident.durable.as_ref().map(|i| i.pid);
        if durable_pid.is_none() && confirm.confirm_terminated {
            return Err(CoreError::Validation(format!(
                "execution_ownership_unestablished: cannot release spawned execution for admission '{admission_id}' because durable generation process ownership (child_pid) was never established; record remains in recovery_required"
            )));
        }
        if !confirm.confirm_terminated {
            let mut preview_obj = json!({
                "admission_id": admission_id,
                "status": "recovery_required",
                "interrupted_stage": "spawned",
                "spawn_pid": durable_pid,
                "ownership_established": durable_pid.is_some(),
            });
            if let Some(ref marker) = spawn_ident.marker_only
                && let Some(map) = preview_obj.as_object_mut()
            {
                map.insert("marker_pid".into(), Value::from(marker.pid));
            }
            return Ok(json!({
                "valid": true,
                "check_only": true,
                "operation": "research reconcile-run",
                "preview": preview_obj,
            }));
        }
    }

    Ok(json!({
        "valid": true,
        "check_only": true,
        "operation": "research reconcile-run",
        "preview": {
            "admission_id": admission_id,
            "status": "reconciled",
            "interrupted_stage": recovery.interrupted_stage,
            "ownership_established": true,
        }
    }))
}

pub(crate) struct ValidatedAdmissionBindingIdentity {
    pub(crate) admission_id: String,
    pub(crate) cycle_id: String,
    pub(crate) binding_digest: String,
}

pub(crate) fn has_v2_prelaunch_markers(prelaunch: &Value, binding_opt: Option<&Value>) -> bool {
    binding_opt.is_some_and(|b| b.get("layout_version").is_some())
        || prelaunch.get("launch_supervision").is_some()
        || prelaunch.get("prospective_plan_pinned").is_some()
        || prelaunch.get("prospective_plan_id").is_some()
        || prelaunch.get("prospective_plan_digest").is_some()
        || prelaunch.get("prospective_requirements_source").is_some()
        || prelaunch
            .get("prospective_validation_requirement_ids")
            .is_some()
        || prelaunch
            .get("prospective_non_validation_requirement_ids")
            .is_some()
}

pub(crate) fn has_v2_execution_markers(exec_rec: &Value) -> bool {
    exec_rec.get("evidence_standing").is_some()
        || exec_rec.get("authenticated_completion").is_some()
        || exec_rec.get("prospective_plan_pinned").is_some()
        || exec_rec.get("prospective_plan_id").is_some()
        || exec_rec.get("prospective_plan_digest").is_some()
        || exec_rec.get("prospective_requirements_source").is_some()
        || exec_rec
            .get("prospective_validation_requirement_ids")
            .is_some()
        || exec_rec
            .get("prospective_non_validation_requirement_ids")
            .is_some()
}

/// Resolves one authoritative protocol version for an `execution_prelaunch` record (P1-2, P1-3),
/// rejecting null, non-integer, unsupported, or downgraded values and preventing v2 records from
/// silently falling back to v1 classification.
pub(crate) fn resolve_managed_prelaunch_protocol_version(
    prelaunch: &Value,
    binding_opt: Option<&Value>,
) -> CoreResult<u64> {
    let has_v2_markers = has_v2_prelaunch_markers(prelaunch, binding_opt);
    match prelaunch.get("protocol_version") {
        None => Ok(if has_v2_markers {
            EXECUTION_PROTOCOL_VERSION_V2
        } else {
            1
        }),
        Some(Value::Null) => Err(CoreError::Validation(
            "prelaunch_protocol_invalid: execution_prelaunch protocol_version must be an integer, not null"
                .into(),
        )),
        Some(val) => {
            let ver = val.as_u64().ok_or_else(|| {
                CoreError::Validation(
                    "prelaunch_protocol_invalid: execution_prelaunch protocol_version must be an integer"
                        .into(),
                )
            })?;
            if !(1..=EXECUTION_PROTOCOL_VERSION_V2).contains(&ver) {
                return Err(CoreError::Validation(format!(
                    "prelaunch_protocol_invalid: unsupported execution_prelaunch protocol_version {ver}"
                )));
            }
            if ver < EXECUTION_PROTOCOL_VERSION_V2 && has_v2_markers {
                return Err(CoreError::Validation(format!(
                    "prelaunch_protocol_mismatch: execution_prelaunch carries v2 markers but declares protocol_version {ver}"
                )));
            }
            Ok(ver)
        }
    }
}

/// Resolves one authoritative protocol version across `(execution, execution_prelaunch, execution_binding)`
/// so live research authentication enforces the exact same protocol decoding rules as recovery and
/// finalization (P1-3).
pub(crate) fn resolve_managed_execution_protocol_version(
    exec_rec: &Value,
    prelaunch: &Value,
    binding: &Value,
) -> CoreResult<u64> {
    let pre_ver = resolve_managed_prelaunch_protocol_version(prelaunch, Some(binding))?;
    let has_v2_exec_markers = has_v2_execution_markers(exec_rec);
    match exec_rec.get("protocol_version") {
        None => {
            if pre_ver >= EXECUTION_PROTOCOL_VERSION_V2 {
                Ok(EXECUTION_PROTOCOL_VERSION_V2)
            } else if has_v2_exec_markers {
                Err(CoreError::Validation(
                    "execution_protocol_mismatch: execution carries v2 markers while execution_prelaunch is protocol_version 1"
                        .into(),
                ))
            } else {
                Ok(1)
            }
        }
        Some(Value::Null) => Err(CoreError::Validation(
            "execution_protocol_invalid: execution protocol_version must be an integer, not null"
                .into(),
        )),
        Some(val) => {
            let ver = val.as_u64().ok_or_else(|| {
                CoreError::Validation(
                    "execution_protocol_invalid: execution protocol_version must be an integer"
                        .into(),
                )
            })?;
            if !(1..=EXECUTION_PROTOCOL_VERSION_V2).contains(&ver) {
                return Err(CoreError::Validation(format!(
                    "execution_protocol_invalid: unsupported execution protocol_version {ver}"
                )));
            }
            if ver < EXECUTION_PROTOCOL_VERSION_V2
                && (has_v2_exec_markers || pre_ver >= EXECUTION_PROTOCOL_VERSION_V2)
            {
                return Err(CoreError::Validation(format!(
                    "execution_protocol_mismatch: execution carries v2 markers or v2 prelaunch but declares protocol_version {ver}"
                )));
            }
            if ver != pre_ver {
                return Err(CoreError::Validation(format!(
                    "execution_protocol_mismatch: execution protocol_version {ver} disagrees with prelaunch protocol_version {pre_ver}"
                )));
            }
            Ok(ver)
        }
    }
}

/// Requires complete matching `execution_request_claim` ownership for managed v2 reconciliation
/// (P1-4), while validating any present claim on historical v1 records.
fn validate_managed_reconcile_request_claim(
    admission_id: &str,
    prelaunch: &Value,
    req_claim_opt: Option<&Value>,
    protocol_version: u64,
) -> CoreResult<()> {
    let owner_request_id = prelaunch
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let is_v2 = protocol_version >= EXECUTION_PROTOCOL_VERSION_V2;
    if is_v2 {
        let req_id = owner_request_id.ok_or_else(|| {
            CoreError::Validation(format!(
                "execution_request_claim_missing: v2 execution_prelaunch for '{admission_id}' is missing required request_id"
            ))
        })?;
        let req_claim = req_claim_opt.ok_or_else(|| {
            CoreError::Validation(format!(
                "execution_request_claim_missing: v2 reconciliation for '{admission_id}' requires existing execution_request_claim '{req_id}'"
            ))
        })?;
        validate_request_claim_ownership(admission_id, req_id, prelaunch, req_claim, true)
    } else if let (Some(req_id), Some(req_claim)) = (owner_request_id, req_claim_opt) {
        validate_request_claim_ownership(admission_id, req_id, prelaunch, req_claim, false)
    } else {
        Ok(())
    }
}

/// Verifies that an `execution_request_claim` record belongs to the exact request, admission,
/// generation, invocation, and active/recoverable state of the prelaunch record before any
/// reconciliation status transition (P1-2, P1-4).
fn validate_request_claim_ownership(
    admission_id: &str,
    owner_request_id: &str,
    prelaunch: &Value,
    req_claim: &Value,
    is_v2: bool,
) -> CoreResult<()> {
    let claim_id = req_claim.get("id").and_then(Value::as_str).unwrap_or("");
    if !claim_id.is_empty() && claim_id != owner_request_id {
        return Err(CoreError::Validation(format!(
            "execution_request_claim_mismatch: execution_request_claim id '{claim_id}' disagrees with key '{owner_request_id}'"
        )));
    }
    if is_v2 && claim_id != owner_request_id {
        return Err(CoreError::Validation(format!(
            "execution_request_claim_mismatch: v2 execution_request_claim missing matching id '{owner_request_id}'"
        )));
    }
    if is_v2 {
        let claim_req_id = req_claim
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if claim_req_id != owner_request_id {
            return Err(CoreError::Validation(format!(
                "execution_request_claim_mismatch: v2 execution_request_claim request_id '{claim_req_id}' disagrees with '{owner_request_id}'"
            )));
        }
    }
    let claim_adm = req_claim
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if claim_adm != admission_id {
        return Err(CoreError::Validation(format!(
            "execution_request_claim_mismatch: execution_request_claim admission_id '{claim_adm}' disagrees with '{admission_id}'"
        )));
    }
    let pre_gen_opt = prelaunch
        .get("generation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if is_v2 && pre_gen_opt.is_none() {
        return Err(CoreError::Validation(format!(
            "execution_request_claim_mismatch: v2 prelaunch for '{admission_id}' missing required generation_id"
        )));
    }
    if let Some(pre_gen) = pre_gen_opt {
        let claim_gen = req_claim
            .get("generation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if claim_gen != pre_gen {
            return Err(CoreError::Validation(format!(
                "execution_request_claim_mismatch: execution_request_claim generation_id '{claim_gen}' disagrees with prelaunch '{pre_gen}'"
            )));
        }
    }
    let pre_inv_opt = prelaunch
        .get("invocation_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if is_v2 && pre_inv_opt.is_none() {
        return Err(CoreError::Validation(format!(
            "execution_request_claim_mismatch: v2 prelaunch for '{admission_id}' missing required invocation_digest"
        )));
    }
    if let Some(pre_inv) = pre_inv_opt {
        let claim_inv = req_claim
            .get("invocation_digest")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if claim_inv != pre_inv {
            return Err(CoreError::Validation(format!(
                "execution_request_claim_mismatch: execution_request_claim invocation_digest '{claim_inv}' disagrees with prelaunch '{pre_inv}'"
            )));
        }
    }
    if is_v2 {
        let claim_status = req_claim
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !matches!(claim_status, "active" | "recovery_required") {
            return Err(CoreError::Validation(format!(
                "execution_request_claim_state_invalid: v2 execution_request_claim '{owner_request_id}' has non-recoverable status '{claim_status}'"
            )));
        }
    }
    Ok(())
}

/// Finds the original committed `execution_prelaunch` record and its event revision in the
/// immutable event log for `(admission_id, generation_id)` (P1-1, P1-2).
pub(crate) fn find_committed_prelaunch_event_record<'a>(
    events: &'a [crate::store::StoreEvent],
    admission_id: &str,
    generation_id: Option<&str>,
) -> (Option<(&'a Value, u64)>, bool) {
    let mut saw_any_for_admission = false;
    for ev in events.iter().rev() {
        if ev.operation != "execution.prelaunch" {
            continue;
        }
        for ch in &ev.changes {
            if ch.kind == "execution_prelaunch" && ch.key == admission_id {
                saw_any_for_admission = true;
                match generation_id {
                    Some(gen_id) => {
                        if ch
                            .value
                            .get("generation_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            == Some(gen_id)
                        {
                            return (Some((&ch.value, ev.revision)), true);
                        }
                    }
                    None => return (Some((&ch.value, ev.revision)), true),
                }
            }
        }
    }
    (None, saw_any_for_admission)
}

/// Validates a v2 prelaunch record's prospective plan/cycle projection against:
/// 1. explicit non-null `prospective_requirements_source` (`"plan"` or `"cycle"`),
/// 2. original committed `execution.prelaunch` event for `(admission_id, generation_id)`,
/// 3. launch-time governing-plan precedence via `resolve_committed_cycle_plan` and
///    `compute_prospective_requirements_from_sources` (preventing cycle-over-plan substitution),
/// 4. digest-verified plan or cycle projection and exact derived requirement lists (P1-1, P1-2).
pub(crate) fn validate_prospective_prelaunch_consistency(
    admission_id: &str,
    cycle_id: &str,
    prelaunch: &Value,
    plans: &BTreeMap<String, Value>,
    admissions: &BTreeMap<String, Value>,
    cycle_opt: Option<&Value>,
    events: &[crate::store::StoreEvent],
) -> CoreResult<()> {
    if prelaunch
        .get("prospective_plan_pinned")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(CoreError::Validation(format!(
            "prospective_requirements_invalid: v2 prelaunch for '{admission_id}' is missing prospective_plan_pinned: true"
        )));
    }
    let src = prelaunch
        .get("prospective_requirements_source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| matches!(*s, "plan" | "cycle"))
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "prospective_requirements_invalid: v2 prelaunch for '{admission_id}' must carry non-null prospective_requirements_source ('plan' or 'cycle')"
            ))
        })?;
    let gen_id = prelaunch
        .get("generation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (committed_opt, saw_any_event) =
        find_committed_prelaunch_event_record(events, admission_id, gen_id);
    if let Some((committed, _)) = committed_opt {
        for field in [
            "prospective_plan_pinned",
            "prospective_plan_id",
            "prospective_plan_digest",
            "prospective_requirements_source",
            "prospective_cycle_requirements_projection",
            "prospective_cycle_requirements_digest",
            "prospective_validation_requirement_ids",
            "prospective_non_validation_requirement_ids",
        ] {
            if prelaunch.get(field) != committed.get(field) {
                return Err(CoreError::Validation(format!(
                    "prospective_requirements_mismatch: prelaunch field '{field}' for '{admission_id}' disagrees with original committed execution.prelaunch event"
                )));
            }
        }
    } else if saw_any_event {
        return Err(CoreError::Validation(format!(
            "prospective_requirements_mismatch: prelaunch generation for '{admission_id}' has no matching committed execution.prelaunch event"
        )));
    }

    let parse_req_list = |field: &str| -> CoreResult<Vec<String>> {
        let arr = prelaunch
            .get(field)
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "prospective_requirements_invalid: prelaunch for '{admission_id}' missing array '{field}'"
                ))
            })?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "prospective_requirements_invalid: prelaunch '{field}' contains invalid entry"
                    ))
                })?;
            out.push(s.to_string());
        }
        Ok(out)
    };
    let rec_val = parse_req_list("prospective_validation_requirement_ids")?;
    let rec_non_val = parse_req_list("prospective_non_validation_requirement_ids")?;

    let p_plan_id = prelaunch
        .get("prospective_plan_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let p_plan_dig = prelaunch
        .get("prospective_plan_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // P1-1 / P1-2: Reconstruct launch-time governing `cycle_plan` and `cycle` state directly from
    // committed store events through `prelaunch_rev` (never trusting caller-supplied
    // `recorded_revision` payload fields), then enforce the exact launch-time precedence contract.
    if let Some(adm_val) = admissions.get(admission_id) {
        let (plans_at_launch, cycle_at_launch): (BTreeMap<String, Value>, Option<Value>) =
            match committed_opt {
                Some((_, prelaunch_rev)) => {
                    let mut reconstructed_plans = BTreeMap::new();
                    let mut reconstructed_cycle: Option<Value> = None;
                    for ev in events {
                        if ev.revision > prelaunch_rev {
                            continue;
                        }
                        for ch in &ev.changes {
                            if ch.kind == "cycle_plan" {
                                reconstructed_plans.insert(ch.key.clone(), ch.value.clone());
                            } else if ch.kind == "cycle" && ch.key == cycle_id {
                                reconstructed_cycle = Some(ch.value.clone());
                            }
                        }
                    }
                    (reconstructed_plans, reconstructed_cycle)
                }
                None => (plans.clone(), None),
            };
        let expected_gov_plan =
            resolve_committed_cycle_plan(&plans_at_launch, adm_val, cycle_id, admission_id)?;
        let expected_snapshot = crate::research::compute_prospective_requirements_from_sources(
            expected_gov_plan.as_ref().map(|(_, pval)| pval),
            cycle_at_launch.as_ref().or(cycle_opt),
        )?;
        if src != expected_snapshot.source {
            return Err(CoreError::Validation(format!(
                "prospective_requirements_mismatch: prelaunch prospective_requirements_source '{src}' disagrees with launch-authoritative source '{}' for admission '{admission_id}'",
                expected_snapshot.source
            )));
        }
        match expected_gov_plan {
            Some((ref exp_pid, ref exp_pval)) => {
                let exp_pdig = compute_canonical_digest(exp_pval)?;
                if p_plan_id != Some(exp_pid.as_str()) || p_plan_dig != Some(exp_pdig.as_str()) {
                    return Err(CoreError::Validation(format!(
                        "prospective_requirements_mismatch: prelaunch pinned plan ({p_plan_id:?}, {p_plan_dig:?}) disagrees with governing cycle_plan '{exp_pid}' ('{exp_pdig}')"
                    )));
                }
            }
            None => {
                if p_plan_id.is_some() || p_plan_dig.is_some() {
                    return Err(CoreError::Validation(format!(
                        "prospective_requirements_mismatch: prelaunch for '{admission_id}' pins a plan when no governing cycle_plan existed at launch"
                    )));
                }
            }
        }
    }

    if let Some(pid) = p_plan_id {
        let expected_dig = p_plan_dig.ok_or_else(|| {
            CoreError::Validation(format!(
                "prospective_requirements_invalid: prelaunch for '{admission_id}' sets prospective_plan_id without prospective_plan_digest"
            ))
        })?;
        let plan_val = plans.get(pid).ok_or_else(|| {
            CoreError::Validation(format!(
                "cycle_plan_missing: prelaunch for '{admission_id}' references unknown cycle_plan '{pid}'"
            ))
        })?;
        let actual_dig = compute_canonical_digest(plan_val)?;
        if actual_dig != expected_dig {
            return Err(CoreError::Validation(format!(
                "prospective_requirements_mismatch: cycle_plan '{pid}' digest '{actual_dig}' disagrees with pinned '{expected_dig}'"
            )));
        }
        validate_plan_matches_admission(pid, plan_val, cycle_id, admission_id)?;
        if let Some(adm_val) = admissions.get(admission_id) {
            if let Some(adm_pid) = adm_val
                .get("plan_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && adm_pid != pid
            {
                return Err(CoreError::Validation(format!(
                    "cycle_plan_mismatch: execution_admission '{admission_id}' binds plan_id '{adm_pid}', not '{pid}'"
                )));
            }
            if let Some(adm_pdig) = adm_val
                .get("plan_digest")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && adm_pdig != expected_dig
            {
                return Err(CoreError::Validation(format!(
                    "plan_digest_mismatch: execution_admission '{admission_id}' binds plan_digest '{adm_pdig}', not '{expected_dig}'"
                )));
            }
        }
        if src == "plan" {
            let (exp_val, exp_non_val) =
                crate::research::extract_prospective_plan_requirements(Some(plan_val), None);
            if rec_val != exp_val || rec_non_val != exp_non_val {
                return Err(CoreError::Validation(format!(
                    "prospective_requirements_mismatch: prelaunch requirement lists for '{admission_id}' disagree with authenticated cycle_plan '{pid}'"
                )));
            }
            if committed_opt.is_none() {
                return Err(CoreError::Validation(format!(
                    "prospective_prelaunch_event_missing: v2 execution_prelaunch for '{admission_id}' requires committed execution.prelaunch event provenance"
                )));
            }
            return Ok(());
        }
    } else if p_plan_dig.is_some() || src == "plan" {
        return Err(CoreError::Validation(format!(
            "prospective_requirements_invalid: prelaunch for '{admission_id}' has inconsistent prospective_plan_id / prospective_requirements_source '{src}'"
        )));
    }

    // src == "cycle"
    let proj = prelaunch
        .get("prospective_cycle_requirements_projection")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "prospective_requirements_invalid: prelaunch for '{admission_id}' is missing prospective_cycle_requirements_projection"
            ))
        })?;
    let dig = prelaunch
        .get("prospective_cycle_requirements_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "prospective_requirements_invalid: prelaunch for '{admission_id}' is missing prospective_cycle_requirements_digest"
            ))
        })?;
    let actual_dig = compute_canonical_digest(proj)?;
    if actual_dig != dig {
        return Err(CoreError::Validation(format!(
            "prospective_requirements_mismatch: prelaunch cycle projection digest '{actual_dig}' disagrees with '{dig}'"
        )));
    }
    let (exp_val, exp_non_val) =
        crate::research::extract_prospective_plan_requirements(None, Some(proj));
    if rec_val != exp_val || rec_non_val != exp_non_val {
        return Err(CoreError::Validation(format!(
            "prospective_requirements_mismatch: prelaunch requirement lists for '{admission_id}' disagree with authenticated cycle projection"
        )));
    }
    if committed_opt.is_none() {
        return Err(CoreError::Validation(format!(
            "prospective_prelaunch_event_missing: v2 execution_prelaunch for '{admission_id}' requires committed execution.prelaunch event provenance"
        )));
    }
    Ok(())
}

/// Shared snapshot/transaction-independent managed claim identity validator (P1-4)
/// invoked identically across launch, preview reconciliation, mutating reconciliation,
/// and live readiness.
pub(crate) fn validate_managed_recovery_claim_identity(
    admission_id: &str,
    binding_opt: Option<&Value>,
    admission_opt: Option<&Value>,
    prelaunch: &Value,
    protocol_version: u64,
    require_completed_exec_id: Option<&str>,
) -> CoreResult<Option<(ValidatedAdmissionBindingIdentity, String)>> {
    let is_v2 = protocol_version >= EXECUTION_PROTOCOL_VERSION_V2
        || binding_opt.is_some_and(|b| b.get("layout_version").is_some())
        || prelaunch.get("launch_supervision").is_some()
        || prelaunch.get("prospective_plan_pinned").is_some();
    match (binding_opt, admission_opt) {
        (Some(rec_binding), Some(rec_adm)) => {
            let identity = validate_managed_admission_binding_identity(
                admission_id,
                rec_binding,
                rec_adm,
                is_v2,
            )?;
            let run_id = validate_managed_prelaunch_identity(
                &identity,
                prelaunch,
                is_v2,
                require_completed_exec_id,
            )?;
            Ok(Some((identity, run_id)))
        }
        _ if is_v2 => Err(CoreError::Validation(format!(
            "admission_missing: v2 terminal recovery for '{admission_id}' requires committed execution_binding and execution_admission"
        ))),
        _ => Ok(None),
    }
}

/// Shared typed identity validator for `execution_admission` and `execution_binding` (P1-4),
/// reused across launch claim, terminal recovery, live gate readiness, and assessment eligibility.
pub(crate) fn validate_managed_admission_binding_identity(
    admission_id: &str,
    binding: &Value,
    admission: &Value,
    require_binding_id: bool,
) -> CoreResult<ValidatedAdmissionBindingIdentity> {
    if binding
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some(admission_id)
    {
        return Err(CoreError::Validation(format!(
            "binding_admission_mismatch: execution_binding admission_id for '{admission_id}' disagrees with store key"
        )));
    }
    if let Some(bid) = binding.get("id").filter(|v| !v.is_null()) {
        if bid.as_str().map(str::trim) != Some(admission_id) {
            return Err(CoreError::Validation(format!(
                "binding_admission_mismatch: execution_binding id for '{admission_id}' disagrees with store key"
            )));
        }
    } else if require_binding_id {
        return Err(CoreError::Validation(format!(
            "binding_admission_mismatch: execution_binding for '{admission_id}' is missing id"
        )));
    }
    let cycle_id = binding
        .get("cycle_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "binding_cycle_missing: execution_binding for '{admission_id}' is missing cycle_id"
            ))
        })?;
    let binding_digest = verify_execution_binding_digest(binding)?;
    if admission.get("id").and_then(Value::as_str).map(str::trim) != Some(admission_id)
        || admission
            .get("admission_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(admission_id)
    {
        return Err(CoreError::Validation(format!(
            "admission_identity_mismatch: execution_admission for '{admission_id}' has mismatched id/admission_id"
        )));
    }
    if admission
        .get("cycle_id")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some(cycle_id)
    {
        return Err(CoreError::Validation(format!(
            "admission_cycle_mismatch: execution_admission cycle_id for '{admission_id}' disagrees with binding cycle_id '{cycle_id}'"
        )));
    }
    let adm_digest = admission
        .get("binding_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "admission_binding_mismatch: execution_admission for '{admission_id}' is missing binding_digest"
            ))
        })?;
    if adm_digest != binding_digest {
        return Err(CoreError::Validation(format!(
            "admission_binding_mismatch: execution_admission binding_digest for '{admission_id}' disagrees with binding"
        )));
    }
    Ok(ValidatedAdmissionBindingIdentity {
        admission_id: admission_id.to_string(),
        cycle_id: cycle_id.to_string(),
        binding_digest,
    })
}

/// Shared typed identity validator for `execution_prelaunch` against its validated admission and
/// binding identity (P1-4). When `require_completed_exec_id` is `Some(exec_id)`, also enforces
/// completed prelaunch state and canonical `execution_id == format!("launched-{run_id}")`.
pub(crate) fn validate_managed_prelaunch_identity(
    expected: &ValidatedAdmissionBindingIdentity,
    prelaunch: &Value,
    is_v2: bool,
    require_completed_exec_id: Option<&str>,
) -> CoreResult<String> {
    if prelaunch.get("id").and_then(Value::as_str).map(str::trim)
        != Some(expected.admission_id.as_str())
        || prelaunch
            .get("admission_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(expected.admission_id.as_str())
    {
        return Err(CoreError::Validation(format!(
            "prelaunch_identity_mismatch: execution_prelaunch for '{}' has mismatched id/admission_id",
            expected.admission_id
        )));
    }
    if prelaunch
        .get("binding_digest")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some(expected.binding_digest.as_str())
    {
        return Err(CoreError::Validation(format!(
            "prelaunch_binding_mismatch: execution_prelaunch binding_digest for '{}' disagrees with binding",
            expected.admission_id
        )));
    }
    let run_id = prelaunch
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "prelaunch_identity_mismatch: execution_prelaunch for '{}' is missing run_id",
                expected.admission_id
            ))
        })?;
    if let Some(pre_cycle) = prelaunch.get("cycle_id").filter(|v| !v.is_null()) {
        if pre_cycle.as_str().map(str::trim) != Some(expected.cycle_id.as_str()) {
            return Err(CoreError::Validation(format!(
                "prelaunch_cycle_mismatch: execution_prelaunch cycle_id for '{}' disagrees with binding cycle_id '{}'",
                expected.admission_id, expected.cycle_id
            )));
        }
    } else if is_v2 {
        return Err(CoreError::Validation(format!(
            "prelaunch_cycle_mismatch: v2 execution_prelaunch for '{}' is missing cycle_id",
            expected.admission_id
        )));
    }
    if is_v2 {
        if prelaunch
            .get("generation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            return Err(CoreError::Validation(format!(
                "prelaunch_identity_mismatch: v2 execution_prelaunch for '{}' is missing generation_id",
                expected.admission_id
            )));
        }
        if let Some(expected_exec_id) = require_completed_exec_id {
            let canonical_exec_id = format!("launched-{run_id}");
            if expected_exec_id != canonical_exec_id {
                return Err(CoreError::Validation(format!(
                    "execution_identity_mismatch: expected execution_id '{expected_exec_id}' disagrees with canonical '{canonical_exec_id}'"
                )));
            }
            if prelaunch
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some("completed")
            {
                return Err(CoreError::Validation(format!(
                    "prelaunch_status_invalid: completed execution '{}' requires execution_prelaunch.status == 'completed'",
                    expected.admission_id
                )));
            }
            if prelaunch
                .get("execution_id")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(canonical_exec_id.as_str())
            {
                return Err(CoreError::Validation(format!(
                    "prelaunch_execution_mismatch: execution_prelaunch.execution_id for '{}' disagrees with canonical '{canonical_exec_id}'",
                    expected.admission_id
                )));
            }
        }
    }
    Ok(run_id.to_string())
}

pub fn reconcile_experiment_run(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    reconcile_experiment_run_with_publish_hook(
        workspace,
        payload,
        expected_revision,
        request_id,
        None,
    )
}

pub fn reconcile_experiment_run_with_publish_hook(
    workspace: &Path,
    payload: Value,
    expected_revision: u64,
    request_id: &str,
    on_before_publish: Option<&ReconcilePublishHook<'_>>,
) -> CoreResult<Value> {
    let obj = payload.as_object().ok_or_else(|| {
        CoreError::Validation("reconcile-run payload must be a JSON object".into())
    })?;
    let admission_id = obj
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Validation("missing or empty string field 'admission_id'".into())
        })?
        .to_string();
    validate_identifier_token("admission_id", &admission_id)?;
    let confirm = parse_reconcile_termination_confirmation(obj)?;
    let reason = obj
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("reconciled interrupted execution claim")
        .to_string();

    let store = ResearchStore::open(workspace, false)?;
    // Acquire exclusive per-admission worker lock BEFORE touching prelaunch state (P0-1):
    // guarantees reconciliation can never release an active running worker.
    let _admission_lock = try_acquire_admission_lock(workspace, &admission_id)?.ok_or_else(|| {
        CoreError::Validation(format!(
            "execution_in_progress: cannot reconcile admission '{admission_id}' while an active worker holds its execution lock"
        ))
    })?;
    let artifacts = store.build_artifact_store();

    store.mutate(
        "execution.reconcile",
        payload,
        expected_revision,
        request_id,
        |tx| {
            if let Some(obs) = tx.get_record("execution_observation", &admission_id) {
                return Ok(json!({
                    "admission_id": admission_id,
                    "status": "already_observed",
                    "observation": obs.clone(),
                }));
            }
            let existing = tx
                .get_record("execution_prelaunch", &admission_id)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "prelaunch_missing: no execution_prelaunch claim exists for admission '{admission_id}'"
                    ))
                })?
                .clone();

            let existing_status = existing
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("claimed");
            let binding_opt = tx.get_record("execution_binding", &admission_id);
            let admission_opt = tx.get_record("execution_admission", &admission_id);
            let protocol_version =
                resolve_managed_prelaunch_protocol_version(&existing, binding_opt)?;
            let _ = validate_managed_recovery_claim_identity(
                &admission_id,
                binding_opt,
                admission_opt,
                &existing,
                protocol_version,
                None,
            )?;
            let has_pinned_receipt = existing
                .get("terminal_receipt")
                .is_some_and(|v| !v.is_null());
            let run_id = existing
                .get("run_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let owner_request_id = existing
                .get("request_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("")
                .to_string();
            let req_claim_opt = if owner_request_id.is_empty() {
                None
            } else {
                tx.get_record("execution_request_claim", &owner_request_id)
            };
            validate_managed_reconcile_request_claim(
                &admission_id,
                &existing,
                req_claim_opt,
                protocol_version,
            )?;

            let run_dir = if run_id.is_empty() {
                None
            } else {
                verify_existing_confined_dir_chain(workspace, &["research", "runs", &run_id])?
            };
            let launch_supervision = existing.get("launch_supervision").and_then(Value::as_str);
            let dir_state = match run_dir {
                Some(ref rdir) => {
                    inspect_interrupted_run_dir(rdir, protocol_version, launch_supervision)?
                }
                None => InterruptedRunDirState::default_claimed(),
            };
            let recovery = classify_reconcile_recovery(
                existing_status,
                protocol_version,
                has_pinned_receipt,
                dir_state,
            );

            // Run liveness check BEFORE accepting any unsealed terminal evidence (P0-1, P1-5).
            if !recovery.is_sealed_terminal {
                let liveness_ident =
                    read_spawn_marker_identity(run_dir.as_deref(), &existing, protocol_version)?;
                if let Some(ident) = liveness_ident.liveness_target()
                    && is_spawned_process_alive(ident)?
                {
                    return Err(CoreError::Validation(format!(
                        "execution_in_progress: cannot reconcile admission '{admission_id}' while spawned child process {} is still running",
                        ident.pid
                    )));
                }
            }

            if recovery.can_recover_terminal {
                let rdir = run_dir.as_ref().ok_or_else(|| {
                    CoreError::Validation(
                        "execution_terminal_evidence_invalid: missing run directory for terminal recovery".into(),
                    )
                })?;
                // Validate full terminal evidence via the exact same validator used by normal finalization (P0-2, P1-A).
                // On validation failure, refuse recovery and never mark the claim 'reconciled'.
                let plans = tx.list_kind("cycle_plan");
                let admissions = tx.list_kind("execution_admission");
                let cycle_id_opt = existing
                    .get("cycle_id")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        binding_opt
                            .and_then(|b| b.get("cycle_id"))
                            .and_then(Value::as_str)
                    });
                let cycle_opt = cycle_id_opt.and_then(|cid| tx.get_record("cycle", cid));
                let verified = verify_and_build_execution_finalization(
                    rdir,
                    &existing,
                    &FinalizationStoreContext {
                        artifacts: &artifacts,
                        allow_cas_write: true,
                        protocol_version,
                        plans: &plans,
                        admissions: &admissions,
                        cycle_opt,
                        events: tx.events(),
                    },
                )?;
                if verified.terminal_missing_on_disk {
                    write_confined_new_json_file_with_hook(
                        workspace,
                        &["research", "runs", &run_id],
                        "terminal.json",
                        &verified.terminal_doc,
                        on_before_publish,
                    )?;
                }
                if verified.summary_missing_on_disk {
                    write_confined_new_json_file_with_hook(
                        workspace,
                        &["research", "runs", &run_id],
                        "summary.json",
                        &verified.summary_doc,
                        on_before_publish,
                    )?;
                }
                let mut completed = existing.as_object().cloned().unwrap_or_default();
                completed.insert("status".into(), Value::String("completed".into()));
                completed.insert("execution_id".into(), Value::String(verified.exec_key.clone()));
                completed.insert("reconcile_reason".into(), Value::String(reason));
                completed.insert(
                    "evidence_standing".into(),
                    Value::String(verified.evidence_standing.into()),
                );
                completed.insert(
                    "authenticated_completion".into(),
                    Value::Bool(verified.authenticated_completion),
                );
                let mut exec_doc = verified.exec_doc;
                if let Some(map) = exec_doc.as_object_mut() {
                    map.insert("recovered_by_reconcile".into(), Value::Bool(true));
                }
                let mut obs_doc = verified.obs_doc;
                if let Some(map) = obs_doc.as_object_mut() {
                    map.insert("recovered_by_reconcile".into(), Value::Bool(true));
                }
                tx.put_record("execution", &verified.exec_key, exec_doc)?;
                tx.put_record("execution_observation", &admission_id, obs_doc)?;
                tx.put_record("execution_prelaunch", &admission_id, Value::Object(completed))?;
                if !owner_request_id.is_empty()
                    && let Some(req_claim) = tx
                        .get_record("execution_request_claim", &owner_request_id)
                        .cloned()
                    && let Some(mut req_map) = req_claim.as_object().cloned()
                {
                    req_map.insert("status".into(), Value::String("completed".into()));
                    tx.put_record(
                        "execution_request_claim",
                        &owner_request_id,
                        Value::Object(req_map),
                    )?;
                }
                let mut result_map = Map::new();
                result_map.insert("admission_id".into(), Value::String(admission_id));
                result_map.insert("status".into(), Value::String("recovered_terminal".into()));
                result_map.insert("execution_id".into(), Value::String(verified.exec_key));
                result_map.insert("summary".into(), verified.summary_doc);
                result_map.insert("terminal".into(), verified.terminal_doc);
                result_map.insert(
                    "evidence_standing".into(),
                    Value::String(verified.evidence_standing.into()),
                );
                result_map.insert(
                    "authenticated_completion".into(),
                    Value::Bool(verified.authenticated_completion),
                );
                if !verified.legacy_missing_outputs.is_empty() {
                    result_map.insert(
                        "legacy_missing_outputs".into(),
                        json!(verified.legacy_missing_outputs),
                    );
                }
                return Ok(Value::Object(result_map));
            }

            if recovery.was_spawned {
                let spawn_ident =
                    read_spawn_marker_identity(run_dir.as_deref(), &existing, protocol_version)?;
                if let Some(ident) = spawn_ident.liveness_target()
                    && is_spawned_process_alive(ident)?
                {
                    return Err(CoreError::Validation(format!(
                        "execution_in_progress: cannot reconcile admission '{admission_id}' while spawned child process {} is still running",
                        ident.pid
                    )));
                }
                let durable_pid = spawn_ident.durable.as_ref().map(|i| i.pid);
                if durable_pid.is_none() && confirm.confirm_terminated {
                    return Err(CoreError::Validation(format!(
                        "execution_ownership_unestablished: cannot release spawned execution for admission '{admission_id}' because durable generation process ownership (child_pid) was never established; record remains in recovery_required"
                    )));
                }
                if !confirm.confirm_terminated {
                    let mut blocked = existing.as_object().cloned().unwrap_or_default();
                    blocked.insert("status".into(), Value::String("recovery_required".into()));
                    blocked.insert("interrupted_stage".into(), Value::String("spawned".into()));
                    blocked.insert("reconcile_reason".into(), Value::String(reason));
                    // Never persist a marker-only PID into durable execution_prelaunch (P1-5).
                    if let Some(ref ident) = spawn_ident.durable {
                        blocked.insert("child_pid".into(), Value::from(ident.pid));
                        if let Some(ref st) = ident.start_time {
                            blocked.insert("child_start_time".into(), Value::String(st.clone()));
                        }
                    }
                    let blocked_val = Value::Object(blocked);
                    tx.put_record("execution_prelaunch", &admission_id, blocked_val.clone())?;
                    if !owner_request_id.is_empty()
                        && let Some(req_claim) = tx
                            .get_record("execution_request_claim", &owner_request_id)
                            .cloned()
                        && let Some(mut req_map) = req_claim.as_object().cloned()
                    {
                        req_map.insert("status".into(), Value::String("recovery_required".into()));
                        tx.put_record(
                            "execution_request_claim",
                            &owner_request_id,
                            Value::Object(req_map),
                        )?;
                    }
                    let mut out = json!({
                        "admission_id": admission_id,
                        "status": "recovery_required",
                        "interrupted_stage": "spawned",
                        "spawn_pid": durable_pid,
                        "ownership_established": durable_pid.is_some(),
                        "prelaunch": blocked_val,
                    });
                    if let Some(ref marker) = spawn_ident.marker_only
                        && let Some(map) = out.as_object_mut()
                    {
                        map.insert("marker_pid".into(), Value::from(marker.pid));
                    }
                    return Ok(out);
                }
            }

            let mut updated = existing.as_object().cloned().unwrap_or_default();
            updated.insert("status".into(), Value::String("reconciled".into()));
            updated.insert(
                "interrupted_stage".into(),
                Value::String(recovery.interrupted_stage.into()),
            );
            updated.insert("reconcile_reason".into(), Value::String(reason));
            if let Some(ref evidence) = confirm.termination_evidence {
                updated.insert("confirmed_terminated".into(), Value::Bool(true));
                updated.insert("termination_evidence".into(), Value::String(evidence.clone()));
            }
            let updated_val = Value::Object(updated);
            tx.put_record("execution_prelaunch", &admission_id, updated_val.clone())?;
            if !owner_request_id.is_empty()
                && let Some(req_claim) = tx
                    .get_record("execution_request_claim", &owner_request_id)
                    .cloned()
                && let Some(mut req_map) = req_claim.as_object().cloned()
            {
                req_map.insert("status".into(), Value::String("reconciled".into()));
                tx.put_record(
                    "execution_request_claim",
                    &owner_request_id,
                    Value::Object(req_map),
                )?;
            }
            Ok(json!({
                "admission_id": admission_id,
                "status": "reconciled",
                "interrupted_stage": recovery.interrupted_stage,
                "ownership_established": true,
                "prelaunch": updated_val,
            }))
        },
    )
}

fn format_stderr_tail(stderr_bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr_bytes);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= STDERR_TAIL_MAX_CHARS {
        text.into_owned()
    } else {
        chars[chars.len() - STDERR_TAIL_MAX_CHARS..]
            .iter()
            .collect()
    }
}

fn build_runtime_json() -> Value {
    json!({
        "kind": "exactory-rust",
        "version": CLI_VERSION_STR,
    })
}

fn write_canonical_json_file(path: &Path, value: &Value, is_writable: bool) -> CoreResult<String> {
    let canonical = encode_canonical_json(value)?;
    write_atomic_bytes(path, canonical.as_bytes(), is_writable)?;
    Ok(compute_sha256_hex(canonical.as_bytes()))
}

fn create_exclusive_private_file(path: &Path, bytes: &[u8]) -> CoreResult<bool> {
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, Mode, OFlags, fsync, linkat, openat, unlinkat};
        use rustix::io::Errno;
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        // P1-7: Write and sync a private sibling temp file, then publish via atomic no-replace
        // linkat so an interrupted write can never leave an empty or partial marker at `path`.
        let parent = path
            .parent()
            .ok_or_else(|| CoreError::Usage(format!("invalid marker path: {}", path.display())))?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| CoreError::Usage(format!("invalid marker name: {}", path.display())))?;
        let dir_fd = openat(
            rustix::fs::CWD,
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| {
            CoreError::Validation(format!(
                "unsafe_run_directory: marker parent '{}' is not a confined directory: {err}",
                parent.display()
            ))
        })?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        hasher.write_u128(nanos);
        let tmp_name = format!(
            ".{file_name}.tmp-{}-{:016x}",
            std::process::id(),
            hasher.finish()
        );
        let tmp_fd = openat(
            &dir_fd,
            tmp_name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|err| {
            CoreError::format_io(path, io::Error::from_raw_os_error(err.raw_os_error()))
        })?;
        let write_res: CoreResult<()> = (|| {
            let mut file = File::from(tmp_fd);
            file.write_all(bytes)
                .map_err(|e| CoreError::format_io(path, e))?;
            file.sync_all().map_err(|e| CoreError::format_io(path, e))?;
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
            file_name,
            AtFlags::empty(),
        );
        let _ = unlinkat(&dir_fd, tmp_name.as_str(), AtFlags::empty());
        match link_res {
            Ok(()) => {
                let _ = fsync(&dir_fd);
                Ok(true)
            }
            Err(Errno::EXIST) => Ok(false),
            Err(err) => Err(CoreError::format_io(
                path,
                io::Error::from_raw_os_error(err.raw_os_error()),
            )),
        }
    }
    #[cfg(not(unix))]
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        match opts.open(path) {
            Ok(mut file) => {
                file.write_all(bytes)
                    .map_err(|e| CoreError::format_io(path, e))?;
                file.sync_all().map_err(|e| CoreError::format_io(path, e))?;
                Ok(true)
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(err) => Err(CoreError::format_io(path, err)),
        }
    }
}

pub fn parse_run_binding_request(payload: Value) -> CoreResult<RunBindingRequest> {
    serde_json::from_value(payload)
        .map_err(|e| CoreError::Validation(format!("invalid run binding JSON: {e}")))
}

pub fn bind_experiment_run(
    workspace: &Path,
    binding: &RunBindingInput,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    let req = RunBindingRequest::from(binding);
    bind_experiment_run_request(workspace, &req, expected_revision, request_id, false)
}

pub fn bind_experiment_run_request(
    workspace: &Path,
    binding: &RunBindingRequest,
    expected_revision: u64,
    request_id: &str,
    is_check_only: bool,
) -> CoreResult<Value> {
    validate_identifier_token("admission_id", &binding.admission_id)?;
    if let Some(ref cycle_id) = binding.cycle_id {
        validate_identifier_token("cycle_id", cycle_id)?;
    }
    let _ = validate_positive_timeout(binding.timeout_seconds)?;
    let backend = validate_execution_backend(&binding.backend)?;
    if let Some(ref unit) = binding.usage_unit
        && unit.trim().is_empty()
    {
        return Err(CoreError::Validation(
            "usage_unit must not be empty when supplied".into(),
        ));
    }

    let (script_abs, script_rel, stem) = resolve_experiment_script(workspace, &binding.script)?;
    let script_bytes = read_regular_file(&script_abs)?;
    let program_sha256 = compute_sha256_hex(&script_bytes);

    let mut norm_inputs = Vec::with_capacity(binding.inputs.len());
    let mut staged_inputs_manifest = Vec::with_capacity(binding.inputs.len());
    let mut input_digests = BTreeMap::new();
    let mut staged_paths: Vec<String> = vec![script_rel.clone()];
    for raw_in in &binding.inputs {
        let (rel, abs) = resolve_input_file_for_staging(workspace, raw_in)?;
        let staged_rel = resolve_staged_input_rel(&rel).to_string();
        if paths_collide_in_stage_tree(&script_rel, &staged_rel)
            || paths_collide_in_stage_tree(&script_rel, &rel)
        {
            return Err(CoreError::Validation(format!(
                "staging_collision: input '{rel}' collides with experiment script '{script_rel}'"
            )));
        }
        if staged_paths
            .iter()
            .skip(1)
            .any(|existing| paths_collide_in_stage_tree(existing, &staged_rel))
        {
            return Err(CoreError::Validation(format!(
                "staging_collision: duplicate or overlapping input path '{rel}'"
            )));
        }
        let bytes = read_regular_file(&abs)?;
        let sha = compute_sha256_hex(&bytes);
        input_digests.insert(rel.clone(), sha.clone());
        staged_inputs_manifest.push(json!({
            "source": rel,
            "stage_rel": staged_rel,
            "sha256": sha,
        }));
        staged_paths.push(staged_rel);
        norm_inputs.push(rel);
    }

    let (norm_outputs, norm_output_specs) = normalize_run_outputs(
        binding.declared_outputs.as_deref(),
        binding.outputs.as_deref(),
    )?;

    let norm_metric_output = match &binding.metric_output {
        Some(raw) => Some(normalize_safe_rel_path("metric_output", raw, false)?),
        None => None,
    };

    // Enforce combined namespace separation: no declared output, metric_output, or implicit fallback metric path
    // (`results/{stem}.json`) may collide with staged script, inputs, or conflicting output paths (P0-B).
    validate_staging_and_output_namespaces(
        &staged_paths,
        &norm_outputs,
        norm_metric_output.as_deref(),
        &stem,
    )?;

    let build_records = |existing_admission: Option<&Value>,
                         cycle_plans: &BTreeMap<String, Value>|
     -> CoreResult<(Value, Value, Value)> {
        let existing_cycle = existing_admission
            .and_then(|rec| rec.get("cycle_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let resolved_cycle = match (existing_cycle, binding.cycle_id.as_deref()) {
            (Some(adm_cycle), None) => adm_cycle.to_string(),
            (Some(adm_cycle), Some(req_cycle)) => {
                if adm_cycle != req_cycle {
                    return Err(CoreError::Validation(format!(
                        "cycle_id_mismatch: bind-run cycle_id '{req_cycle}' differs from execution_admission cycle_id '{adm_cycle}'"
                    )));
                }
                req_cycle.to_string()
            }
            (None, Some(req_cycle)) => req_cycle.to_string(),
            (None, None) => {
                return Err(CoreError::Validation(format!(
                    "missing_cycle_id: bind-run requires 'cycle_id' when execution_admission '{}' does not exist",
                    binding.admission_id
                )));
            }
        };
        validate_identifier_token("cycle_id", &resolved_cycle)?;

        let verified_cmd = if let Some(adm) = existing_admission {
            verify_binding_against_admission(
                &BindingVerificationContext {
                    workspace,
                    admission_id: &binding.admission_id,
                    cycle_id: &resolved_cycle,
                    script_rel: &script_rel,
                    backend,
                    program_sha256: &program_sha256,
                    seed: binding.seed,
                    interpreter: binding.interpreter.as_deref(),
                    extra_args: binding.args.as_deref(),
                    bound_input_digests: Some(&input_digests),
                },
                adm,
                cycle_plans,
            )?
        } else {
            let resolved_plan = resolve_committed_cycle_plan(
                cycle_plans,
                &json!({}),
                &resolved_cycle,
                &binding.admission_id,
            )?;
            VerifiedAdmissionCommand {
                resolved_plan_id: resolved_plan.map(|(pid, _)| pid),
                resolved_interpreter: binding
                    .interpreter
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                resolved_args: binding.args.clone().unwrap_or_default(),
            }
        };

        let mut binding_core = json!({
            "layout_version": BINDING_LAYOUT_VERSION_V2,
            "admission_id": binding.admission_id,
            "cycle_id": resolved_cycle,
            "script": script_rel,
            "backend": backend,
            "timeout_seconds": binding.timeout_seconds,
            "seed": binding.seed,
            "inputs": norm_inputs,
            "declared_outputs": norm_outputs,
            "metric_output": norm_metric_output,
            "interpreter": verified_cmd.resolved_interpreter,
            "program_sha256": program_sha256,
        });
        if let Some(obj) = binding_core.as_object_mut() {
            if !verified_cmd.resolved_args.is_empty() {
                obj.insert("args".into(), json!(verified_cmd.resolved_args));
            }
            if let Some(ref plan_id) = verified_cmd.resolved_plan_id {
                obj.insert("plan_id".into(), Value::String(plan_id.clone()));
            }
            if !input_digests.is_empty() {
                obj.insert("input_digests".into(), json!(input_digests));
                obj.insert(
                    "staged_inputs".into(),
                    Value::Array(staged_inputs_manifest.clone()),
                );
            }
            if !norm_output_specs.is_empty() {
                obj.insert("outputs".into(), json!(norm_output_specs));
            }
            if let Some(ref unit) = binding.usage_unit {
                obj.insert("usage_unit".into(), Value::String(unit.trim().to_string()));
            }
        }
        let binding_digest = compute_canonical_digest(&binding_core)?;
        let mut binding_record = binding_core.clone();
        if let Some(obj) = binding_record.as_object_mut() {
            obj.insert("id".into(), Value::String(binding.admission_id.clone()));
            obj.insert(
                "binding_digest".into(),
                Value::String(binding_digest.clone()),
            );
        }

        // Preserve any pre-existing execution_admission fields (such as plan_digest, command, reserved_units).
        let mut admission_map = existing_admission
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        admission_map.insert("id".into(), Value::String(binding.admission_id.clone()));
        admission_map.insert(
            "admission_id".into(),
            Value::String(binding.admission_id.clone()),
        );
        admission_map.insert("cycle_id".into(), Value::String(resolved_cycle));
        admission_map.insert("script".into(), Value::String(script_rel.clone()));
        admission_map.insert("backend".into(), Value::String(backend.to_string()));
        admission_map.insert("binding_digest".into(), Value::String(binding_digest));
        if let Some(ref plan_id) = verified_cmd.resolved_plan_id {
            admission_map.insert("plan_id".into(), Value::String(plan_id.clone()));
        }

        Ok((binding_core, binding_record, Value::Object(admission_map)))
    };

    let store = ResearchStore::open(workspace, false)?;
    if is_check_only {
        let snap = store.load_snapshot()?;
        if snap.revision != expected_revision {
            return Err(CoreError::Validation(format!(
                "stale_revision: expected revision {expected_revision}, current revision is {}",
                snap.revision
            )));
        }
        if snap
            .get_record("execution_prelaunch", &binding.admission_id)
            .is_some()
            || snap
                .get_record("execution_observation", &binding.admission_id)
                .is_some()
        {
            return Err(CoreError::Validation(format!(
                "admission_already_claimed: admission '{}' cannot be rebound after launch",
                binding.admission_id
            )));
        }
        let existing_adm = snap.get_record("execution_admission", &binding.admission_id);
        let cycle_plans = snap.list_kind("cycle_plan");
        let (core, binding_record, _adm) = build_records(existing_adm, &cycle_plans)?;
        if !request_id.starts_with("__check") {
            let _ = store.read_committed_request_checked(request_id, "execution.bind", &core)?;
        }
        return Ok(json!({
            "valid": true,
            "check_only": true,
            "operation": "research bind-run",
            "preview": binding_record,
        }));
    }

    let snap = store.load_snapshot()?;
    let snap_adm = snap.get_record("execution_admission", &binding.admission_id);
    let snap_plans = snap.list_kind("cycle_plan");
    let (pre_core, _, _) = build_records(snap_adm, &snap_plans)?;
    store.mutate(
        "execution.bind",
        pre_core,
        expected_revision,
        request_id,
        |tx| {
            if tx
                .get_record("execution_prelaunch", &binding.admission_id)
                .is_some()
                || tx
                    .get_record("execution_observation", &binding.admission_id)
                    .is_some()
            {
                return Err(CoreError::Validation(format!(
                    "admission_already_claimed: admission '{}' cannot be rebound after launch",
                    binding.admission_id
                )));
            }
            let existing_adm = tx.get_record("execution_admission", &binding.admission_id);
            let tx_plans = tx.list_kind("cycle_plan");
            let (_core, binding_record, admission_record) = build_records(existing_adm, &tx_plans)?;
            tx.put_record(
                "execution_admission",
                &binding.admission_id,
                admission_record,
            )?;
            tx.put_record(
                "execution_binding",
                &binding.admission_id,
                binding_record.clone(),
            )?;
            Ok(binding_record)
        },
    )
}

struct ObserveReceiptLookupContext<'a> {
    store: &'a ResearchStore,
    snapshot: &'a StoreSnapshot,
    options: &'a RunExperimentOptions,
    binding: &'a RunBindingInput,
    binding_digest: &'a str,
    binding_program_sha256: &'a str,
    binding_is_layout_v2: bool,
    normalized_opt_script: &'a str,
    backend: &'a str,
    observe_req: &'a str,
    invocation_identity: &'a Value,
}

fn read_committed_execution_observe_result(
    ctx: &ObserveReceiptLookupContext<'_>,
) -> CoreResult<Option<Value>> {
    match ctx.store.read_committed_request_checked(
        ctx.observe_req,
        "execution.observe",
        ctx.invocation_identity,
    ) {
        Ok(Some(committed)) => Ok(committed.get("result").cloned()),
        Ok(None) => Ok(None),
        Err(err) => {
            if !err.to_string().starts_with("request_id_conflict:") {
                return Err(err);
            }
            // Genuine 0.95.0 stores committed `execution.observe` with a 2-field payload
            // `{"admission_id", "run_id"}` where `run_id = digest({"admission_id"})`.
            // Accept that historical receipt ONLY when the original committed `execution.prelaunch`
            // and `execution.observe` events bind the EXACT same immutable execution identity
            // (`binding_digest`, `program_sha256`, `cycle_id`, script, backend, timeout, seed)
            // as the current binding and caller invocation (P1-F, P1-D).
            let legacy_run_id =
                compute_canonical_digest(&json!({"admission_id": ctx.options.admission_id}))?;
            let legacy_payload = json!({
                "admission_id": ctx.options.admission_id,
                "run_id": legacy_run_id,
            });
            let Some(legacy_committed) = ctx
                .store
                .read_committed_request_checked(
                    ctx.observe_req,
                    "execution.observe",
                    &legacy_payload,
                )
                .ok()
                .flatten()
            else {
                return Err(err);
            };
            if ctx.binding_digest.is_empty() || ctx.binding_program_sha256.is_empty() {
                return Err(err);
            }
            let Some(observe_ev) =
                ctx.snapshot.events.iter().rev().find(|ev| {
                    ev.request_id == ctx.observe_req && ev.operation == "execution.observe"
                })
            else {
                return Err(err);
            };
            let legacy_exec_key = format!("launched-{legacy_run_id}");
            let Some(exec_rec) = observe_ev
                .changes
                .iter()
                .find(|ch| ch.kind == "execution" && ch.key == legacy_exec_key)
                .map(|ch| &ch.value)
            else {
                return Err(err);
            };
            let Some(obs_rec) = observe_ev
                .changes
                .iter()
                .find(|ch| ch.kind == "execution_observation" && ch.key == ctx.options.admission_id)
                .map(|ch| &ch.value)
            else {
                return Err(err);
            };
            let Some(prelaunch_rec) = ctx
                .snapshot
                .events
                .iter()
                .rev()
                .filter(|ev| {
                    ev.revision <= observe_ev.revision && ev.operation == "execution.prelaunch"
                })
                .find_map(|ev| {
                    ev.changes
                        .iter()
                        .find(|ch| {
                            ch.kind == "execution_prelaunch" && ch.key == ctx.options.admission_id
                        })
                        .map(|ch| &ch.value)
                })
            else {
                return Err(err);
            };
            let bound_script_rel = if ctx.binding_is_layout_v2 {
                ctx.binding.script.as_str()
            } else {
                ctx.binding
                    .script
                    .strip_prefix("experiment/")
                    .unwrap_or(&ctx.binding.script)
            };
            let caller_matches_binding = bound_script_rel == ctx.normalized_opt_script
                && ctx.binding.backend == ctx.backend
                && ctx.binding.timeout_seconds.to_bits() == ctx.options.timeout_seconds.to_bits()
                && ctx.binding.seed == ctx.options.seed;
            let Some(summary) = legacy_committed.get("result") else {
                return Err(err);
            };
            let obs_summary_matches = obs_rec.get("summary") == Some(summary)
                && obs_rec.get("execution_id").and_then(Value::as_str)
                    == Some(legacy_exec_key.as_str());
            let summary_matches = summary.get("admission_id").and_then(Value::as_str)
                == Some(ctx.options.admission_id.as_str())
                && summary.get("cycle_id").and_then(Value::as_str)
                    == Some(ctx.binding.cycle_id.as_str())
                && summary.get("program_sha256").and_then(Value::as_str)
                    == Some(ctx.binding_program_sha256)
                && summary.get("backend").and_then(Value::as_str) == Some(ctx.backend)
                && summary
                    .get("timeout_seconds")
                    .and_then(Value::as_f64)
                    .map(f64::to_bits)
                    == Some(ctx.options.timeout_seconds.to_bits())
                && summary.get("seed").and_then(Value::as_i64) == ctx.options.seed;
            let exec_matches = exec_rec.get("admission_id").and_then(Value::as_str)
                == Some(ctx.options.admission_id.as_str())
                && exec_rec.get("cycle_id").and_then(Value::as_str)
                    == Some(ctx.binding.cycle_id.as_str())
                && exec_rec.get("run_id").and_then(Value::as_str) == Some(legacy_run_id.as_str())
                && exec_rec
                    .pointer("/terminal/binding_digest")
                    .and_then(Value::as_str)
                    == Some(ctx.binding_digest)
                && exec_rec
                    .pointer("/terminal/backend")
                    .and_then(Value::as_str)
                    == Some(ctx.backend);
            let prelaunch_matches = prelaunch_rec.get("admission_id").and_then(Value::as_str)
                == Some(ctx.options.admission_id.as_str())
                && prelaunch_rec.get("run_id").and_then(Value::as_str)
                    == Some(legacy_run_id.as_str())
                && prelaunch_rec.get("binding_digest").and_then(Value::as_str)
                    == Some(ctx.binding_digest)
                && prelaunch_rec.get("program_sha256").and_then(Value::as_str)
                    == Some(ctx.binding_program_sha256)
                && prelaunch_rec.get("backend").and_then(Value::as_str) == Some(ctx.backend);
            if caller_matches_binding
                && obs_summary_matches
                && summary_matches
                && exec_matches
                && prelaunch_matches
            {
                return Ok(Some(summary.clone()));
            }
            Err(err)
        }
    }
}

pub async fn run_admitted_experiment(
    workspace: &Path,
    options: &RunExperimentOptions,
) -> CoreResult<Value> {
    validate_identifier_token("admission_id", &options.admission_id)?;
    let _ = validate_positive_timeout(options.timeout_seconds)?;
    let backend = validate_execution_backend(&options.backend)?;
    if options.stream_limit_bytes == 0 {
        return Err(CoreError::Usage(
            "stream_limit_bytes must be greater than zero".into(),
        ));
    }
    if options.request_id.trim().is_empty() || options.request_id != options.request_id.trim() {
        return Err(CoreError::Usage(
            "request_id must not be empty or contain surrounding whitespace".into(),
        ));
    }

    let store = ResearchStore::open(workspace, false)?;
    let snapshot = store.load_snapshot()?;
    let binding_val = match snapshot.get_record("execution_binding", &options.admission_id) {
        Some(val) => val.clone(),
        None => {
            if backend != "local" {
                return Err(CoreError::Usage(format!(
                    "unsupported_local_backend: `lab run` local executor supports only backend 'local' (got '{backend}')"
                )));
            }
            return Err(CoreError::Validation(format!(
                "execution_binding_missing: no binding for admission '{}'",
                options.admission_id
            )));
        }
    };
    let binding: RunBindingInput = serde_json::from_value(binding_val.clone()).map_err(|e| {
        CoreError::Validation(format!("invalid stored execution_binding record: {e}"))
    })?;
    // P1-5: Recompute and authenticate the canonical execution_binding digest immediately on load
    // (preserving authentic 0.95.0 and 0.95.1 bindings while refusing tampered bindings before
    // replay or launch).
    if binding_val.get("admission_id").and_then(Value::as_str)
        != Some(options.admission_id.as_str())
    {
        return Err(CoreError::Validation(format!(
            "binding_admission_mismatch: execution_binding admission_id does not match '{}'",
            options.admission_id
        )));
    }
    let binding_digest = verify_execution_binding_digest(&binding_val)?;
    let bound_args: Vec<String> = binding_val
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let binding_is_layout_v2 = binding_val
        .get("layout_version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v >= BINDING_LAYOUT_VERSION_V2);
    if let Some(bid) = binding_val.get("id").filter(|v| !v.is_null()) {
        if bid.as_str().map(str::trim) != Some(options.admission_id.as_str()) {
            return Err(CoreError::Validation(format!(
                "binding_admission_mismatch: execution_binding id does not match '{}'",
                options.admission_id
            )));
        }
    } else if binding_is_layout_v2 {
        return Err(CoreError::Validation(format!(
            "binding_admission_mismatch: v2 execution_binding for '{}' is missing id",
            options.admission_id
        )));
    }
    // Resolve replay identity deterministically from persisted binding before consulting live disk (P1-10).
    let normalized_opt_script = normalize_experiment_script_for_binding(
        workspace,
        &options.script,
        &binding.script,
        binding_is_layout_v2,
    )?;

    let invocation_identity = json!({
        "admission_id": options.admission_id,
        "binding_digest": binding_digest,
        "script": normalized_opt_script,
        "backend": backend,
        "timeout_seconds": options.timeout_seconds,
        "seed": options.seed,
        "stream_limit_bytes": options.stream_limit_bytes,
        "args": bound_args,
    });
    let invocation_digest = compute_canonical_digest(&invocation_identity)?;
    let binding_program_sha256 = binding_val
        .get("program_sha256")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let observe_req = format!("{}:observe", options.request_id);
    let observe_lookup = ObserveReceiptLookupContext {
        store: &store,
        snapshot: &snapshot,
        options,
        binding: &binding,
        binding_digest: &binding_digest,
        binding_program_sha256: &binding_program_sha256,
        binding_is_layout_v2,
        normalized_opt_script: &normalized_opt_script,
        backend,
        observe_req: &observe_req,
        invocation_identity: &invocation_identity,
    };

    // Inspect committed observation receipt BEFORE resolving live files on disk (P1-1, P1-F, P1-D),
    // verifying canonical v2 identity or genuine 0.95.0 legacy receipt + historical binding events.
    if let Some(summary) = read_committed_execution_observe_result(&observe_lookup)? {
        return Ok(summary);
    }
    if let Some(obs) = snapshot.get_record("execution_observation", &options.admission_id)
        && obs.get("request_id").and_then(Value::as_str) == Some(options.request_id.as_str())
        && obs.get("invocation_digest").and_then(Value::as_str) == Some(invocation_digest.as_str())
        && let Some(summary) = obs.get("summary")
    {
        return Ok(summary.clone());
    }
    // Check unsupported non-local backend AFTER committed receipt replay so historical
    // non-local receipts still replay cleanly while new non-local launches fail closed (P2-4).
    if backend != "local" {
        return Err(CoreError::Usage(format!(
            "unsupported_local_backend: `lab run` local executor supports only backend 'local' (got '{backend}')"
        )));
    }
    if let Some(req_claim) = snapshot.get_record("execution_request_claim", &options.request_id) {
        let claim_adm = req_claim
            .get("admission_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let claim_inv = req_claim
            .get("invocation_digest")
            .and_then(Value::as_str)
            .unwrap_or("");
        if claim_adm != options.admission_id || claim_inv != invocation_digest {
            return Err(CoreError::Validation(format!(
                "request_id_conflict: request_id '{}' is already reserved for admission '{claim_adm}' with a different canonical invocation",
                options.request_id
            )));
        }
    }

    // Acquire exclusive per-admission worker ownership lock held across staging, execution, and finalization (P0-1).
    let Some(_admission_lock) = try_acquire_admission_lock(workspace, &options.admission_id)?
    else {
        // Re-check once against a fresh snapshot in case the previous worker just committed.
        let fresh_snap = store.load_snapshot()?;
        let fresh_lookup = ObserveReceiptLookupContext {
            snapshot: &fresh_snap,
            ..observe_lookup
        };
        if let Some(summary) = read_committed_execution_observe_result(&fresh_lookup)? {
            return Ok(summary);
        }
        return Err(CoreError::Validation(format!(
            "execution_in_progress: admission '{}' is actively locked by a running worker",
            options.admission_id
        )));
    };

    if let Some(expected) = options.expected_revision
        && snapshot.revision != expected
    {
        return Err(CoreError::Validation(format!(
            "stale_revision: expected revision {expected}, current revision is {}",
            snapshot.revision
        )));
    }

    let (script_abs, script_rel, stem) = resolve_experiment_script(workspace, &options.script)?;
    let pinned_input_digests: BTreeMap<String, String> = binding_val
        .get("input_digests")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let output_specs: Vec<DeclaredOutputSpec> = binding_val
        .get("outputs")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let is_layout_v2 = binding_val
        .get("layout_version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v >= BINDING_LAYOUT_VERSION_V2);
    let bound_program_sha = binding_val
        .get("program_sha256")
        .and_then(Value::as_str)
        .unwrap_or("");

    let script_bytes = read_regular_file(&script_abs)?;
    let live_program_sha = compute_sha256_hex(&script_bytes);

    // Restrict historical `experiment/` stripping to layout_version < 2 so nested `experiment/experiment/...`
    // script paths are not normalized twice (P2-B).
    let bound_script_rel = if is_layout_v2 {
        binding.script.as_str()
    } else {
        binding
            .script
            .strip_prefix("experiment/")
            .unwrap_or(&binding.script)
    };
    if bound_script_rel != script_rel
        || binding.backend != backend
        || binding.timeout_seconds.to_bits() != options.timeout_seconds.to_bits()
        || binding.seed != options.seed
        || (!bound_program_sha.is_empty() && bound_program_sha != live_program_sha)
    {
        return Err(CoreError::Validation(format!(
            "execution_identity_mismatch: run parameters or script hash do not match binding for '{}'",
            options.admission_id
        )));
    }

    let mut verified_inputs: Vec<(String, Vec<u8>)> = Vec::with_capacity(binding.inputs.len());
    let mut runtime_staged_paths: Vec<String> = vec![script_rel.clone()];
    for input_rel in &binding.inputs {
        let (norm_rel, abs_in) = resolve_input_file_for_staging(workspace, input_rel)?;
        let stage_rel = if is_layout_v2 {
            resolve_staged_input_rel(&norm_rel).to_string()
        } else {
            norm_rel.clone()
        };
        if paths_collide_in_stage_tree(&script_rel, &stage_rel)
            || paths_collide_in_stage_tree(&script_rel, &norm_rel)
        {
            return Err(CoreError::Validation(format!(
                "staging_collision: input '{norm_rel}' collides with experiment script '{script_rel}'"
            )));
        }
        if runtime_staged_paths
            .iter()
            .skip(1)
            .any(|existing| paths_collide_in_stage_tree(existing, &stage_rel))
        {
            return Err(CoreError::Validation(format!(
                "staging_collision: duplicate or overlapping input path '{norm_rel}'"
            )));
        }
        let bytes = read_regular_file(&abs_in)?;
        if let Some(expected_sha) = pinned_input_digests.get(&norm_rel) {
            let live_sha = compute_sha256_hex(&bytes);
            if &live_sha != expected_sha {
                return Err(CoreError::Validation(format!(
                    "execution_input_drift: input '{norm_rel}' digest '{live_sha}' differs from bound digest '{expected_sha}'"
                )));
            }
        }
        runtime_staged_paths.push(stage_rel.clone());
        verified_inputs.push((stage_rel, bytes));
    }
    validate_staging_and_output_namespaces(
        &runtime_staged_paths,
        &binding.declared_outputs,
        binding.metric_output.as_deref(),
        &stem,
    )?;

    let base_run_id = compute_canonical_digest(&json!({"admission_id": options.admission_id}))?;
    let generation_id = generate_launch_generation_id(&options.admission_id);
    let run_id = format!("{}-{generation_id}", &base_run_id[..24]);
    let interpreter = binding
        .interpreter
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "python3".to_string());
    let mut actual_argv = vec![interpreter.clone(), script_rel.clone()];
    actual_argv.extend(bound_args.iter().cloned());

    let config_doc = json!({
        "admission_id": options.admission_id,
        "cycle_id": binding.cycle_id,
        "script": script_rel,
        "backend": backend,
        "timeout_seconds": options.timeout_seconds,
        "seed": options.seed,
        "stream_limit_bytes": options.stream_limit_bytes,
        "declared_outputs": binding.declared_outputs,
        "metric_output": binding.metric_output,
        "interpreter": interpreter,
        "args": bound_args,
        "program_sha256": live_program_sha,
        "binding_digest": binding_digest,
        "generation_id": generation_id,
    });
    let config_sha256 = compute_canonical_digest(&config_doc)?;

    let prelaunch_doc = json!({
        "protocol_version": EXECUTION_PROTOCOL_VERSION_V2,
        "launch_supervision": resolve_platform_launch_supervision(),
        "id": options.admission_id,
        "admission_id": options.admission_id,
        "cycle_id": binding.cycle_id,
        "node": stem,
        "run_id": run_id,
        "generation_id": generation_id,
        "request_id": options.request_id,
        "invocation_digest": invocation_digest,
        "config_sha256": config_sha256,
        "binding_digest": binding_digest,
        "program_sha256": live_program_sha,
        "backend": backend,
        "timeout_seconds": options.timeout_seconds,
        "seed": options.seed,
        "stream_limit_bytes": options.stream_limit_bytes,
        "actual_argv": actual_argv,
        "declared_outputs": binding.declared_outputs,
        "outputs": output_specs,
        "metric_output": binding.metric_output,
        "status": "claimed",
    });

    let request_claim_doc = json!({
        "id": options.request_id,
        "request_id": options.request_id,
        "admission_id": options.admission_id,
        "invocation_digest": invocation_digest,
        "generation_id": generation_id,
        "status": "active",
    });

    // Exclusive per-generation claim request ID plus atomic request_id reservation prevents concurrent callers
    // with the same request_id (same OR different admissions) from both executing (P0-1, P1-4).
    let claim_req = format!("{}:claim:{generation_id}", options.request_id);
    let mut claim_outcome: Option<LaunchClaim> = None;
    let mut committed_prelaunch_doc = prelaunch_doc.clone();
    let mut check_and_claim = |tx: &mut crate::store::StoreTx| -> CoreResult<Value> {
        if let Some(existing_req_claim) =
            tx.get_record("execution_request_claim", &options.request_id)
        {
            let claim_adm = existing_req_claim
                .get("admission_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let claim_inv = existing_req_claim
                .get("invocation_digest")
                .and_then(Value::as_str)
                .unwrap_or("");
            let claim_status = existing_req_claim
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("active");
            if claim_adm != options.admission_id || claim_inv != invocation_digest {
                return Err(CoreError::Validation(format!(
                    "request_id_conflict: request_id '{}' is already reserved for admission '{claim_adm}' with a different invocation",
                    options.request_id
                )));
            }
            if claim_status == "active" {
                let claim_gen = existing_req_claim
                    .get("generation_id")
                    .and_then(Value::as_str)
                    .unwrap_or("legacy")
                    .to_string();
                claim_outcome = Some(LaunchClaim::InProgress {
                    owner_request_id: options.request_id.clone(),
                    generation_id: claim_gen.clone(),
                });
                return Err(CoreError::Validation(format!(
                    "execution_already_claimed: request '{}' is already active under generation '{claim_gen}'",
                    options.request_id
                )));
            }
        }
        let current_binding = tx
            .get_record("execution_binding", &options.admission_id)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "execution_binding_missing: execution_binding for '{}' disappeared before launch claim",
                    options.admission_id
                ))
            })?;
        // P1-3, P1-4: Validate committed execution_binding and execution_admission via the
        // shared typed identity validator before creating an execution claim.
        let existing_adm = tx
            .get_record("execution_admission", &options.admission_id)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "admission_missing: execution_admission for '{}' is missing before launch claim",
                    options.admission_id
                ))
            })?;
        let identity = validate_managed_admission_binding_identity(
            &options.admission_id,
            current_binding,
            existing_adm,
            true,
        )?;
        if identity.binding_digest != binding_digest {
            return Err(CoreError::Validation(format!(
                "binding_changed: execution_binding for '{}' changed before launch claim",
                options.admission_id
            )));
        }
        if identity.cycle_id != binding.cycle_id {
            return Err(CoreError::Validation(format!(
                "admission_cycle_mismatch: execution_admission cycle_id for '{}' disagrees with binding cycle_id '{}'",
                options.admission_id, binding.cycle_id
            )));
        }
        let tx_plans = tx.list_kind("cycle_plan");
        let live_input_digests: BTreeMap<String, String> = binding
            .inputs
            .iter()
            .zip(verified_inputs.iter())
            .map(|(norm_in, (_, bytes))| (norm_in.clone(), compute_sha256_hex(bytes)))
            .collect();
        let _ = verify_binding_against_admission(
            &BindingVerificationContext {
                workspace,
                admission_id: &options.admission_id,
                cycle_id: &binding.cycle_id,
                script_rel: &script_rel,
                backend,
                program_sha256: &live_program_sha,
                seed: options.seed,
                interpreter: Some(interpreter.as_str()),
                extra_args: Some(bound_args.as_slice()),
                bound_input_digests: Some(&live_input_digests),
            },
            existing_adm,
            &tx_plans,
        )?;
        if tx
            .get_record("execution_observation", &options.admission_id)
            .is_some()
        {
            return Err(CoreError::Validation(format!(
                "execution_already_completed: admission '{}' already has a committed observation",
                options.admission_id
            )));
        }
        if let Some(existing) = tx.get_record("execution_prelaunch", &options.admission_id) {
            let existing_status = existing
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("claimed");
            let existing_req = existing
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let existing_gen = existing
                .get("generation_id")
                .and_then(Value::as_str)
                .unwrap_or("legacy")
                .to_string();
            if existing_status != "reconciled" {
                claim_outcome = Some(if existing_req == options.request_id {
                    LaunchClaim::InProgress {
                        owner_request_id: existing_req,
                        generation_id: existing_gen.clone(),
                    }
                } else {
                    LaunchClaim::RecoveryRequired {
                        reason: format!(
                            "admission '{}' has active or interrupted prelaunch claim '{}' (generation '{existing_gen}'); reconcile before relaunch",
                            options.admission_id, existing_req
                        ),
                    }
                });
                return Err(CoreError::Validation(format!(
                    "execution_already_claimed: admission '{}' is already claimed (status '{existing_status}', generation '{existing_gen}')",
                    options.admission_id
                )));
            }
        }
        // P1-3: Pin the governing prospective cycle_plan (id, digest, and requirements) inside
        // the serialized prelaunch transaction so retrospective plans added after execution cannot
        // grant managed validation credit.
        let tx_cycle = tx.get_record("cycle", &binding.cycle_id);
        let governing_plan = resolve_committed_cycle_plan(
            &tx_plans,
            existing_adm,
            &binding.cycle_id,
            &options.admission_id,
        )?;
        let (prospective_plan_id, prospective_plan_digest, prospective_plan_val) =
            match governing_plan {
                Some((pid, pval)) => {
                    let pdig = compute_canonical_digest(&pval)?;
                    (Some(pid), Some(pdig), Some(pval))
                }
                None => (None, None, None),
            };
        let prospective_snapshot = crate::research::compute_prospective_requirements_from_sources(
            prospective_plan_val.as_ref(),
            tx_cycle,
        )?;
        let mut pinned_prelaunch = prelaunch_doc.clone();
        if let Some(obj) = pinned_prelaunch.as_object_mut() {
            obj.insert("prospective_plan_pinned".into(), Value::Bool(true));
            obj.insert(
                "prospective_plan_id".into(),
                prospective_plan_id.map_or(Value::Null, Value::String),
            );
            obj.insert(
                "prospective_plan_digest".into(),
                prospective_plan_digest.map_or(Value::Null, Value::String),
            );
            obj.insert(
                "prospective_requirements_source".into(),
                Value::String(prospective_snapshot.source.to_string()),
            );
            if let Some(proj) = prospective_snapshot.cycle_projection {
                obj.insert("prospective_cycle_requirements_projection".into(), proj);
            }
            if let Some(dig) = prospective_snapshot.cycle_projection_digest {
                obj.insert(
                    "prospective_cycle_requirements_digest".into(),
                    Value::String(dig),
                );
            }
            obj.insert(
                "prospective_validation_requirement_ids".into(),
                json!(prospective_snapshot.validation_ids),
            );
            obj.insert(
                "prospective_non_validation_requirement_ids".into(),
                json!(prospective_snapshot.non_validation_ids),
            );
        }
        committed_prelaunch_doc = pinned_prelaunch.clone();
        tx.put_record(
            "execution_request_claim",
            &options.request_id,
            request_claim_doc.clone(),
        )?;
        tx.put_record(
            "execution_prelaunch",
            &options.admission_id,
            pinned_prelaunch.clone(),
        )?;
        Ok(pinned_prelaunch)
    };

    let claim_result = if let Some(expected) = options.expected_revision {
        store.mutate(
            "execution.prelaunch",
            prelaunch_doc.clone(),
            expected,
            &claim_req,
            check_and_claim,
        )
    } else {
        store.mutate_serialized(
            "execution.prelaunch",
            prelaunch_doc.clone(),
            &claim_req,
            |tx, _| check_and_claim(tx),
        )
    };
    let prelaunch_doc = committed_prelaunch_doc;

    let claim = match claim_result {
        Ok(_) => LaunchClaim::Acquired {
            generation_id: generation_id.clone(),
            run_id: run_id.clone(),
        },
        Err(err) => {
            if let Some(summary) = read_committed_execution_observe_result(&observe_lookup)? {
                LaunchClaim::Completed { summary }
            } else if let Some(recorded_claim) = claim_outcome {
                recorded_claim
            } else {
                return Err(err);
            }
        }
    };

    let (active_generation_id, active_run_id) = match claim {
        LaunchClaim::Acquired {
            generation_id,
            run_id,
        } => (generation_id, run_id),
        LaunchClaim::Completed { summary } => return Ok(summary),
        LaunchClaim::InProgress {
            owner_request_id,
            generation_id,
        } => {
            return Err(CoreError::Validation(format!(
                "execution_in_progress: admission '{}' is already claimed under request '{}' (generation '{}'); wait for completion or run `research reconcile-run` if interrupted",
                options.admission_id, owner_request_id, generation_id
            )));
        }
        LaunchClaim::RecoveryRequired { reason } => {
            return Err(CoreError::Validation(format!(
                "execution_recovery_required: {reason}"
            )));
        }
    };

    let runs_parent = ensure_confined_dir_chain(workspace, &["research", "runs"])?;
    let run_dir = runs_parent.join(&active_run_id);
    fs::create_dir(&run_dir).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            CoreError::Validation(format!(
                "run_directory_exists: exclusive run directory '{}' already exists",
                run_dir.display()
            ))
        } else {
            CoreError::format_io(&run_dir, e)
        }
    })?;
    let work_dir = run_dir.join("work");
    fs::create_dir(&work_dir).map_err(|e| CoreError::format_io(&work_dir, e))?;
    for sub in RESERVED_STAGING_DIRS {
        let sub_dir = work_dir.join(sub);
        fs::create_dir(&sub_dir).map_err(|e| CoreError::format_io(&sub_dir, e))?;
    }

    stage_readonly_file_exclusive(&work_dir.join(&script_rel), &script_bytes)?;
    for (stage_rel, bytes) in &verified_inputs {
        stage_readonly_file_exclusive(&work_dir.join(stage_rel), bytes)?;
    }
    let _ = write_canonical_json_file(&run_dir.join("config.json"), &config_doc, false)?;

    // Supervised launch handshake (P0-2): persist generation-bound child_pid both to `spawn.json`
    // and to `store-v2.json` (`execution.spawn`) WHILE the child wrapper is blocked on stdin BEFORE
    // releasing `"GO\n"` to `exec` the experiment workload. If the launcher dies before PID persistence,
    // pipe EOF terminates the gated child (exit 126) without executing the workload.
    let spawn_marker_path = run_dir.join("spawn.json");
    let spawn_req = format!("{}:spawn:{active_generation_id}", options.request_id);
    let spawn_admission_id = options.admission_id.clone();
    let spawn_gen_id = active_generation_id.clone();
    let spawn_prelaunch_base = prelaunch_doc.clone();
    let spawn_store = &store;
    let persist_spawn_pid: SpawnPersistHook<'_> = Box::new(
        move |child_pid: u32, child_start_time: Option<String>| -> CoreResult<()> {
            let mut spawned_prelaunch = spawn_prelaunch_base;
            if let Some(obj) = spawned_prelaunch.as_object_mut() {
                obj.insert("status".into(), Value::String("spawned".into()));
                obj.insert("child_pid".into(), Value::from(child_pid));
                if let Some(st) = child_start_time {
                    obj.insert("child_start_time".into(), Value::String(st));
                }
            }
            let _ = spawn_store.mutate_serialized(
            "execution.spawn",
            spawned_prelaunch.clone(),
            &spawn_req,
            |tx, _| {
                let current_pre = tx.get_record("execution_prelaunch", &spawn_admission_id);
                let owner_ok = current_pre.is_some_and(|rec| {
                    rec.get("status").and_then(Value::as_str) == Some("claimed")
                        && rec.get("generation_id").and_then(Value::as_str)
                            == Some(spawn_gen_id.as_str())
                });
                if !owner_ok {
                    return Err(CoreError::Validation(format!(
                        "execution_stale_generation: generation '{spawn_gen_id}' lost ownership of admission '{spawn_admission_id}' before spawn"
                    )));
                }
                if tx
                    .get_record("execution_observation", &spawn_admission_id)
                    .is_some()
                {
                    return Err(CoreError::Validation(format!(
                        "execution_stale_generation: admission '{spawn_admission_id}' already has a committed observation before spawn"
                    )));
                }
                tx.put_record(
                    "execution_prelaunch",
                    &spawn_admission_id,
                    spawned_prelaunch.clone(),
                )?;
                Ok(spawned_prelaunch.clone())
            },
        )?;
            Ok(())
        },
    );

    let stdout_path = run_dir.join("stdout");
    let stderr_path = run_dir.join("stderr");
    let mut spawn_args = vec![script_rel.clone()];
    spawn_args.extend(bound_args.iter().cloned());
    let outcome = execute_capped_command(CappedCommandParams {
        program: &interpreter,
        args: &spawn_args,
        work_dir: &work_dir,
        stdout_path: &stdout_path,
        stderr_path: &stderr_path,
        timeout_seconds: options.timeout_seconds,
        stream_limit_bytes: options.stream_limit_bytes,
        seed: options.seed,
        spawn_marker: Some(SpawnMarkerSpec {
            path: &spawn_marker_path,
            run_id: &active_run_id,
            generation_id: &active_generation_id,
            on_pid_persisted: Some(persist_spawn_pid),
        }),
    })
    .await?;

    // Re-verify confined run directory chain before sealing outputs and verify pump-captured log integrity (P1-2, P1-3).
    let _ = verify_existing_confined_dir_chain(workspace, &["research", "runs", &active_run_id])?;
    let captured_seal = capture_and_seal_outputs(
        &run_dir,
        &stem,
        &binding.declared_outputs,
        &output_specs,
        binding.metric_output.as_deref(),
        Some((&outcome.stdout_capture, &outcome.stderr_capture)),
    )?;
    let stdout_bytes = captured_seal
        .captured_bytes
        .get("stdout")
        .map(Vec::as_slice)
        .ok_or_else(|| CoreError::Validation("missing captured stdout after execution".into()))?;
    let stderr_bytes = captured_seal
        .captured_bytes
        .get("stderr")
        .map(Vec::as_slice)
        .ok_or_else(|| CoreError::Validation("missing captured stderr after execution".into()))?;

    let mut combined_log = Vec::with_capacity(stdout_bytes.len() + stderr_bytes.len() + 48);
    combined_log.extend_from_slice(b"----- STDOUT -----\n");
    combined_log.extend_from_slice(stdout_bytes);
    combined_log.extend_from_slice(b"\n----- STDERR -----\n");
    combined_log.extend_from_slice(stderr_bytes);

    let artifacts = store.build_artifact_store();
    let log_ref = artifacts.put_bytes(&combined_log, "text/plain")?;

    let mut output_artifacts: Map<String, Value> = Map::new();
    for spec in &output_specs {
        let key = if spec.path == "stdout" || spec.path == "stderr" {
            spec.path.clone()
        } else {
            format!("work/{}", spec.path)
        };
        if let Some(bytes) = captured_seal.captured_bytes.get(&key) {
            let media = spec
                .media_type
                .as_deref()
                .unwrap_or("application/octet-stream");
            let aref = artifacts.put_bytes(bytes, media)?;
            let mut desc =
                serde_json::to_value(&aref).map_err(|e| CoreError::Json(e.to_string()))?;
            if let Some(obj) = desc.as_object_mut() {
                if let Some(ref req_id) = spec.requirement_id {
                    obj.insert("requirement_id".into(), Value::String(req_id.clone()));
                }
                obj.insert("declared_path".into(), Value::String(spec.path.clone()));
            }
            let output_key = spec
                .id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(spec.path.as_str())
                .to_string();
            output_artifacts.insert(output_key, desc);
        }
    }

    // Deterministically compute summary + summary_sha256 and pin an immutable completion receipt in CAS
    // and execution_prelaunch BEFORE writing terminal.json and summary.json (P1-A).
    let pre_metric = if outcome.status == "completed" {
        extract_run_metric_from_captured(
            stdout_bytes,
            &captured_seal.captured_bytes,
            &stem,
            binding.metric_output.as_deref(),
        )
    } else {
        None
    };
    let stream_drain_incomplete =
        outcome.stdout_capture.drain_incomplete || outcome.stderr_capture.drain_incomplete;
    let pre_timed_out = outcome.status == "timed_out";
    let pre_ok = outcome.status == "completed"
        && pre_metric.is_some()
        && captured_seal.missing_outputs.is_empty()
        && !stream_drain_incomplete;
    let pre_returncode = if pre_timed_out {
        -1
    } else {
        outcome.exit_code.unwrap_or(-1)
    };
    let mut pre_summary_doc = json!({
        "admission_id": options.admission_id,
        "cycle_id": binding.cycle_id,
        "node": stem,
        "run_id": active_run_id,
        "generation_id": active_generation_id,
        "ok": pre_ok,
        "is_buggy": !pre_ok,
        "returncode": pre_returncode,
        "timed_out": pre_timed_out,
        "duration_s": outcome.duration_s,
        "metric": pre_metric,
        "missing_outputs": captured_seal.missing_outputs,
        "seed": options.seed,
        "log": log_ref.path,
        "log_artifact": log_ref,
        "stderr_tail": format_stderr_tail(stderr_bytes),
        "backend": backend,
        "program_sha256": live_program_sha,
        "timeout_seconds": options.timeout_seconds,
        "scientific_validation": false,
        "status": outcome.status,
    });
    if stream_drain_incomplete && let Some(obj) = pre_summary_doc.as_object_mut() {
        obj.insert("stream_drain_incomplete".into(), Value::Bool(true));
    }
    let summary_sha256 = compute_canonical_digest(&pre_summary_doc)?;

    let mut terminal_core = json!({
        "schema_version": 2,
        "admission_id": options.admission_id,
        "cycle_id": binding.cycle_id,
        "run_id": active_run_id,
        "generation_id": active_generation_id,
        "request_id": options.request_id,
        "invocation_digest": invocation_digest,
        "status": outcome.status,
        "exit_code": outcome.exit_code,
        "duration_s": outcome.duration_s,
        "binding_digest": binding_digest,
        "config_sha256": config_sha256,
        "program_sha256": live_program_sha,
        "actual_argv": actual_argv,
        "runtime": build_runtime_json(),
        "backend": backend,
        "missing_outputs": captured_seal.missing_outputs,
        "log_artifact": log_ref,
        "outputs": Value::Object(output_artifacts),
        "output_seal": {
            "schema_version": 1,
            "origin": "worker",
            "files": captured_seal.sealed_files,
        },
        "summary_sha256": summary_sha256,
    });
    if stream_drain_incomplete && let Some(obj) = terminal_core.as_object_mut() {
        obj.insert("stream_drain_incomplete".into(), Value::Bool(true));
    }
    let terminal_core_canonical = encode_canonical_json(&terminal_core)?;
    let receipt_ref =
        artifacts.put_bytes(terminal_core_canonical.as_bytes(), "application/json")?;
    let mut terminal_doc = terminal_core.clone();
    if let Some(obj) = terminal_doc.as_object_mut() {
        obj.insert(
            "receipt_artifact".into(),
            serde_json::to_value(&receipt_ref).map_err(|e| CoreError::Json(e.to_string()))?,
        );
    }

    let seal_req = format!(
        "{}:seal_terminal:{active_generation_id}",
        options.request_id
    );
    let mut sealed_prelaunch = prelaunch_doc.clone();
    if let Some(obj) = sealed_prelaunch.as_object_mut() {
        obj.insert("status".into(), Value::String("terminal_sealed".into()));
        if let Some(pid) = outcome.spawned_pid {
            obj.insert("child_pid".into(), Value::from(pid));
        }
        if let Some(ref st) = outcome.spawned_start_time {
            obj.insert("child_start_time".into(), Value::String(st.clone()));
        }
        obj.insert(
            "terminal_receipt".into(),
            serde_json::to_value(&receipt_ref).map_err(|e| CoreError::Json(e.to_string()))?,
        );
    }
    let _ = store.mutate_serialized(
        "execution.seal_terminal",
        sealed_prelaunch.clone(),
        &seal_req,
        |tx, _| {
            let current_pre = tx.get_record("execution_prelaunch", &options.admission_id);
            let still_owner = current_pre.is_some_and(|rec| {
                rec.get("status").and_then(Value::as_str) == Some("spawned")
                    && rec.get("generation_id").and_then(Value::as_str)
                        == Some(active_generation_id.as_str())
            });
            if !still_owner {
                return Err(CoreError::Validation(format!(
                    "execution_stale_generation: generation '{active_generation_id}' is no longer the active owner of admission '{}'",
                    options.admission_id
                )));
            }
            if tx
                .get_record("execution_observation", &options.admission_id)
                .is_some()
            {
                return Err(CoreError::Validation(format!(
                    "execution_stale_generation: admission '{}' already has a committed observation",
                    options.admission_id
                )));
            }
            tx.put_record(
                "execution_prelaunch",
                &options.admission_id,
                sealed_prelaunch.clone(),
            )?;
            Ok(sealed_prelaunch.clone())
        },
    )?;

    let _ = write_canonical_json_file(&run_dir.join("terminal.json"), &terminal_doc, false)?;

    // Build and verify finalization records through the exact same shared validator used by reconciliation (P0-2).
    let pre_obs_snap = store.load_snapshot()?;
    let pre_obs_plans = pre_obs_snap.list_kind("cycle_plan");
    let pre_obs_adms = pre_obs_snap.list_kind("execution_admission");
    let pre_obs_binding = pre_obs_snap.get_record("execution_binding", &options.admission_id);
    let final_protocol_version =
        resolve_managed_prelaunch_protocol_version(&sealed_prelaunch, pre_obs_binding)?;
    let pre_obs_cycle = pre_obs_snap.get_record("cycle", &binding.cycle_id);
    let verified = verify_and_build_execution_finalization(
        &run_dir,
        &sealed_prelaunch,
        &FinalizationStoreContext {
            artifacts: &artifacts,
            allow_cas_write: false,
            protocol_version: final_protocol_version,
            plans: &pre_obs_plans,
            admissions: &pre_obs_adms,
            cycle_opt: pre_obs_cycle,
            events: &pre_obs_snap.events,
        },
    )?;
    let _ = write_canonical_json_file(&run_dir.join("summary.json"), &verified.summary_doc, false)?;

    let mut completed_prelaunch = sealed_prelaunch.clone();
    if let Some(obj) = completed_prelaunch.as_object_mut() {
        obj.insert("status".into(), Value::String("completed".into()));
        obj.insert(
            "execution_id".into(),
            Value::String(verified.exec_key.clone()),
        );
    }
    let mut completed_req_claim = request_claim_doc.clone();
    if let Some(obj) = completed_req_claim.as_object_mut() {
        obj.insert("status".into(), Value::String("completed".into()));
    }

    let committed = store.mutate_serialized(
        "execution.observe",
        invocation_identity,
        &observe_req,
        |tx, _| {
            // Verify this generation STILL owns the active prelaunch claim inside the commit transaction (P0-1).
            let current_pre = tx.get_record("execution_prelaunch", &options.admission_id);
            let still_owner = current_pre.is_some_and(|rec| {
                rec.get("status").and_then(Value::as_str) == Some("terminal_sealed")
                    && rec.get("generation_id").and_then(Value::as_str)
                        == Some(active_generation_id.as_str())
            });
            if !still_owner {
                return Err(CoreError::Validation(format!(
                    "execution_stale_generation: generation '{active_generation_id}' is no longer the active owner of admission '{}'",
                    options.admission_id
                )));
            }
            if tx
                .get_record("execution_observation", &options.admission_id)
                .is_some()
            {
                return Err(CoreError::Validation(format!(
                    "execution_stale_generation: admission '{}' already has a committed observation",
                    options.admission_id
                )));
            }
            tx.put_record("execution", &verified.exec_key, verified.exec_doc.clone())?;
            tx.put_record(
                "execution_observation",
                &options.admission_id,
                verified.obs_doc.clone(),
            )?;
            tx.put_record(
                "execution_prelaunch",
                &options.admission_id,
                completed_prelaunch.clone(),
            )?;
            tx.put_record(
                "execution_request_claim",
                &options.request_id,
                completed_req_claim.clone(),
            )?;
            Ok(verified.summary_doc.clone())
        },
    )?;

    Ok(committed
        .get("result")
        .cloned()
        .unwrap_or(verified.summary_doc))
}

#[cfg(not(unix))]
fn compute_mtime_ns(meta: &fs::Metadata) -> u128 {
    #[cfg(unix)]
    {
        let secs = u128::try_from(meta.mtime()).unwrap_or(0);
        let nsecs = u128::try_from(meta.mtime_nsec()).unwrap_or(0);
        secs.saturating_mul(1_000_000_000).saturating_add(nsecs)
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos())
    }
}

struct CapturedProbeFile {
    mtime_ns: u128,
    sha256: String,
    bytes: Vec<u8>,
}

#[cfg(unix)]
fn snapshot_probe_dir_fd_recursive(
    dir_fd: &rustix::fd::OwnedFd,
    rel_prefix: &str,
    retain_bytes: bool,
    out: &mut BTreeMap<String, CapturedProbeFile>,
) -> CoreResult<()> {
    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fstat, openat, statat};
    use std::io::Read;

    let list_fd = openat(
        dir_fd,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| CoreError::format_io(Path::new(rel_prefix), io::Error::from(e)))?;
    let mut dir_iter = Dir::new(list_fd)
        .map_err(|e| CoreError::format_io(Path::new(rel_prefix), io::Error::from(e)))?;
    let mut entries: Vec<String> = Vec::new();
    while let Some(entry_res) = dir_iter.read() {
        let entry = entry_res
            .map_err(|e| CoreError::format_io(Path::new(rel_prefix), io::Error::from(e)))?;
        let name_bytes = entry.file_name().to_bytes();
        if name_bytes == b"." || name_bytes == b".." {
            continue;
        }
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| {
                CoreError::Validation(format!(
                    "capture_failure: non-UTF-8 file name inside probe output dir '{rel_prefix}'"
                ))
            })?
            .to_string();
        entries.push(name);
    }
    entries.sort();

    for name in entries {
        let rel = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let st = statat(dir_fd, &name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| CoreError::format_io(Path::new(&rel), io::Error::from(e)))?;
        match FileType::from_raw_mode(st.st_mode) {
            FileType::Symlink => {
                return Err(CoreError::Validation(format!(
                    "capture_failure: symlink encountered at '{rel}'"
                )));
            }
            FileType::Directory => {
                let child_fd = openat(
                    dir_fd,
                    &name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| {
                    CoreError::Validation(format!(
                        "unsafe_probe_output_directory: failed confined directory open at '{rel}': {e}"
                    ))
                })?;
                snapshot_probe_dir_fd_recursive(&child_fd, &rel, retain_bytes, out)?;
            }
            FileType::RegularFile => {
                let file_fd = openat(
                    dir_fd,
                    &name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                    Mode::empty(),
                )
                .map_err(|e| {
                    CoreError::Validation(format!(
                        "capture_failure: failed confined regular-file open at '{rel}': {e}"
                    ))
                })?;
                let mut file = File::from(file_fd);
                let fst = fstat(&file)
                    .map_err(|e| CoreError::format_io(Path::new(&rel), io::Error::from(e)))?;
                if FileType::from_raw_mode(fst.st_mode) != FileType::RegularFile {
                    return Err(CoreError::Validation(format!(
                        "capture_failure: non-regular file encountered at '{rel}'"
                    )));
                }
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)
                    .map_err(|e| CoreError::format_io(Path::new(&rel), e))?;
                let secs = i128::from(fst.st_mtime).max(0).unsigned_abs();
                let nsecs = i128::from(fst.st_mtime_nsec).max(0).unsigned_abs();
                let mtime_ns = secs.saturating_mul(1_000_000_000).saturating_add(nsecs);
                let sha256 = compute_sha256_hex(&bytes);
                out.insert(
                    rel,
                    CapturedProbeFile {
                        mtime_ns,
                        sha256,
                        bytes: if retain_bytes { bytes } else { Vec::new() },
                    },
                );
            }
            _ => {
                return Err(CoreError::Validation(format!(
                    "capture_failure: unsupported special file encountered at '{rel}'"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn snapshot_probe_tree_fallback(
    root: &Path,
    rel_prefix: &str,
    retain_bytes: bool,
    out: &mut BTreeMap<String, CapturedProbeFile>,
) -> CoreResult<()> {
    let dir = if rel_prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel_prefix)
    };
    let mut entries: Vec<String> = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| CoreError::format_io(&dir, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(&dir, e))?;
        let name = entry
            .file_name()
            .to_str()
            .map(str::to_string)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "non-UTF-8 file name inside probe output dir: {}",
                    dir.display()
                ))
            })?;
        entries.push(name);
    }
    entries.sort();

    for name in entries {
        let rel = if rel_prefix.is_empty() {
            name
        } else {
            format!("{rel_prefix}/{name}")
        };
        let path = root.join(&rel);
        let meta = fs::symlink_metadata(&path).map_err(|e| CoreError::format_io(&path, e))?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(format!(
                "capture_failure: symlink encountered at '{rel}'"
            )));
        }
        if meta.is_dir() {
            snapshot_probe_tree_fallback(root, &rel, retain_bytes, out)?;
        } else if meta.is_file() {
            let bytes = read_regular_file(&path)?;
            let sha256 = compute_sha256_hex(&bytes);
            out.insert(
                rel,
                CapturedProbeFile {
                    mtime_ns: compute_mtime_ns(&meta),
                    sha256,
                    bytes: if retain_bytes { bytes } else { Vec::new() },
                },
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
fn snapshot_output_tree_confined(
    workspace: &Path,
    scan_root_components: &[&str],
    expected_identity: Option<(i128, i128)>,
    retain_bytes: bool,
) -> CoreResult<((i128, i128), BTreeMap<String, CapturedProbeFile>)> {
    let (root_fd, root_stat) =
        open_confined_dir_fd(workspace, scan_root_components).map_err(|e| {
            CoreError::Validation(format!(
                "unsafe_probe_output_directory: probe output directory confinement failed: {e}"
            ))
        })?;
    let current_identity = (i128::from(root_stat.st_dev), i128::from(root_stat.st_ino));
    if let Some(exp) = expected_identity
        && current_identity != exp
    {
        return Err(CoreError::Validation(
            "unsafe_probe_output_directory: probe output directory changed identity during execution"
                .into(),
        ));
    }
    let mut out = BTreeMap::new();
    snapshot_probe_dir_fd_recursive(&root_fd, "", retain_bytes, &mut out)?;
    Ok((current_identity, out))
}

#[cfg(not(unix))]
fn snapshot_output_tree_confined(
    workspace: &Path,
    scan_root_components: &[&str],
    _expected_identity: Option<(i128, i128)>,
    retain_bytes: bool,
) -> CoreResult<((i128, i128), BTreeMap<String, CapturedProbeFile>)> {
    let scan_root = verify_existing_confined_dir_chain(workspace, scan_root_components)
        .map_err(|e| {
            CoreError::Validation(format!(
                "unsafe_probe_output_directory: probe output directory confinement failed: {e}"
            ))
        })?
        .ok_or_else(|| {
            CoreError::Validation(
                "unsafe_probe_output_directory: probe output directory disappeared during execution"
                    .into(),
            )
        })?;
    let mut out = BTreeMap::new();
    snapshot_probe_tree_fallback(&scan_root, "", retain_bytes, &mut out)?;
    Ok(((0, 0), out))
}

fn remove_confined_probe_output_file(
    workspace: &Path,
    scan_root_components: &[&str],
    expected_identity: (i128, i128),
    rel: &str,
) {
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat, unlinkat};
        let Ok((mut cur_fd, root_stat)) = open_confined_dir_fd(workspace, scan_root_components)
        else {
            return;
        };
        if (i128::from(root_stat.st_dev), i128::from(root_stat.st_ino)) != expected_identity {
            return;
        }
        let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        let Some((leaf, parents)) = parts.split_last() else {
            return;
        };
        for comp in parents {
            let Ok(next_fd) = openat(
                &cur_fd,
                *comp,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) else {
                return;
            };
            cur_fd = next_fd;
        }
        if let Ok(st) = statat(&cur_fd, *leaf, AtFlags::SYMLINK_NOFOLLOW)
            && FileType::from_raw_mode(st.st_mode) == FileType::RegularFile
        {
            let _ = unlinkat(&cur_fd, *leaf, AtFlags::empty());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = expected_identity;
        if let Ok(Some(scan_root)) =
            verify_existing_confined_dir_chain(workspace, scan_root_components)
        {
            let target = scan_root.join(rel);
            if let Ok(meta) = fs::symlink_metadata(&target)
                && !meta.file_type().is_symlink()
                && meta.is_file()
            {
                let _ = fs::remove_file(&target);
            }
        }
    }
}

fn guess_media_type(rel_path: &str) -> &'static str {
    match Path::new(rel_path).extension().and_then(|e| e.to_str()) {
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("pdf") => "application/pdf",
        Some("txt" | "md" | "csv" | "log") => "text/plain",
        _ => "application/octet-stream",
    }
}

fn store_probe_blob(
    artifacts: &ArtifactStore,
    bytes: &[u8],
    media_type: &str,
    sealed: bool,
) -> CoreResult<ArtifactRef> {
    if sealed {
        artifacts.put_sealed(bytes, media_type)
    } else {
        artifacts.put_bytes(bytes, media_type)
    }
}

fn ensure_preplan_cycle_unfrozen(
    cycle_id: &str,
    plans: &BTreeMap<String, Value>,
    admissions: &BTreeMap<String, Value>,
) -> CoreResult<()> {
    let is_frozen = plans
        .iter()
        .any(|(key, val)| cycle_plan_owns_cycle(key, val, cycle_id, admissions));
    if is_frozen {
        return Err(CoreError::Validation(format!(
            "preplan_cycle_frozen: cycle '{cycle_id}' already has a committed cycle_plan"
        )));
    }
    Ok(())
}

fn normalize_probe_read_outputs(raw_outputs: &[String]) -> CoreResult<Vec<String>> {
    let mut normalized = Vec::with_capacity(raw_outputs.len());
    let mut seen = BTreeSet::new();
    for (idx, raw) in raw_outputs.iter().enumerate() {
        if raw.is_empty() || raw != raw.trim() {
            return Err(CoreError::Validation(format!(
                "probe_read_output_invalid: read_outputs[{idx}] ('{raw}') must be non-empty without leading or trailing whitespace"
            )));
        }
        let canonical = if raw == "stdout" || raw == "stderr" {
            raw.clone()
        } else if let Some(rest) = raw.strip_prefix("work/") {
            let norm = normalize_safe_rel_path("read_output", rest, false)?;
            format!("work/{norm}")
        } else {
            return Err(CoreError::Validation(format!(
                "probe_read_output_invalid: read_outputs[{idx}] ('{raw}') must be 'stdout', 'stderr', or 'work/<relative-path>'"
            )));
        };
        if !seen.insert(canonical.clone()) {
            return Err(CoreError::Validation(format!(
                "probe_read_output_invalid: duplicate read_output path '{canonical}'"
            )));
        }
        normalized.push(canonical);
    }
    Ok(normalized)
}

pub async fn run_exploratory_probe(workspace: &Path, options: &ProbeOptions) -> CoreResult<Value> {
    run_exploratory_probe_with_launch_hook(workspace, options, None::<fn() -> CoreResult<()>>).await
}

fn acquire_probe_lock_blocking(
    workspace: &Path,
    probe_id: &str,
) -> CoreResult<crate::store::FileLockGuard> {
    let locks_dir = ensure_confined_dir_chain(workspace, &[".exactory", "probe-locks"])?;
    let lock_path = locks_dir.join(format!("{probe_id}.lock"));
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let file = opts
        .open(&lock_path)
        .map_err(|e| CoreError::format_io(&lock_path, e))?;
    #[cfg(unix)]
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|e| CoreError::format_io(&lock_path, std::io::Error::from(e)))?;
    Ok(crate::store::FileLockGuard::from_locked_file(file))
}

#[cfg(unix)]
fn capture_confined_dir_identity(
    workspace: &Path,
    components: &[&str],
) -> CoreResult<(i128, i128)> {
    use rustix::fs::{Mode, OFlags, fstat, openat};

    let mut fd = openat(
        rustix::fs::CWD,
        workspace,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| CoreError::Validation(format!("unsafe_probe_output_directory: {e}")))?;
    for comp in components {
        fd = openat(
            &fd,
            *comp,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| {
            CoreError::Validation(format!(
                "unsafe_probe_output_directory: confined component '{comp}' failed: {e}"
            ))
        })?;
    }
    let st = fstat(&fd)
        .map_err(|e| CoreError::Validation(format!("unsafe_probe_output_directory: {e}")))?;
    Ok((i128::from(st.st_dev), i128::from(st.st_ino)))
}

#[cfg(not(unix))]
fn capture_confined_dir_identity(
    _workspace: &Path,
    _components: &[&str],
) -> CoreResult<(i128, i128)> {
    Ok((0, 0))
}

fn remove_confined_probe_run_file(
    workspace: &Path,
    run_components: &[&str],
    pinned_run_identity: (i128, i128),
    file_name: &str,
) {
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, Mode, OFlags, fstat, openat, statat, unlinkat};
        let Ok(mut fd) = openat(
            rustix::fs::CWD,
            workspace,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            return;
        };
        for comp in run_components {
            let Ok(next) = openat(
                &fd,
                *comp,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) else {
                return;
            };
            fd = next;
        }
        let Ok(st) = fstat(&fd) else {
            return;
        };
        if (i128::from(st.st_dev), i128::from(st.st_ino)) != pinned_run_identity {
            return;
        }
        let Ok(file_st) = statat(&fd, file_name, AtFlags::SYMLINK_NOFOLLOW) else {
            return;
        };
        if rustix::fs::FileType::from_raw_mode(file_st.st_mode) != rustix::fs::FileType::RegularFile
        {
            return;
        }
        let _ = unlinkat(&fd, file_name, AtFlags::empty());
    }
    #[cfg(not(unix))]
    {
        let _ = (workspace, run_components, pinned_run_identity, file_name);
    }
}

pub async fn run_exploratory_probe_with_launch_hook<F>(
    workspace: &Path,
    options: &ProbeOptions,
    on_staged_before_launch: Option<F>,
) -> CoreResult<Value>
where
    F: FnOnce() -> CoreResult<()>,
{
    validate_identifier_token("id", &options.id)?;
    if options.question.trim().is_empty() {
        return Err(CoreError::Usage("probe question must not be empty".into()));
    }
    validate_positive_timeout(options.timeout_seconds)?;
    if options.stream_limit_bytes == 0 {
        return Err(CoreError::Usage(
            "stream_limit_bytes must be greater than zero".into(),
        ));
    }
    let output_dir_rel = normalize_safe_rel_path("output_dir", &options.output_dir, true)?;

    let has_any_program_flag = options.cycle_id.is_some()
        || options.program_path.is_some()
        || !options.read_outputs.is_empty();
    let (validated_cycle_id, validated_program_path) = if has_any_program_flag {
        let (Some(raw_cycle), Some(raw_prog)) =
            (options.cycle_id.as_deref(), options.program_path.as_deref())
        else {
            return Err(CoreError::Usage(
                "--cycle-id and --program-path must both be provided together".into(),
            ));
        };
        if raw_cycle.trim().is_empty() || raw_prog.trim().is_empty() {
            return Err(CoreError::Usage(
                "--cycle-id and --program-path must both be provided together".into(),
            ));
        }
        if raw_cycle != raw_cycle.trim() {
            return Err(CoreError::Validation(format!(
                "invalid cycle_id '{raw_cycle}': cycle_id must not contain leading or trailing whitespace"
            )));
        }
        validate_identifier_token("cycle_id", raw_cycle)?;
        if raw_prog != raw_prog.trim() {
            return Err(CoreError::Validation(format!(
                "invalid program_path '{raw_prog}': program_path must not contain leading or trailing whitespace"
            )));
        }
        let norm_prog = normalize_safe_rel_path("program_path", raw_prog, false)?;
        if is_sealed_source_rel_path(&norm_prog) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing sealed artifact path '{norm_prog}' for probe program_path"
            )));
        }
        (Some(raw_cycle.to_string()), Some(norm_prog))
    } else {
        (None, None)
    };

    let validated_read_outputs = normalize_probe_read_outputs(&options.read_outputs)?;

    // P1-5: Serialize sequential and concurrent invocations of the same logical probe ID
    // before checking terminal replay or creating any staged run directory.
    let ws_lock = workspace.to_path_buf();
    let id_lock = options.id.clone();
    let _probe_lock =
        tokio::task::spawn_blocking(move || acquire_probe_lock_blocking(&ws_lock, &id_lock))
            .await
            .map_err(|e| CoreError::Validation(format!("probe lock worker panicked: {e}")))??;

    let store = ResearchStore::open(workspace, false)?;
    let snapshot = store.load_snapshot()?;
    let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;

    // Check existing terminal probe replay / conflict BEFORE reading potentially deleted scripts
    // or staging a new run directory (P1-5, P1-6).
    let normalize_probe_caller_path = |raw_path: &Path| -> String {
        let abs = if raw_path.is_absolute() {
            raw_path.to_path_buf()
        } else {
            cwd.join(raw_path)
        };
        let norm = normalize_lexical_path(&abs);
        let ws_norm = normalize_lexical_path(workspace);
        if let Ok(rel) = norm.strip_prefix(&ws_norm) {
            rel.to_string_lossy().replace('\\', "/")
        } else {
            norm.to_string_lossy().replace('\\', "/")
        }
    };
    if let Some(existing_probe) = snapshot.get_record("probe", &options.id) {
        let saved_id = existing_probe.get("request_identity");
        let saved_script_name = saved_id
            .and_then(|v| v.get("script_name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let saved_script_orig_path = saved_id
            .and_then(|v| v.get("script_original_path"))
            .and_then(Value::as_str);
        let saved_script_sha = saved_id
            .and_then(|v| v.get("script_sha256"))
            .and_then(Value::as_str);
        let saved_interpreter = saved_id
            .and_then(|v| v.get("interpreter"))
            .and_then(Value::as_str);
        let saved_stream_limit = saved_id
            .and_then(|v| v.get("stream_limit_bytes"))
            .and_then(Value::as_u64);
        let saved_inputs: Vec<(Option<&str>, Option<&str>, Option<&str>)> = saved_id
            .and_then(|v| v.get("inputs"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        (
                            item.get("original_path").and_then(Value::as_str),
                            item.get("staged_name").and_then(Value::as_str),
                            item.get("sha256").and_then(Value::as_str),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let req_script_name = options
            .script
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let req_script_orig_path = normalize_probe_caller_path(&options.script);
        let base_matches = existing_probe.get("question").and_then(Value::as_str)
            == Some(options.question.as_str())
            && existing_probe.get("observation").and_then(Value::as_str)
                == Some(options.observation.as_str())
            && existing_probe.get("cycle_id").and_then(Value::as_str)
                == validated_cycle_id.as_deref()
            && existing_probe.get("program_path").and_then(Value::as_str)
                == validated_program_path.as_deref()
            && saved_id
                .and_then(|v| v.get("output_dir"))
                .and_then(Value::as_str)
                == Some(output_dir_rel.as_str())
            && saved_id
                .and_then(|v| v.get("timeout_seconds"))
                .and_then(Value::as_f64)
                .map(f64::to_bits)
                == Some(options.timeout_seconds.to_bits())
            && saved_stream_limit == Some(options.stream_limit_bytes)
            && saved_id.and_then(|v| v.get("read_outputs")) == Some(&json!(validated_read_outputs))
            && saved_script_name == req_script_name
            && saved_script_orig_path.is_none_or(|saved| saved == req_script_orig_path.as_str())
            && saved_inputs.len() == options.inputs.len();
        let files_match = if !base_matches {
            false
        } else {
            let script_ok = match read_non_sealed_regular_file(
                workspace,
                &cwd,
                &options.script,
                "probe script",
            ) {
                Ok((_, bytes)) => {
                    let interp = detect_probe_interpreter(&options.script, &bytes);
                    saved_script_sha.is_some_and(|sha| compute_sha256_hex(&bytes) == sha)
                        && saved_interpreter == Some(interp.as_str())
                }
                Err(CoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                    // Deleted-file replay requires exact original recorded path identity (P1-6).
                    saved_script_orig_path == Some(req_script_orig_path.as_str())
                }
                Err(err) => return Err(err),
            };
            let mut inputs_ok = script_ok;
            if inputs_ok {
                for (idx, input_path) in options.inputs.iter().enumerate() {
                    let (saved_orig_opt, saved_name_opt, saved_sha_opt) = saved_inputs[idx];
                    let req_name = input_path.file_name().and_then(|s| s.to_str());
                    let req_orig = normalize_probe_caller_path(input_path);
                    if saved_name_opt != req_name {
                        inputs_ok = false;
                        break;
                    }
                    // P2-1: Compare normalized original path unconditionally before reading live
                    // files so two existing files with identical basename and bytes in different
                    // directories fail replay with request_id_conflict.
                    if let Some(saved_orig) = saved_orig_opt
                        && saved_orig != req_orig.as_str()
                    {
                        inputs_ok = false;
                        break;
                    }
                    match read_non_sealed_regular_file(workspace, &cwd, input_path, "probe input") {
                        Ok((_, bytes)) => {
                            if saved_sha_opt != Some(compute_sha256_hex(&bytes).as_str()) {
                                inputs_ok = false;
                                break;
                            }
                        }
                        Err(CoreError::Io { source, .. })
                            if source.kind() == io::ErrorKind::NotFound =>
                        {
                            // Deleted-input replay only permitted when original recorded path matches (P1-6).
                            if saved_orig_opt != Some(req_orig.as_str()) {
                                inputs_ok = false;
                                break;
                            }
                        }
                        Err(err) => return Err(err),
                    }
                }
            }
            inputs_ok
        };
        if !files_match {
            return Err(CoreError::Validation(format!(
                "request_id_conflict: probe '{}' already exists with different parameters or inputs",
                options.id
            )));
        }
        if let Some(term_err) = existing_probe
            .get("terminal_error")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Err(CoreError::Validation(term_err.to_string()));
        }
        let finish_req = format!("probe:{}", options.id);
        if let Some(receipt) = snapshot.receipts.get(&finish_req) {
            return Ok(receipt.response.clone());
        }
        return Ok(json!({
            "revision": snapshot.revision,
            "result": existing_probe.clone(),
        }));
    }
    // Check for an existing non-terminal launch reservation under the same logical probe ID (P1-5).
    if snapshot
        .list_kind("probe_launch")
        .into_iter()
        .any(|(_k, rec)| {
            rec.get("id").and_then(Value::as_str) == Some(options.id.as_str())
                || rec.get("probe_id").and_then(Value::as_str) == Some(options.id.as_str())
        })
    {
        return Err(CoreError::Validation(format!(
            "probe_interrupted_recovery_required: probe '{}' already has an unfinished launch without a terminal outcome; use a new --id",
            options.id
        )));
    }

    if let Some(cycle_id) = validated_cycle_id.as_deref() {
        ensure_preplan_cycle_unfrozen(
            cycle_id,
            &snapshot.list_kind("cycle_plan"),
            &snapshot.list_kind("execution_admission"),
        )?;
    }

    // Resolve probe script and inputs ONCE against process cwd (matching documented CLI contract)
    // and enforce the sealed-artifact guard through the common guarded reader (P1-6).
    let (resolved_script, script_bytes) =
        read_non_sealed_regular_file(workspace, &cwd, &options.script, "probe script")?;
    let script_sha256 = compute_sha256_hex(&script_bytes);
    let script_name = resolved_script
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| {
            CoreError::Usage(format!(
                "invalid probe script file name: {}",
                options.script.display()
            ))
        })?
        .to_string();

    let script_original_path = normalize_probe_caller_path(&options.script);
    let interpreter = detect_probe_interpreter(&options.script, &script_bytes);
    let mut staged_inputs: Vec<(String, Vec<u8>)> = Vec::with_capacity(options.inputs.len());
    let mut input_identities: Vec<Value> = Vec::with_capacity(options.inputs.len());
    for (idx, input_path) in options.inputs.iter().enumerate() {
        let (resolved_input, bytes) =
            read_non_sealed_regular_file(workspace, &cwd, input_path, "probe input")?;
        let name = resolved_input
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| {
                CoreError::Usage(format!(
                    "invalid probe input file name: {}",
                    input_path.display()
                ))
            })?;
        let sha = compute_sha256_hex(&bytes);
        input_identities.push(json!({
            "original_path": normalize_probe_caller_path(input_path),
            "staged_name": name,
            "sha256": sha,
        }));
        staged_inputs.push((format!("inputs/{idx}/{name}"), bytes));
    }
    let request_identity = json!({
        "id": options.id,
        "question": options.question,
        "observation": options.observation,
        "output_dir": output_dir_rel,
        "timeout_seconds": options.timeout_seconds,
        "stream_limit_bytes": options.stream_limit_bytes,
        "interpreter": interpreter,
        "cycle_id": validated_cycle_id,
        "program_path": validated_program_path,
        "read_outputs": validated_read_outputs,
        "script_original_path": script_original_path,
        "script_name": script_name,
        "script_sha256": script_sha256,
        "inputs": input_identities,
    });

    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let run_tag = format!("run-{now_nanos}-{pid}");
    let run_key = format!("{}:{run_tag}", options.id);
    let outputs_unread = validated_cycle_id.is_some() && validated_read_outputs.is_empty();
    let run_dir_components = ["research", "probes", options.id.as_str(), run_tag.as_str()];
    let run_dir = ensure_confined_dir_chain(workspace, &run_dir_components)?;
    let pinned_run_dir_identity = capture_confined_dir_identity(workspace, &run_dir_components)?;
    // P1-5: Persist the sealed-run marker BEFORE child launch so interrupted or failed
    // completion-only probes can never leave readable plaintext under an unmarked directory.
    if outputs_unread {
        let marker_path = run_dir.join(SEALED_PROBE_MARKER_FILE_NAME);
        write_atomic_bytes(&marker_path, b"sealed\n", false)?;
        #[cfg(unix)]
        {
            fs::set_permissions(&marker_path, fs::Permissions::from_mode(0o400))
                .map_err(|e| CoreError::format_io(&marker_path, e))?;
        }
    }
    let work_dir = ensure_confined_dir_chain(
        workspace,
        &["research", "probes", &options.id, &run_tag, "work"],
    )?;
    let prog_rel = format!("program/{script_name}");
    stage_readonly_file(&work_dir.join(&prog_rel), &script_bytes)?;
    for (rel, bytes) in &staged_inputs {
        stage_readonly_file(&work_dir.join(rel), bytes)?;
    }

    let mut scan_root_owned: Vec<String> = vec![
        "research".to_string(),
        "probes".to_string(),
        options.id.clone(),
        run_tag.clone(),
        "work".to_string(),
    ];
    if output_dir_rel != "." {
        for comp in output_dir_rel.split('/').filter(|s| !s.is_empty()) {
            scan_root_owned.push(comp.to_string());
        }
    }
    let scan_root_components: Vec<&str> = scan_root_owned.iter().map(String::as_str).collect();
    let _scan_root = ensure_confined_dir_chain(workspace, &scan_root_components)?;
    let (pinned_scan_identity, before_tree) =
        snapshot_output_tree_confined(workspace, &scan_root_components, None, false)?;

    let config_doc = json!({
        "id": options.id,
        "question": options.question,
        "script": prog_rel,
        "inputs": staged_inputs.iter().map(|(rel, _)| rel.clone()).collect::<Vec<_>>(),
        "output_dir": output_dir_rel,
        "timeout_seconds": options.timeout_seconds,
        "cycle_id": validated_cycle_id,
        "program_path": validated_program_path,
        "read_outputs": validated_read_outputs,
        "outputs_unread": outputs_unread,
        "interpreter": interpreter,
    });
    let config_sha256 =
        write_canonical_json_file(&run_dir.join("config.json"), &config_doc, false)?;

    if let Some(hook) = on_staged_before_launch {
        hook()?;
    }

    // Commit durable probe_intent and probe_launch BEFORE spawning child using deterministic
    // managed request IDs (probe-launch:<id>) keyed by logical probe ID (P1-5, P1-6).
    let launch_req = format!("probe-launch:{}", options.id);
    let _ = store.mutate_serialized(
        "probe.launch",
        json!({
            "id": options.id,
            "run_tag": run_tag,
            "config_sha256": config_sha256,
            "request_identity": request_identity,
        }),
        &launch_req,
        |tx, _| {
            if tx.get_record("probe", &options.id).is_some()
                || tx.get_record("probe_launch", &options.id).is_some()
            {
                return Err(CoreError::Validation(format!(
                    "request_id_conflict: probe '{}' was already launched concurrently",
                    options.id
                )));
            }
            if let Some(cycle_id) = validated_cycle_id.as_deref() {
                ensure_preplan_cycle_unfrozen(
                    cycle_id,
                    &tx.list_kind("cycle_plan"),
                    &tx.list_kind("execution_admission"),
                )?;
            }
            tx.put_record(
                "probe_intent",
                &options.id,
                json!({
                    "id": options.id,
                    "run_key": run_key,
                    "probe_id": options.id,
                    "question": options.question,
                    "cycle_id": validated_cycle_id,
                    "program_path": validated_program_path,
                    "outputs_unread": outputs_unread,
                    "request_identity": request_identity,
                }),
            )?;
            tx.put_record(
                "probe_launch",
                &options.id,
                json!({
                    "id": options.id,
                    "run_key": run_key,
                    "probe_id": options.id,
                    "config_sha256": config_sha256,
                    "run_dir": format!("research/probes/{}/{run_tag}", options.id),
                    "outputs_unread": outputs_unread,
                    "sealed_run_dir": outputs_unread,
                    "request_identity": request_identity,
                }),
            )?;
            Ok(json!({"id": options.id, "run_key": run_key}))
        },
    )?;

    let stdout_path = run_dir.join("stdout");
    let stderr_path = run_dir.join("stderr");
    let mut args = Vec::with_capacity(1 + staged_inputs.len());
    args.push(prog_rel.clone());
    for (rel, _) in &staged_inputs {
        args.push(rel.clone());
    }
    let exec_result = execute_capped_command(CappedCommandParams {
        program: &interpreter,
        args: &args,
        work_dir: &work_dir,
        stdout_path: &stdout_path,
        stderr_path: &stderr_path,
        timeout_seconds: options.timeout_seconds,
        stream_limit_bytes: options.stream_limit_bytes,
        seed: None,
        spawn_marker: None,
    })
    .await;

    // P1-6: Unified post-launch finalization path. Accumulate every execution, log-integrity,
    // confined-capture, artifact-storage, and read-disclosure diagnostic without skipping
    // durable failure accounting or fabricating artifact references.
    let mut post_launch_errors: Vec<CoreError> = Vec::new();
    let mut diagnostics: Vec<String> = Vec::new();
    let mut capture_failure: Option<String> = None;
    let mut stdout_ref: Option<ArtifactRef> = None;
    let mut stderr_ref: Option<ArtifactRef> = None;
    let mut captured_digests: BTreeMap<String, String> = BTreeMap::new();
    let mut captured_outputs: Vec<Value> = Vec::new();
    let mut captured_output_rels: Vec<String> = Vec::new();
    let mut artifact_entries: Vec<Value> = Vec::new();
    let mut stream_drain_incomplete = false;
    let mut observed_status = "failed".to_string();
    let mut observed_exit_code: Option<i32> = None;
    let mut observed_duration_s: f64 = 0.0;

    match exec_result {
        Ok(outcome) => {
            observed_status = outcome.status.clone();
            observed_exit_code = outcome.exit_code;
            observed_duration_s = outcome.duration_s;
            stream_drain_incomplete =
                outcome.stdout_capture.drain_incomplete || outcome.stderr_capture.drain_incomplete;

            let mut log_integrity_ok = true;
            if let Err(err) =
                verify_pumped_log_file_integrity(&run_dir, "stdout", &outcome.stdout_capture)
            {
                log_integrity_ok = false;
                let msg = err.to_string();
                diagnostics.push(msg.clone());
                if capture_failure.is_none() {
                    capture_failure = Some(msg);
                }
                post_launch_errors.push(err);
            }
            if let Err(err) =
                verify_pumped_log_file_integrity(&run_dir, "stderr", &outcome.stderr_capture)
            {
                log_integrity_ok = false;
                let msg = err.to_string();
                diagnostics.push(msg.clone());
                if capture_failure.is_none() {
                    capture_failure = Some(msg);
                }
                post_launch_errors.push(err);
            }

            let (after_tree, tree_capture_ok) = match snapshot_output_tree_confined(
                workspace,
                &scan_root_components,
                Some(pinned_scan_identity),
                true,
            ) {
                Ok((_, tree)) => (tree, true),
                Err(err) => {
                    let msg = err.to_string();
                    diagnostics.push(msg.clone());
                    if capture_failure.is_none() {
                        capture_failure = Some(msg);
                    }
                    post_launch_errors.push(err);
                    (BTreeMap::new(), false)
                }
            };

            let artifacts = store.build_artifact_store();
            if log_integrity_ok {
                match store_probe_blob(
                    &artifacts,
                    &outcome.stdout_capture.bytes,
                    "text/plain",
                    outputs_unread,
                ) {
                    Ok(aref) => {
                        captured_digests.insert("stdout".to_string(), aref.sha256.clone());
                        artifact_entries.push(json!({"role": "stdout", "artifact": aref}));
                        stdout_ref = Some(aref);
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        diagnostics.push(msg.clone());
                        if capture_failure.is_none() {
                            capture_failure = Some(msg);
                        }
                        post_launch_errors.push(err);
                    }
                }
                match store_probe_blob(
                    &artifacts,
                    &outcome.stderr_capture.bytes,
                    "text/plain",
                    outputs_unread,
                ) {
                    Ok(aref) => {
                        captured_digests.insert("stderr".to_string(), aref.sha256.clone());
                        artifact_entries.push(json!({"role": "stderr", "artifact": aref}));
                        stderr_ref = Some(aref);
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        diagnostics.push(msg.clone());
                        if capture_failure.is_none() {
                            capture_failure = Some(msg);
                        }
                        post_launch_errors.push(err);
                    }
                }
            }

            if tree_capture_ok {
                for (rel, after_file) in &after_tree {
                    let changed = before_tree.get(rel).is_none_or(|prev| {
                        prev.mtime_ns != after_file.mtime_ns || prev.sha256 != after_file.sha256
                    });
                    if !changed {
                        continue;
                    }
                    let media = guess_media_type(rel);
                    match store_probe_blob(&artifacts, &after_file.bytes, media, outputs_unread) {
                        Ok(aref) => {
                            let run_rel = if output_dir_rel == "." {
                                format!("work/{rel}")
                            } else {
                                format!("work/{output_dir_rel}/{rel}")
                            };
                            captured_digests.insert(run_rel, aref.sha256.clone());
                            captured_outputs.push(json!({"path": rel, "artifact": aref}));
                            captured_output_rels.push(rel.clone());
                            artifact_entries
                                .push(json!({"role": "output", "path": rel, "artifact": aref}));
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            diagnostics.push(msg.clone());
                            if capture_failure.is_none() {
                                capture_failure = Some(msg);
                            }
                            post_launch_errors.push(err);
                        }
                    }
                }
            }

            // Purge plaintext copies for completion-only probes through pinned confined
            // descriptors on both success and failure (P1-6).
            if outputs_unread {
                remove_confined_probe_run_file(
                    workspace,
                    &run_dir_components,
                    pinned_run_dir_identity,
                    "stdout",
                );
                remove_confined_probe_run_file(
                    workspace,
                    &run_dir_components,
                    pinned_run_dir_identity,
                    "stderr",
                );
                if tree_capture_ok {
                    for rel in &captured_output_rels {
                        remove_confined_probe_output_file(
                            workspace,
                            &scan_root_components,
                            pinned_scan_identity,
                            rel,
                        );
                    }
                }
            }
        }
        Err(exec_err) => {
            let msg = exec_err.to_string();
            diagnostics.push(msg.clone());
            capture_failure = Some(msg);
            post_launch_errors.push(exec_err);
            if outputs_unread {
                remove_confined_probe_run_file(
                    workspace,
                    &run_dir_components,
                    pinned_run_dir_identity,
                    "stdout",
                );
                remove_confined_probe_run_file(
                    workspace,
                    &run_dir_components,
                    pinned_run_dir_identity,
                    "stderr",
                );
            }
        }
    }

    let mut resolved_read_outputs: Vec<Value> = Vec::with_capacity(validated_read_outputs.len());
    let mut missing_read_outputs: Vec<String> = Vec::new();
    for declared_path in &validated_read_outputs {
        if let Some(sha) = captured_digests.get(declared_path) {
            resolved_read_outputs.push(json!({
                "path": declared_path,
                "sha256": sha,
            }));
        } else {
            missing_read_outputs.push(declared_path.clone());
        }
    }
    if !missing_read_outputs.is_empty() {
        let first = &missing_read_outputs[0];
        let miss_err = CoreError::Validation(format!(
            "probe_read_output_missing: declared read_output '{first}' was not produced by probe '{}' (missing: {:?})",
            options.id, missing_read_outputs
        ));
        diagnostics.push(miss_err.to_string());
        post_launch_errors.push(miss_err);
    }

    let primary_post_launch_error = if post_launch_errors.is_empty() {
        None
    } else if post_launch_errors.len() == 1 {
        post_launch_errors.into_iter().next()
    } else {
        let combined = diagnostics.join("; ");
        Some(CoreError::Validation(combined))
    };

    let has_post_launch_failure = primary_post_launch_error.is_some();
    let diagnostic = primary_post_launch_error
        .as_ref()
        .map(ToString::to_string)
        .or_else(|| capture_failure.clone());
    let terminal_status = if has_post_launch_failure {
        "failed"
    } else {
        observed_status.as_str()
    };
    let exit_status = if has_post_launch_failure {
        Value::String("failed".into())
    } else {
        match observed_status.as_str() {
            "timed_out" => Value::String("timed_out".into()),
            "partial" => Value::String("output_bound".into()),
            "completed" => Value::Number(0.into()),
            _ => observed_exit_code.map_or_else(|| Value::String("failed".into()), |c| json!(c)),
        }
    };

    let mut terminal_doc = json!({
        "status": terminal_status,
        "exit_code": observed_exit_code,
        "exit_status": exit_status,
        "duration_s": observed_duration_s,
        "config_sha256": config_sha256,
        "outputs_unread": outputs_unread,
        "sealed_run_dir": outputs_unread,
        "capture_failure": capture_failure,
        "requested_read_outputs": validated_read_outputs,
        "missing_read_outputs": missing_read_outputs,
        "diagnostics": diagnostics,
        "diagnostic": diagnostic,
        "runtime": build_runtime_json(),
    });
    if stream_drain_incomplete && let Some(obj) = terminal_doc.as_object_mut() {
        obj.insert("stream_drain_incomplete".into(), Value::Bool(true));
    }
    if verify_existing_confined_dir_chain(workspace, &["research", "probes", &options.id, &run_tag])
        .is_ok()
    {
        let _ = write_canonical_json_file(&run_dir.join("terminal.json"), &terminal_doc, false);
    }

    let terminal_error_str = primary_post_launch_error.as_ref().map(ToString::to_string);
    let probe_record = json!({
        "id": options.id,
        "run_key": run_key,
        "run_dir": format!("research/probes/{}/{run_tag}", options.id),
        "question": options.question,
        "observation": options.observation,
        "cycle_id": validated_cycle_id,
        "program_path": validated_program_path,
        "status": terminal_status,
        "exit_code": observed_exit_code,
        "read_outputs": resolved_read_outputs,
        "requested_read_outputs": validated_read_outputs,
        "missing_read_outputs": missing_read_outputs,
        "outputs_unread": outputs_unread,
        "sealed_run_dir": outputs_unread,
        "exit_status": exit_status,
        "duration_s": observed_duration_s,
        "stdout": stdout_ref,
        "stderr": stderr_ref,
        "outputs": captured_outputs,
        "capture_failure": capture_failure,
        "diagnostics": diagnostics,
        "diagnostic": diagnostic,
        "terminal_error": terminal_error_str,
        "request_identity": request_identity,
    });

    let finish_req = format!("probe:{}", options.id);
    let committed = store.mutate_serialized(
        "probe.record",
        json!({"id": options.id, "run_key": run_key, "request_identity": request_identity}),
        &finish_req,
        |tx, _| {
            tx.put_record(
                "probe_artifact",
                &options.id,
                json!({
                    "id": options.id,
                    "run_key": run_key,
                    "probe_id": options.id,
                    "run_dir": format!("research/probes/{}/{run_tag}", options.id),
                    "sealed": outputs_unread,
                    "artifacts": artifact_entries,
                }),
            )?;
            tx.put_record("probe", &options.id, probe_record.clone())?;
            Ok(probe_record)
        },
    )?;
    if let Some(err) = primary_post_launch_error {
        return Err(err);
    }
    Ok(committed)
}

fn write_runner_alive(sync_root: &Path) -> CoreResult<()> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let content = format!("{now_secs:.3}\n");
    write_atomic_bytes(&sync_root.join("RUNNER_ALIVE"), content.as_bytes(), true)
}

fn generate_worker_nonce(job_id: &str, ordinal: usize) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seed = format!("{}:{}:{}:{ordinal}", std::process::id(), nanos, job_id);
    let hex_digest = compute_sha256_hex(seed.as_bytes());
    hex_digest[..24].to_string()
}

fn verify_colab_job(job_dir: &Path, job_id: &str) -> Option<(Value, String, String)> {
    let ready_bytes = read_regular_file(&job_dir.join("READY")).ok()?;
    let ready_sha = String::from_utf8(ready_bytes).ok()?.trim().to_string();
    let job_bytes = read_regular_file(&job_dir.join("job.json")).ok()?;
    let job_raw = String::from_utf8(job_bytes).ok()?;
    let job_doc = parse_strict_json(&job_raw, 64).ok()?;

    if job_doc.get("schema_version").and_then(Value::as_u64) != Some(2) {
        return None;
    }
    if job_doc.get("job_id").and_then(Value::as_str) != Some(job_id) {
        return None;
    }
    let admission_id = job_doc
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if validate_identifier_token("admission_id", admission_id).is_err() {
        return None;
    }
    if compute_canonical_digest(&job_doc).ok()? != ready_sha {
        return None;
    }
    let config = job_doc.get("config")?;
    if let Some(cfg_adm) = config.get("admission_id").filter(|v| !v.is_null())
        && cfg_adm.as_str().map(str::trim) != Some(admission_id)
    {
        return None;
    }
    let declared_config_sha = job_doc
        .get("config_sha256")
        .and_then(Value::as_str)?
        .to_string();
    if compute_canonical_digest(config).ok()? != declared_config_sha {
        return None;
    }
    Some((job_doc, ready_sha, declared_config_sha))
}

struct ColabReleaseContext<'a> {
    sync_root: &'a Path,
    job_dir: &'a Path,
    job_id: &'a str,
    job_doc: &'a Value,
    job_sha: &'a str,
    config_sha: &'a str,
    worker: &'a Value,
    nonce: &'a str,
    stream_limit_bytes: u64,
}

enum ColabReleaseOutcome {
    NotReady,
    Executed,
    ActiveReservation(Value),
}

fn validate_colab_started_marker_doc(
    job_dir: &Path,
    job_id: &str,
    job_sha: &str,
    nonce: &str,
) -> CoreResult<bool> {
    let started_path = job_dir.join(format!("STARTED-{nonce}"));
    match fs::symlink_metadata(&started_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: STARTED-{nonce} for colab job '{job_id}' must be a regular non-symlink file"
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: failed to inspect STARTED-{nonce} for colab job '{job_id}': {err}"
            )));
        }
    }
    let started_bytes = read_regular_file(&started_path).map_err(|err| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: failed to read STARTED-{nonce} for colab job '{job_id}': {err}"
        ))
    })?;
    let started_raw = String::from_utf8(started_bytes).map_err(|err| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: STARTED-{nonce} for colab job '{job_id}' is not valid UTF-8: {err}"
        ))
    })?;
    let started_doc = parse_strict_json(&started_raw, 16).map_err(|err| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: STARTED-{nonce} for colab job '{job_id}' contains invalid JSON: {err}"
        ))
    })?;
    if started_doc.get("job_sha256").and_then(Value::as_str) != Some(job_sha)
        || started_doc.get("worker_nonce").and_then(Value::as_str) != Some(nonce)
    {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: STARTED-{nonce} for colab job '{job_id}' has mismatched job_sha256 or worker_nonce"
        )));
    }
    Ok(true)
}

fn inspect_existing_colab_reservation(
    sync_root: &Path,
    job_dir: &Path,
    job_id: &str,
    job_sha: &str,
    nonce: &str,
) -> CoreResult<Option<Value>> {
    if !validate_colab_started_marker_doc(job_dir, job_id, job_sha, nonce)? {
        return Ok(None);
    }
    let work_check = verify_existing_confined_dir_chain(sync_root, &["_work", job_id, nonce]);
    match work_check {
        Ok(Some(work_path)) => Ok(Some(json!({
            "job_id": job_id,
            "worker_nonce": nonce,
            "classification": "active_reservation",
            "work_dir": work_path.display().to_string(),
        }))),
        Ok(None) => Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: STARTED-{nonce} exists for colab job '{job_id}' without its confined _work reservation directory"
        ))),
        Err(err) => Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: STARTED-{nonce} reservation for colab job '{job_id}' failed confinement verification: {err}"
        ))),
    }
}

async fn execute_released_colab_job(
    ctx: &ColabReleaseContext<'_>,
) -> CoreResult<ColabReleaseOutcome> {
    let go_path = ctx.job_dir.join(format!("GO-{}", ctx.nonce));
    let started_path = ctx.job_dir.join(format!("STARTED-{}", ctx.nonce));
    let result_dir = ctx.sync_root.join("results").join(ctx.job_id);
    if result_dir.join("DONE").exists() {
        return Ok(ColabReleaseOutcome::NotReady);
    }
    if let Some(active_diag) = inspect_existing_colab_reservation(
        ctx.sync_root,
        ctx.job_dir,
        ctx.job_id,
        ctx.job_sha,
        ctx.nonce,
    )? {
        return Ok(ColabReleaseOutcome::ActiveReservation(active_diag));
    }
    if !go_path.is_file() {
        return Ok(ColabReleaseOutcome::NotReady);
    }

    let go_bytes = read_regular_file(&go_path)?;
    let go_raw = String::from_utf8(go_bytes)
        .map_err(|e| CoreError::Validation(format!("invalid UTF-8 in GO file: {e}")))?;
    let go_doc = parse_strict_json(&go_raw, 64)?;
    let Some(job_admission_id) = ctx
        .job_doc
        .get("admission_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(ColabReleaseOutcome::NotReady);
    };
    if ctx.worker.get("job_sha256").and_then(Value::as_str) != Some(ctx.job_sha)
        || go_doc
            .get("admission_id")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(job_admission_id)
        || go_doc.get("job_sha256").and_then(Value::as_str) != Some(ctx.job_sha)
        || encode_canonical_json(go_doc.get("worker").unwrap_or(&Value::Null))?
            != encode_canonical_json(ctx.worker)?
    {
        return Ok(ColabReleaseOutcome::NotReady);
    }

    // Validate the complete Colab staging manifest, verified script membership, sealed-source
    // boundaries, and output namespaces BEFORE creating the durable STARTED marker (P1-E, P1-F).
    let config = ctx
        .job_doc
        .get("config")
        .ok_or_else(|| CoreError::Validation("colab job missing config object".into()))?;
    let script_raw = config
        .get("script")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Validation("colab config missing script".into()))?;
    let script_rel = normalize_safe_rel_path("config.script", script_raw, false)?;
    if is_sealed_source_rel_path(&script_rel) {
        return Err(CoreError::Validation(format!(
            "artifact_sealed: refusing sealed artifact path '{script_rel}' as colab script"
        )));
    }
    let stem = Path::new(&script_rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("run")
        .to_string();
    let interpreter = config
        .get("interpreter")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("python3")
        .to_string();
    let timeout_seconds = config
        .get("timeout_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_RUN_TIMEOUT_SECS);
    validate_positive_timeout(timeout_seconds)?;
    let seed = config.get("seed").and_then(Value::as_i64);

    let raw_declared_outputs: Option<Vec<String>> = match config.get("declared_outputs") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => Some(
            arr.iter()
                .map(|v| {
                    v.as_str().map(str::to_string).ok_or_else(|| {
                        CoreError::Validation(
                            "colab config declared_outputs entries must be strings".into(),
                        )
                    })
                })
                .collect::<CoreResult<Vec<String>>>()?,
        ),
        Some(_) => {
            return Err(CoreError::Validation(
                "colab config declared_outputs must be an array".into(),
            ));
        }
    };
    let raw_outputs: Option<Vec<RunOutputEntry>> = match config.get("outputs") {
        None | Some(Value::Null) => None,
        Some(val) => Some(
            serde_json::from_value(val.clone())
                .map_err(|e| CoreError::Validation(format!("colab config outputs invalid: {e}")))?,
        ),
    };
    let (declared_outputs, output_specs) =
        normalize_run_outputs(raw_declared_outputs.as_deref(), raw_outputs.as_deref())?;
    let metric_output = match config.get("metric_output").filter(|v| !v.is_null()) {
        Some(val) => {
            let raw = val.as_str().ok_or_else(|| {
                CoreError::Validation("colab config metric_output must be a string".into())
            })?;
            Some(normalize_safe_rel_path("config.metric_output", raw, false)?)
        }
        None => None,
    };

    let files = config
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Validation("colab config missing verified 'files' array".into())
        })?;
    let mut verified_files: Vec<(String, Vec<u8>)> = Vec::with_capacity(files.len());
    let mut staged_paths: Vec<String> = Vec::with_capacity(files.len());
    let mut verified_script_count = 0usize;
    for item in files {
        let rel_raw = item
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Validation("colab file entry missing path".into()))?;
        let expected_sha = item
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Validation("colab file entry missing sha256".into()))?;
        let rel = normalize_safe_rel_path("config.files.path", rel_raw, false)?;
        if is_sealed_source_rel_path(&rel) {
            return Err(CoreError::Validation(format!(
                "artifact_sealed: refusing sealed artifact path '{rel}' in colab config.files"
            )));
        }
        if staged_paths
            .iter()
            .any(|existing| paths_collide_in_stage_tree(existing, &rel))
        {
            return Err(CoreError::Validation(format!(
                "staging_collision: duplicate or overlapping colab staged path '{rel}'"
            )));
        }
        let src = verify_no_symlink_components(ctx.job_dir, &rel)?;
        let bytes = read_regular_file(&src)?;
        if compute_sha256_hex(&bytes) != expected_sha {
            return Err(CoreError::Validation(format!(
                "colab input digest mismatch for '{rel}'"
            )));
        }
        if rel == script_rel {
            verified_script_count += 1;
        }
        staged_paths.push(rel.clone());
        verified_files.push((rel, bytes));
    }
    if verified_script_count != 1 {
        return Err(CoreError::Validation(format!(
            "colab_script_unverified: colab config script '{script_rel}' must appear exactly once in verified config.files (found {verified_script_count})"
        )));
    }
    // Share the local runner's combined staging/output namespace validation before committing STARTED (P2-B, P1-E).
    validate_staging_and_output_namespaces(
        &staged_paths,
        &declared_outputs,
        metric_output.as_deref(),
        &stem,
    )?;

    let work_job_root = ensure_confined_dir_chain(ctx.sync_root, &["_work", ctx.job_id])?;
    let work_parent = work_job_root.join(ctx.nonce);
    // Reserve the exclusive work directory atomically BEFORE committing STARTED-{nonce} (P1-8, P2-2).
    // If an existing reservation is encountered, classify it explicitly without corrupting it.
    fs::create_dir(&work_parent).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            if started_path.exists() {
                CoreError::Validation(format!(
                    "colab_workspace_active_reservation: exclusive colab work directory '{}' is already reserved by an active STARTED marker",
                    work_parent.display()
                ))
            } else if fs::symlink_metadata(&work_parent)
                .map(|m| m.file_type().is_symlink() || !m.is_dir())
                .unwrap_or(true)
            {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: colab work reservation '{}' is not a regular directory",
                    work_parent.display()
                ))
            } else {
                CoreError::Validation(format!(
                    "colab_workspace_orphaned_reservation: orphaned colab work reservation '{}' exists without a STARTED marker; operator recovery required",
                    work_parent.display()
                ))
            }
        } else {
            CoreError::format_io(&work_parent, e)
        }
    })?;

    let started_doc = encode_canonical_json(&json!({
        "job_sha256": ctx.job_sha,
        "worker_nonce": ctx.nonce,
    }))?;
    match create_exclusive_private_file(&started_path, started_doc.as_bytes()) {
        Ok(true) => {}
        Ok(false) => {
            let _ = fs::remove_dir(&work_parent);
            return Ok(ColabReleaseOutcome::ActiveReservation(json!({
                "job_id": ctx.job_id,
                "worker_nonce": ctx.nonce,
                "classification": "active_reservation",
            })));
        }
        Err(err) => {
            let _ = fs::remove_dir(&work_parent);
            return Err(err);
        }
    }

    let work_dir = work_parent.join("work");
    fs::create_dir(&work_dir).map_err(|e| CoreError::format_io(&work_dir, e))?;
    for sub in RESERVED_STAGING_DIRS {
        let sub_dir = work_dir.join(sub);
        fs::create_dir(&sub_dir).map_err(|e| CoreError::format_io(&sub_dir, e))?;
    }
    for (rel, bytes) in &verified_files {
        stage_readonly_file_exclusive(&work_dir.join(rel), bytes)?;
    }

    let stdout_path = work_parent.join("stdout");
    let stderr_path = work_parent.join("stderr");
    let args = vec![script_rel.clone()];
    let outcome = execute_capped_command(CappedCommandParams {
        program: &interpreter,
        args: &args,
        work_dir: &work_dir,
        stdout_path: &stdout_path,
        stderr_path: &stderr_path,
        timeout_seconds,
        stream_limit_bytes: ctx.stream_limit_bytes,
        seed,
        spawn_marker: None,
    })
    .await?;

    let captured_seal = capture_and_seal_outputs(
        &work_parent,
        &stem,
        &declared_outputs,
        &output_specs,
        metric_output.as_deref(),
        Some((&outcome.stdout_capture, &outcome.stderr_capture)),
    )?;
    let sealed_files = captured_seal.sealed_files;
    let missing_outputs = captured_seal.missing_outputs;
    let result_dir = ensure_confined_dir_chain(ctx.sync_root, &["results", ctx.job_id])?;
    for entry in &sealed_files {
        if let Some(rel) = entry.get("path").and_then(Value::as_str)
            && let Some(bytes) = captured_seal.captured_bytes.get(rel)
        {
            let norm_rel = normalize_safe_rel_path("colab result output", rel, false)?;
            let parts: Vec<&str> = norm_rel.split('/').filter(|s| !s.is_empty()).collect();
            if let Some((leaf, parents)) = parts.split_last() {
                let mut parent_chain: Vec<&str> = Vec::with_capacity(2 + parents.len());
                parent_chain.push("results");
                parent_chain.push(ctx.job_id);
                parent_chain.extend_from_slice(parents);
                let confined_parent = ensure_confined_dir_chain(ctx.sync_root, &parent_chain)?;
                let dest = confined_parent.join(leaf);
                write_atomic_bytes(&dest, bytes, false)?;
            }
        }
    }

    // P1-7: Derive terminal status through the shared Colab status rule so missing mandatory
    // outputs publish a durable failed terminal outcome that rescans cleanly without operator recovery.
    let colab_terminal_status = derive_colab_terminal_status(&outcome.status, &missing_outputs);
    let mut terminal_doc = json!({
        "status": colab_terminal_status,
        "exit_code": outcome.exit_code,
        "duration_s": outcome.duration_s,
        "config_sha256": ctx.config_sha,
        "actual_argv": [interpreter, script_rel],
        "runtime": build_runtime_json(),
        "backend": "colab",
        "missing_outputs": missing_outputs,
        "output_seal": {
            "schema_version": 1,
            "origin": "worker",
            "files": sealed_files,
        },
    });
    if (outcome.stdout_capture.drain_incomplete || outcome.stderr_capture.drain_incomplete)
        && let Some(obj) = terminal_doc.as_object_mut()
    {
        obj.insert("stream_drain_incomplete".into(), Value::Bool(true));
    }
    let manifest_doc = json!({
        "job_sha256": ctx.job_sha,
        "worker": ctx.worker,
        "terminal": terminal_doc,
        "missing_outputs": missing_outputs,
        "files": sealed_files,
    });
    let manifest_sha =
        write_canonical_json_file(&result_dir.join("manifest.json"), &manifest_doc, false)?;
    write_atomic_bytes(&result_dir.join("DONE"), manifest_sha.as_bytes(), false)?;
    Ok(ColabReleaseOutcome::Executed)
}

fn classify_colab_job_error(err: &CoreError) -> &'static str {
    let msg = err.to_string();
    if msg.contains("colab_workspace_active_reservation") {
        "active_reservation"
    } else if msg.contains("colab_workspace_orphaned_reservation") {
        "orphaned_reservation"
    } else if msg.contains("colab_workspace_operator_recovery_required")
        || msg.contains("unsafe_run_directory")
    {
        "operator_recovery_required"
    } else {
        "job_execution_error"
    }
}

fn list_colab_started_markers(job_dir: &Path, job_id: &str) -> CoreResult<Vec<String>> {
    let mut nonces = Vec::new();
    for entry in fs::read_dir(job_dir).map_err(|e| CoreError::format_io(job_dir, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(job_dir, e))?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let Some(suffix) = name.strip_prefix("STARTED-") else {
            continue;
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| CoreError::format_io(&path, e))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: STARTED marker '{}' for colab job '{job_id}' must be a regular non-symlink file",
                path.display()
            )));
        }
        nonces.push(suffix.to_string());
    }
    nonces.sort();
    Ok(nonces)
}

fn verify_colab_done_marker(
    sync_root: &Path,
    job_id: &str,
    job_sha: &str,
    config_sha: &str,
    config_doc: Option<&Value>,
    expected_worker: Option<&Value>,
) -> CoreResult<bool> {
    let Some(res_dir) = verify_existing_confined_dir_chain(sync_root, &["results", job_id])? else {
        return Ok(false);
    };
    let done_path = res_dir.join("DONE");
    match fs::symlink_metadata(&done_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: DONE marker '{}' for colab job '{job_id}' must be a regular non-symlink file",
                    done_path.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: failed to inspect DONE marker for colab job '{job_id}': {err}"
            )));
        }
    }
    let Some(worker) = expected_worker else {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: DONE marker exists for unclaimed colab job '{job_id}' without PROCESSED"
        )));
    };
    let done_bytes = read_regular_file(&done_path).map_err(|err| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: failed to read DONE marker for colab job '{job_id}': {err}"
        ))
    })?;
    let done_sha = String::from_utf8(done_bytes)
        .map_err(|err| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: DONE marker for colab job '{job_id}' is not valid UTF-8: {err}"
            ))
        })?
        .trim()
        .to_string();
    if crate::store::validate_sha256_hex(&done_sha).is_err() {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: DONE marker for colab job '{job_id}' does not contain a valid SHA-256 manifest digest"
        )));
    }
    let manifest_path = res_dir.join("manifest.json");
    let manifest_meta = fs::symlink_metadata(&manifest_path).map_err(|err| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: DONE marker for colab job '{job_id}' lacks manifest.json: {err}"
        ))
    })?;
    if manifest_meta.file_type().is_symlink() || !manifest_meta.is_file() {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' must be a regular non-symlink file"
        )));
    }
    let manifest_bytes = read_regular_file(&manifest_path).map_err(|err| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: failed to read manifest.json for colab job '{job_id}': {err}"
        ))
    })?;
    if compute_sha256_hex(&manifest_bytes) != done_sha {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: DONE digest for colab job '{job_id}' disagrees with manifest.json bytes"
        )));
    }
    let manifest_raw = String::from_utf8(manifest_bytes).map_err(|err| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is not valid UTF-8: {err}"
        ))
    })?;
    let manifest_doc = parse_strict_json(&manifest_raw, 64).map_err(|err| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' contains invalid JSON: {err}"
        ))
    })?;
    if manifest_doc.get("job_sha256").and_then(Value::as_str) != Some(job_sha) {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has mismatched job_sha256"
        )));
    }
    let manifest_worker = manifest_doc.get("worker").ok_or_else(|| {
        CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing worker identity"
        ))
    })?;
    if encode_canonical_json(manifest_worker)? != encode_canonical_json(worker)? {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' disagrees with verified PROCESSED worker identity"
        )));
    }
    // P1-7, P1-8, P2-1: Strictly validate terminal status, exit_code consistency, sealed file
    // metadata, on-disk result file integrity (size + SHA-256), and mandatory outputs while
    // narrowly supporting genuine historical < 0.95.1 Colab manifests that omitted missing_outputs.
    let terminal = manifest_doc
        .get("terminal")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing terminal object"
            ))
        })?;
    let term_status = terminal
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing terminal.status"
            ))
        })?;
    if !matches!(
        term_status,
        "completed" | "failed" | "timed_out" | "partial"
    ) {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has invalid terminal.status '{term_status}'"
        )));
    }
    let term_exit_code: Option<i64> = match terminal.get("exit_code") {
        Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has non-integer terminal.exit_code"
            ))
        })?),
        None => {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing terminal.exit_code"
            )));
        }
    };
    let term_duration_ok = terminal
        .get("duration_s")
        .and_then(Value::as_f64)
        .is_some_and(|d| d.is_finite() && d >= 0.0);
    let term_config_ok = terminal.get("config_sha256").and_then(Value::as_str) == Some(config_sha);
    let term_backend_ok = terminal.get("backend").and_then(Value::as_str) == Some("colab");
    if !term_duration_ok || !term_config_ok || !term_backend_ok {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has invalid terminal duration_s, config_sha256, or backend"
        )));
    }
    // P2-1: Corroborate genuine historical < 0.95.1 Colab manifests against BOTH terminal.runtime
    // AND the verified worker record (exact historical kind "exactory-rust" and strict SemVer < 0.95.1).
    let is_historical_colab_runtime = |rt: &Value| -> bool {
        rt.get("kind").and_then(Value::as_str) == Some("exactory-rust")
            && rt
                .get("version")
                .and_then(Value::as_str)
                .is_some_and(crate::research::is_historical_v1_runtime_version)
    };
    let is_legacy_v0950_manifest = manifest_doc.get("missing_outputs").is_none()
        && terminal.get("missing_outputs").is_none()
        && terminal
            .get("runtime")
            .is_some_and(is_historical_colab_runtime)
        && worker
            .get("runtime")
            .is_some_and(is_historical_colab_runtime);
    let missing_output_paths: Vec<String> = if is_legacy_v0950_manifest {
        Vec::new()
    } else {
        let Some(manifest_missing) = manifest_doc
            .get("missing_outputs")
            .and_then(Value::as_array)
        else {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing missing_outputs array"
            )));
        };
        let Some(term_missing) = terminal.get("missing_outputs").and_then(Value::as_array) else {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing terminal.missing_outputs array"
            )));
        };
        if manifest_missing != term_missing {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has disagreeing missing_outputs arrays"
            )));
        }
        let mut parsed = Vec::with_capacity(manifest_missing.len());
        let mut seen_missing = BTreeSet::new();
        for (idx, item) in manifest_missing.iter().enumerate() {
            let s = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' missing_outputs[{idx}] must be a non-empty string"
                    ))
                })?;
            let norm_m = normalize_safe_rel_path("colab missing_outputs", s, false).map_err(|err| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' missing_outputs[{idx}] invalid path: {err}"
                ))
            })?;
            if norm_m != s {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' missing_outputs[{idx}] must use canonical path '{norm_m}'"
                )));
            }
            if !seen_missing.insert(norm_m.clone()) {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has duplicate missing_outputs path '{norm_m}'"
                )));
            }
            parsed.push(norm_m);
        }
        parsed
    };
    let stream_drain_incomplete = match terminal.get("stream_drain_incomplete") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has non-boolean terminal.stream_drain_incomplete"
            )));
        }
    };
    let status_exit_consistent = validate_colab_terminal_status(
        term_status,
        term_exit_code,
        &missing_output_paths,
        stream_drain_incomplete,
    );
    if !status_exit_consistent {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has inconsistent status '{term_status}' with exit_code {term_exit_code:?}, missing_outputs {missing_output_paths:?}, and stream_drain_incomplete={stream_drain_incomplete}"
        )));
    }
    let Some(term_seal_files) = terminal
        .get("output_seal")
        .and_then(|s| s.get("files"))
        .and_then(Value::as_array)
    else {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing terminal.output_seal.files"
        )));
    };
    let Some(manifest_files) = manifest_doc.get("files").and_then(Value::as_array) else {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing files array"
        )));
    };
    if manifest_files != term_seal_files {
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' files disagrees with terminal.output_seal.files"
        )));
    }
    let mut verified_file_paths: BTreeSet<String> = BTreeSet::new();
    for (idx, entry) in manifest_files.iter().enumerate() {
        let Some(entry_obj) = entry.as_object() else {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' files[{idx}] must be an object"
            )));
        };
        let raw_rel = entry_obj
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' files[{idx}] missing path"
                ))
            })?;
        let norm_rel = normalize_safe_rel_path("colab manifest file path", raw_rel, false)
            .map_err(|err| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' files[{idx}] invalid path: {err}"
                ))
            })?;
        if norm_rel != raw_rel {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' files[{idx}] must use canonical path '{norm_rel}'"
            )));
        }
        let expected_sha = entry_obj
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' files[{idx}] missing sha256"
                ))
            })?;
        if crate::store::validate_sha256_hex(expected_sha).is_err() {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' files[{idx}] has invalid sha256"
            )));
        }
        let expected_size = entry_obj
            .get("size")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' files[{idx}] missing integer size"
                ))
            })?;
        if !verified_file_paths.insert(norm_rel.clone()) {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' has duplicate sealed file path '{norm_rel}'"
            )));
        }
        let confined_file = verify_no_symlink_components(&res_dir, &norm_rel).map_err(|err| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: sealed result file '{norm_rel}' for colab job '{job_id}' failed confinement: {err}"
            ))
        })?;
        let actual_bytes = read_regular_file(&confined_file).map_err(|err| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: sealed result file '{norm_rel}' for colab job '{job_id}' is missing or unreadable: {err}"
            ))
        })?;
        if actual_bytes.len() as u64 != expected_size
            || compute_sha256_hex(&actual_bytes) != expected_sha
        {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: sealed result file '{norm_rel}' for colab job '{job_id}' size or SHA-256 disagrees with manifest.json"
            )));
        }
    }
    // P2-1: Captured stdout and stderr are ALWAYS sealed by the worker regardless of job status;
    // never allow either stream to be omitted from sealed files or listed in missing_outputs.
    for mandatory_stream in ["stdout", "stderr"] {
        if missing_output_paths.iter().any(|m| m == mandatory_stream) {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' must not list captured stream '{mandatory_stream}' in missing_outputs"
            )));
        }
        if !verified_file_paths.contains(mandatory_stream) {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' is missing sealed captured stream '{mandatory_stream}'"
            )));
        }
    }
    // P1-8: Reuse the exact shared expected-inventory builder (normalize_run_outputs + stdout +
    // stderr + explicit metric_output) to require exact canonical paths, mandatory coverage,
    // and strict disjointness between sealed files and missing_outputs.
    if !is_legacy_v0950_manifest {
        let Some(cfg) = config_doc else {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: colab job '{job_id}' lacks verified config.json for inventory check"
            )));
        };
        let inventory = parse_colab_config_expected_inventory(cfg).map_err(|err| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: colab job '{job_id}' config.json inventory invalid: {err}"
            ))
        })?;
        let missing_set: BTreeSet<&str> = missing_output_paths.iter().map(String::as_str).collect();
        for missing_path in &missing_output_paths {
            if verified_file_paths.contains(missing_path) {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' lists '{missing_path}' as both sealed and missing"
                )));
            }
            if !inventory.required_paths.contains(missing_path) {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' lists unexpected path '{missing_path}' in missing_outputs"
                )));
            }
        }
        for sealed_path in &verified_file_paths {
            if !inventory.all_paths.contains(sealed_path) {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' contains unexpected sealed path '{sealed_path}'"
                )));
            }
        }
        for req_path in &inventory.required_paths {
            let is_sealed = verified_file_paths.contains(req_path);
            let is_missing = missing_set.contains(req_path.as_str());
            if !is_sealed && !is_missing {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: manifest.json for colab job '{job_id}' omits required output '{req_path}' from both sealed files and missing_outputs"
                )));
            }
        }
    }
    Ok(true)
}

fn verify_unclaimed_colab_claims_dir(
    sync_root: &Path,
    job_id: &str,
    job_sha: &str,
) -> CoreResult<()> {
    let Some(claims_dir) =
        verify_existing_confined_dir_chain(sync_root, &["jobs", job_id, "claims"])?
    else {
        return Ok(());
    };
    if let Some(entry) = fs::read_dir(&claims_dir)
        .map_err(|e| CoreError::format_io(&claims_dir, e))?
        .next()
    {
        let entry = entry.map_err(|e| CoreError::format_io(&claims_dir, e))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| CoreError::format_io(&path, e))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: unclaimed colab job '{job_id}' has non-regular claim entry '{}'",
                path.display()
            )));
        }
        let claim_bytes = read_regular_file(&path).map_err(|err| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: failed to read unclaimed colab claim '{}': {err}",
                path.display()
            ))
        })?;
        let claim_raw = String::from_utf8(claim_bytes).map_err(|err| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: unclaimed colab claim '{}' is not valid UTF-8: {err}",
                path.display()
            ))
        })?;
        let claim_doc = parse_strict_json(&claim_raw, 32).map_err(|err| {
            CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: unclaimed colab claim '{}' contains invalid JSON: {err}",
                path.display()
            ))
        })?;
        let expected_name = claim_doc
            .get("worker_nonce")
            .and_then(Value::as_str)
            .map(|n| format!("{n}.json"));
        let actual_name = entry.file_name().to_string_lossy().to_string();
        if expected_name.as_deref() != Some(actual_name.as_str())
            || claim_doc.get("job_sha256").and_then(Value::as_str) != Some(job_sha)
            || !claim_doc.get("runtime").is_some_and(Value::is_object)
        {
            return Err(CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: unclaimed colab claim '{}' has invalid or mismatched worker identity",
                path.display()
            )));
        }
        return Err(CoreError::Validation(format!(
            "colab_workspace_operator_recovery_required: unclaimed colab job '{job_id}' has pre-existing orphaned claim '{}' without PROCESSED",
            path.display()
        )));
    }
    Ok(())
}

pub async fn serve_colab_once(
    sync_root: &Path,
    stream_limit_bytes: u64,
) -> CoreResult<ColabScanResult> {
    let sync_meta = fs::symlink_metadata(sync_root).map_err(|_| {
        CoreError::Usage(format!(
            "EXACTORY_LAB_COLAB_DIR is not an existing directory: {}",
            sync_root.display()
        ))
    })?;
    if sync_meta.file_type().is_symlink() || !sync_meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "unsafe_run_directory: EXACTORY_LAB_COLAB_DIR '{}' must be a regular non-symlink directory",
            sync_root.display()
        )));
    }
    if stream_limit_bytes == 0 {
        return Err(CoreError::Usage(
            "stream_limit_bytes must be greater than zero".into(),
        ));
    }

    // P1-7: Validate confined jobs directory BEFORE writing runner_alive or enumerating jobs.
    let jobs_dir_opt = verify_existing_confined_dir_chain(sync_root, &["jobs"])?;
    write_runner_alive(sync_root)?;
    let Some(jobs_dir) = jobs_dir_opt else {
        return Ok(ColabScanResult {
            claimed: Vec::new(),
            executed: None,
            active_reservations: Vec::new(),
            skipped_errors: Vec::new(),
        });
    };

    let mut job_ids: Vec<String> = Vec::new();
    for entry in fs::read_dir(&jobs_dir).map_err(|e| CoreError::format_io(&jobs_dir, e))? {
        let entry = entry.map_err(|e| CoreError::format_io(&jobs_dir, e))?;
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.is_dir()
            && !meta.file_type().is_symlink()
            && let Some(name) = entry.file_name().to_str()
        {
            job_ids.push(name.to_string());
        }
    }
    job_ids.sort();

    let mut claimed = Vec::new();
    let mut executed: Option<String> = None;
    let mut active_reservations: Vec<Value> = Vec::new();
    let mut skipped_errors: Vec<Value> = Vec::new();

    for (idx, job_id) in job_ids.iter().enumerate() {
        let job_dir = match verify_existing_confined_dir_chain(sync_root, &["jobs", job_id]) {
            Ok(Some(dir)) => dir,
            Ok(None) => continue,
            Err(err) => {
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
        };
        let Some((job_doc, job_sha, config_sha)) = verify_colab_job(&job_dir, job_id) else {
            continue;
        };

        let processed_path = job_dir.join("PROCESSED");
        let processed_present = match fs::symlink_metadata(&processed_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    let err = CoreError::Validation(format!(
                        "unsafe_run_directory: colab PROCESSED marker '{}' must be a regular non-symlink file",
                        processed_path.display()
                    ));
                    skipped_errors.push(json!({
                        "job_id": job_id,
                        "classification": classify_colab_job_error(&err),
                        "error": err.to_string(),
                    }));
                    continue;
                }
                true
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(err) => {
                let cerr = CoreError::format_io(&processed_path, err);
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&cerr),
                    "error": cerr.to_string(),
                }));
                continue;
            }
        };
        let started_markers = match list_colab_started_markers(&job_dir, job_id) {
            Ok(markers) => markers,
            Err(err) => {
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
        };
        if !processed_present {
            // P1-7: Unclaimed jobs must not have orphaned STARTED-*, claims/*, or DONE markers.
            if !started_markers.is_empty() {
                let err = CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: unclaimed colab job '{job_id}' has orphaned STARTED markers {started_markers:?} without PROCESSED"
                ));
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
            if let Err(err) = verify_colab_done_marker(
                sync_root,
                job_id,
                &job_sha,
                &config_sha,
                job_doc.get("config"),
                None,
            ) {
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
            if let Err(err) = verify_unclaimed_colab_claims_dir(sync_root, job_id, &job_sha) {
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
            let nonce = generate_worker_nonce(job_id, idx);
            let worker = json!({
                "worker_nonce": nonce,
                "runtime": build_runtime_json(),
                "job_sha256": job_sha,
            });
            // P1-7: Validate confined claims directory and write claims/<nonce>.json BEFORE
            // publishing PROCESSED so failed claims confinement never strands PROCESSED.
            let claim_res: CoreResult<bool> = (|| {
                let worker_bytes = encode_canonical_json(&worker)?;
                let claims_dir = ensure_confined_dir_chain(sync_root, &["jobs", job_id, "claims"])?;
                let claim_file = claims_dir.join(format!("{nonce}.json"));
                write_atomic_bytes(&claim_file, worker_bytes.as_bytes(), false)?;
                if create_exclusive_private_file(&processed_path, worker_bytes.as_bytes())? {
                    return Ok(true);
                }
                let _ = fs::remove_file(&claim_file);
                Ok(false)
            })();
            match claim_res {
                Ok(true) => claimed.push(job_id.clone()),
                Ok(false) => {}
                Err(err) => {
                    skipped_errors.push(json!({
                        "job_id": job_id,
                        "classification": classify_colab_job_error(&err),
                        "error": err.to_string(),
                    }));
                }
            }
            continue;
        }

        // P1-7: Parse PROCESSED explicitly and surface malformed/partial/mismatched markers as
        // operator_recovery_required instead of silently skipping stranded jobs.
        let parsed_processed: CoreResult<(Value, String)> = (|| {
            let proc_bytes = read_regular_file(&processed_path).map_err(|err| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: failed to read PROCESSED for colab job '{job_id}': {err}"
                ))
            })?;
            let proc_raw = String::from_utf8(proc_bytes).map_err(|err| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: PROCESSED for colab job '{job_id}' is not valid UTF-8: {err}"
                ))
            })?;
            let worker = parse_strict_json(&proc_raw, 32).map_err(|err| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: PROCESSED for colab job '{job_id}' contains invalid or partial JSON: {err}"
                ))
            })?;
            if worker.get("job_sha256").and_then(Value::as_str) != Some(job_sha.as_str()) {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: PROCESSED for colab job '{job_id}' has mismatched job_sha256"
                )));
            }
            if !worker.get("runtime").is_some_and(Value::is_object) {
                return Err(CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: PROCESSED for colab job '{job_id}' is missing worker runtime metadata"
                )));
            }
            let nonce = worker
                .get("worker_nonce")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Validation(format!(
                        "colab_workspace_operator_recovery_required: PROCESSED for colab job '{job_id}' is missing worker_nonce"
                    ))
                })?;
            validate_identifier_token("worker_nonce", nonce).map_err(|err| {
                CoreError::Validation(format!(
                    "colab_workspace_operator_recovery_required: PROCESSED for colab job '{job_id}' has invalid worker_nonce: {err}"
                ))
            })?;
            let nonce_owned = nonce.to_string();
            Ok((worker, nonce_owned))
        })();
        let (worker, nonce) = match parsed_processed {
            Ok(pair) => pair,
            Err(err) => {
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
        };

        // P1-7: Reconcile all STARTED-* markers against the verified PROCESSED nonce before
        // accepting completion or proceeding to reservation/execution.
        let conflicting_started: Vec<&String> = started_markers
            .iter()
            .filter(|s| s.as_str() != nonce.as_str())
            .collect();
        if !conflicting_started.is_empty() {
            let err = CoreError::Validation(format!(
                "colab_workspace_operator_recovery_required: colab job '{job_id}' has STARTED markers {conflicting_started:?} conflicting with PROCESSED worker_nonce '{nonce}'"
            ));
            skipped_errors.push(json!({
                "job_id": job_id,
                "classification": classify_colab_job_error(&err),
                "error": err.to_string(),
            }));
            continue;
        }

        // P1-7, P1-8, P2-1: Validate DONE marker against manifest.json digest, job_sha256,
        // config_sha256, worker identity, terminal schema, mandatory outputs, and on-disk sealed
        // result bytes BEFORE checking completion fast path.
        let result_done = match verify_colab_done_marker(
            sync_root,
            job_id,
            &job_sha,
            &config_sha,
            job_doc.get("config"),
            Some(&worker),
        ) {
            Ok(done) => done,
            Err(err) => {
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
        };

        // P1-7: Always verify claims/<nonce>.json BEFORE taking the completed-job fast path.
        // Completed jobs must already carry an intact matching claim file; in-progress jobs
        // may atomically repair a missing claim file.
        let claim_repair_res: CoreResult<bool> = (|| {
            let claims_dir = if result_done {
                verify_existing_confined_dir_chain(sync_root, &["jobs", job_id, "claims"])?
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "colab_workspace_operator_recovery_required: completed colab job '{job_id}' is missing claims directory for worker_nonce '{nonce}'"
                        ))
                    })?
            } else {
                ensure_confined_dir_chain(sync_root, &["jobs", job_id, "claims"])?
            };
            let claim_file = claims_dir.join(format!("{nonce}.json"));
            let canonical_worker = encode_canonical_json(&worker)?;
            match fs::symlink_metadata(&claim_file) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_file() {
                        return Err(CoreError::Validation(format!(
                            "unsafe_run_directory: colab claim '{}' must be a regular non-symlink file",
                            claim_file.display()
                        )));
                    }
                    let claim_bytes = read_regular_file(&claim_file)?;
                    let claim_raw = String::from_utf8(claim_bytes).map_err(|err| {
                        CoreError::Validation(format!(
                            "colab_workspace_operator_recovery_required: colab claim '{}' is not valid UTF-8: {err}",
                            claim_file.display()
                        ))
                    })?;
                    let claim_doc = parse_strict_json(&claim_raw, 32).map_err(|err| {
                        CoreError::Validation(format!(
                            "colab_workspace_operator_recovery_required: colab claim '{}' contains invalid JSON: {err}",
                            claim_file.display()
                        ))
                    })?;
                    if encode_canonical_json(&claim_doc)? != canonical_worker {
                        return Err(CoreError::Validation(format!(
                            "colab_workspace_operator_recovery_required: colab claim '{}' disagrees with verified PROCESSED worker identity",
                            claim_file.display()
                        )));
                    }
                    Ok(false)
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    if result_done {
                        return Err(CoreError::Validation(format!(
                            "colab_workspace_operator_recovery_required: completed colab job '{job_id}' is missing claim file '{}'",
                            claim_file.display()
                        )));
                    }
                    write_atomic_bytes(&claim_file, canonical_worker.as_bytes(), false)?;
                    Ok(true)
                }
                Err(err) => Err(CoreError::format_io(&claim_file, err)),
            }
        })();
        match claim_repair_res {
            Ok(true) => claimed.push(job_id.clone()),
            Ok(false) => {}
            Err(err) => {
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
        }

        // P1-7: Validate the matching-nonce STARTED-<nonce> document BEFORE taking the
        // completed-job fast path so corrupt or missing start markers never hide behind DONE.
        if result_done {
            match validate_colab_started_marker_doc(&job_dir, job_id, &job_sha, &nonce) {
                Ok(true) => continue,
                Ok(false) => {
                    let err = CoreError::Validation(format!(
                        "colab_workspace_operator_recovery_required: completed colab job '{job_id}' is missing matching STARTED-{nonce} marker"
                    ));
                    skipped_errors.push(json!({
                        "job_id": job_id,
                        "classification": classify_colab_job_error(&err),
                        "error": err.to_string(),
                    }));
                    continue;
                }
                Err(err) => {
                    skipped_errors.push(json!({
                        "job_id": job_id,
                        "classification": classify_colab_job_error(&err),
                        "error": err.to_string(),
                    }));
                    continue;
                }
            }
        }

        // P2-2: Always inspect existing STARTED reservations independently of whether an earlier
        // job already consumed this scan's single execution slot.
        match inspect_existing_colab_reservation(sync_root, &job_dir, job_id, &job_sha, &nonce) {
            Ok(Some(diag)) => {
                active_reservations.push(diag);
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                skipped_errors.push(json!({
                    "job_id": job_id,
                    "classification": classify_colab_job_error(&err),
                    "error": err.to_string(),
                }));
                continue;
            }
        }

        if executed.is_none() {
            match execute_released_colab_job(&ColabReleaseContext {
                sync_root,
                job_dir: &job_dir,
                job_id,
                job_doc: &job_doc,
                job_sha: &job_sha,
                config_sha: &config_sha,
                worker: &worker,
                nonce: &nonce,
                stream_limit_bytes,
            })
            .await
            {
                Ok(ColabReleaseOutcome::Executed) => {
                    executed = Some(job_id.clone());
                }
                Ok(ColabReleaseOutcome::ActiveReservation(diag)) => {
                    active_reservations.push(diag);
                }
                Ok(ColabReleaseOutcome::NotReady) => {}
                Err(err) => {
                    skipped_errors.push(json!({
                        "job_id": job_id,
                        "classification": classify_colab_job_error(&err),
                        "error": err.to_string(),
                    }));
                }
            }
        }
    }

    Ok(ColabScanResult {
        claimed,
        executed,
        active_reservations,
        skipped_errors,
    })
}

pub async fn serve_colab_loop(
    sync_root: &Path,
    poll_secs: f64,
    run_once: bool,
) -> CoreResult<ColabScanResult> {
    let sleep_dur = validate_positive_timeout(poll_secs)?;
    if run_once {
        return serve_colab_once(sync_root, DEFAULT_STREAM_LIMIT_BYTES).await;
    }
    loop {
        let last = serve_colab_once(sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        tokio::select! {
            () = tokio::time::sleep(sleep_dur) => {}
            _ = tokio::signal::ctrl_c() => return Ok(last),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::tempdir;

    #[cfg(unix)]
    #[tokio::test]
    async fn supervised_launch_handshake_blocks_workload_until_pid_persisted_and_aborts_on_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let td = tempdir()?;
        let work_dir = td.path().join("work");
        fs::create_dir_all(&work_dir)?;
        let side_effect = work_dir.join("ran.txt");
        let script = work_dir.join("touch.py");
        fs::write(
            &script,
            "import pathlib; pathlib.Path('ran.txt').write_text('executed')\n",
        )?;

        // (1) Failure inside on_pid_persisted before "GO\n" prevents workload execution completely.
        let marker_abort = td.path().join("spawn_abort.json");
        let err = execute_capped_command(CappedCommandParams {
            program: "python3",
            args: &["touch.py".into()],
            work_dir: &work_dir,
            stdout_path: &td.path().join("out1"),
            stderr_path: &td.path().join("err1"),
            timeout_seconds: 10.0,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            seed: None,
            spawn_marker: Some(SpawnMarkerSpec {
                path: &marker_abort,
                run_id: "run-abort",
                generation_id: "gen-abort",
                on_pid_persisted: Some(Box::new(|pid, start_time| {
                    assert!(pid > 0);
                    assert!(start_time.is_some());
                    Err(CoreError::Validation(
                        "simulated_launcher_crash_before_release".into(),
                    ))
                })),
            }),
        })
        .await;
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains("simulated_launcher_crash")),
            "abort callback must propagate failure"
        );
        assert!(
            !side_effect.exists(),
            "workload must never execute when launcher fails before releasing GO gate"
        );

        // (1b) Abrupt launcher death (stdin pipe closed before "GO\n" without calling kill)
        // causes the POSIX wrapper to exit 126 without running the workload.
        let mut raw_gate = Command::new("/bin/sh");
        raw_gate
            .arg("-c")
            .arg("IFS= read -r g && [ \"$g\" = \"GO\" ] || exit 126; exec \"$@\" </dev/null")
            .arg("_")
            .arg("python3")
            .arg("touch.py")
            .current_dir(&work_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut raw_child = raw_gate.spawn()?;
        drop(raw_child.stdin.take());
        let raw_status = raw_child.wait().await?;
        assert_eq!(
            raw_status.code(),
            Some(126),
            "gated wrapper must exit 126 on abrupt launcher pipe EOF"
        );
        assert!(
            !side_effect.exists(),
            "workload must never execute after abrupt launcher EOF before GO"
        );

        // (2) Successful handshake persists spawn.json + callback BEFORE workload starts, then releases.
        let marker_ok = td.path().join("spawn_ok.json");
        let saw_no_side_effect_before_release = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&saw_no_side_effect_before_release);
        let side_effect_check = side_effect.clone();
        let marker_check = marker_ok.clone();
        let outcome = execute_capped_command(CappedCommandParams {
            program: "python3",
            args: &["touch.py".into()],
            work_dir: &work_dir,
            stdout_path: &td.path().join("out2"),
            stderr_path: &td.path().join("err2"),
            timeout_seconds: 10.0,
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            seed: Some(42),
            spawn_marker: Some(SpawnMarkerSpec {
                path: &marker_ok,
                run_id: "run-ok",
                generation_id: "gen-ok",
                on_pid_persisted: Some(Box::new(move |pid, start_time| {
                    let raw = fs::read(&marker_check)
                        .map_err(|e| CoreError::format_io(&marker_check, e))?;
                    let marker_doc: Value =
                        serde_json::from_slice(&raw).map_err(|e| CoreError::Json(e.to_string()))?;
                    assert_eq!(marker_doc["protocol_version"], json!(2));
                    assert_eq!(marker_doc["run_id"], json!("run-ok"));
                    assert_eq!(marker_doc["generation_id"], json!("gen-ok"));
                    assert_eq!(marker_doc["status"], json!("spawned"));
                    assert_eq!(marker_doc["pid"], json!(pid));
                    assert_eq!(marker_doc["start_time"].as_str(), start_time.as_deref());
                    if !side_effect_check.exists() {
                        flag.store(true, Ordering::SeqCst);
                    }
                    Ok(())
                })),
            }),
        })
        .await?;
        assert_eq!(outcome.status, "completed");
        assert!(outcome.spawned_pid.is_some());
        assert!(outcome.spawned_start_time.is_some());
        assert!(
            saw_no_side_effect_before_release.load(Ordering::SeqCst),
            "workload must remain blocked on stdin gate until PID and store persistence finish"
        );
        assert!(
            side_effect.is_file(),
            "workload must execute once GO gate is released"
        );

        // (3) Generation-bound start_time detects PID recycling while matching start_time reports alive.
        let self_pid = std::process::id();
        let actual_start = read_process_start_time(self_pid);
        assert!(actual_start.is_some());
        assert!(is_spawned_process_alive(&SpawnProcessIdentity {
            pid: self_pid,
            start_time: actual_start,
        })?);
        assert!(!is_spawned_process_alive(&SpawnProcessIdentity {
            pid: self_pid,
            start_time: Some("Mon Jan  1 00:00:00 1990".into()),
        })?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn probe_lock_guard_explicitly_unlocks_even_with_live_duplicated_descriptor()
    -> Result<(), Box<dyn std::error::Error>> {
        use rustix::fs::{FlockOperation, flock};

        let dir = tempdir()?;
        let guard = acquire_probe_lock_blocking(dir.path(), "probe-dup-fd")?;
        let duplicated_fd = guard.try_clone_file()?;
        let lock_path = dir.path().join(".exactory/probe-locks/probe-dup-fd.lock");

        let probe_while_held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)?;
        assert!(
            flock(&probe_while_held, FlockOperation::NonBlockingLockExclusive).is_err(),
            "independent open must observe exclusive probe lock while guard is held"
        );
        drop(probe_while_held);

        // Drop the guard while the duplicated descriptor stays open (simulating a forked child).
        drop(guard);

        let probe_after_drop = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)?;
        flock(&probe_after_drop, FlockOperation::NonBlockingLockExclusive).map_err(|err| {
            format!(
                "probe lock must unlock explicitly on Drop even while duplicated fd remains open: {err}"
            )
        })?;
        let _ = flock(&probe_after_drop, FlockOperation::Unlock);
        drop(duplicated_fd);
        Ok(())
    }
}
