use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Notify;

use crate::CLI_VERSION_STR;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, read_regular_file, write_atomic_bytes};
use crate::store::{
    ArtifactRef, ArtifactStore, ResearchStore, compute_canonical_digest, encode_canonical_json,
};
use crate::validation::parse_strict_json;

pub const DEFAULT_STREAM_LIMIT_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_RUN_TIMEOUT_SECS: f64 = 1800.0;
pub const DEFAULT_COLAB_POLL_SECS: f64 = 10.0;
const STDERR_TAIL_MAX_CHARS: usize = 800;
const STREAM_CHUNK_BYTES: usize = 16 * 1024;
const METRIC_JSON_MAX_DEPTH: usize = 32;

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
}

struct StreamPumpOutcome {
    overflow: bool,
    io_error: Option<String>,
}

struct CommandOutcome {
    status: String,
    exit_code: Option<i32>,
    duration_s: f64,
}

fn validate_positive_timeout(timeout_seconds: f64) -> CoreResult<()> {
    if !timeout_seconds.is_finite() || timeout_seconds <= 0.0 {
        return Err(CoreError::Usage(format!(
            "timeout must be a finite positive number (got {timeout_seconds})"
        )));
    }
    Ok(())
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

    let trimmed_rel = if let Some(stripped) = raw.strip_prefix("experiment/") {
        stripped
    } else if Path::new(raw).is_absolute() {
        let candidate = Path::new(raw);
        let stripped = candidate.strip_prefix(&exp_root).map_err(|_| {
            CoreError::Usage(format!(
                "script path escapes experiment/: {}",
                candidate.display()
            ))
        })?;
        stripped
            .to_str()
            .ok_or_else(|| CoreError::Usage(format!("script path is not valid UTF-8: '{raw}'")))?
    } else {
        raw
    };

    let rel = normalize_safe_rel_path("script", trimmed_rel, false)?;
    let abs = verify_no_symlink_components(&exp_root, &rel)?;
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
    dest_path: PathBuf,
    limit_bytes: u64,
    notify: Arc<Notify>,
) -> StreamPumpOutcome {
    let mut file = match File::create(&dest_path) {
        Ok(f) => f,
        Err(err) => {
            return StreamPumpOutcome {
                overflow: false,
                io_error: Some(format!("failed to create {}: {err}", dest_path.display())),
            };
        }
    };
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut written: u64 = 0;
    let mut overflow = false;

    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let remaining = limit_bytes.saturating_sub(written);
                let to_write = (n as u64).min(remaining) as usize;
                if to_write > 0
                    && let Err(err) = file.write_all(&buf[..to_write])
                {
                    return StreamPumpOutcome {
                        overflow,
                        io_error: Some(format!("failed to write {}: {err}", dest_path.display())),
                    };
                }
                written = written.saturating_add(to_write as u64);
                if (n as u64) > remaining {
                    overflow = true;
                    notify.notify_waiters();
                    break;
                }
            }
            Err(err) => {
                return StreamPumpOutcome {
                    overflow,
                    io_error: Some(format!("stream read error: {err}")),
                };
            }
        }
    }

    if let Err(err) = file.sync_all() {
        return StreamPumpOutcome {
            overflow,
            io_error: Some(format!("failed to sync {}: {err}", dest_path.display())),
        };
    }

    StreamPumpOutcome {
        overflow,
        io_error: None,
    }
}

async fn execute_capped_command(params: CappedCommandParams<'_>) -> CoreResult<CommandOutcome> {
    let mut cmd = Command::new(params.program);
    cmd.args(params.args)
        .current_dir(params.work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("PYTHONPATH");

    if let Some(seed) = params.seed {
        cmd.env("EXACTORY_LAB_SEED", seed.to_string());
    } else {
        cmd.env_remove("EXACTORY_LAB_SEED");
    }

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|err| {
        CoreError::Validation(format!("failed to spawn '{}': {err}", params.program))
    })?;

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::Validation("child stdout pipe unavailable".into()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| CoreError::Validation("child stderr pipe unavailable".into()))?;

    let overflow_notify = Arc::new(Notify::new());
    let out_handle = tokio::spawn(pump_capped_stream(
        stdout_pipe,
        params.stdout_path.to_path_buf(),
        params.stream_limit_bytes,
        Arc::clone(&overflow_notify),
    ));
    let err_handle = tokio::spawn(pump_capped_stream(
        stderr_pipe,
        params.stderr_path.to_path_buf(),
        params.stream_limit_bytes,
        Arc::clone(&overflow_notify),
    ));

    let timeout_dur = Duration::from_secs_f64(params.timeout_seconds);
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
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        () = overflow_notify.notified() => {
            stream_exceeded = true;
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    let out_res = out_handle
        .await
        .map_err(|e| CoreError::Validation(format!("stdout task failed: {e}")))?;
    let err_res = err_handle
        .await
        .map_err(|e| CoreError::Validation(format!("stderr task failed: {e}")))?;

    if out_res.overflow || err_res.overflow {
        stream_exceeded = true;
    }
    if let Some(msg) = out_res.io_error.or(err_res.io_error)
        && !timed_out
        && !stream_exceeded
    {
        return Err(CoreError::Validation(msg));
    }

    let status = if timed_out {
        "timed_out"
    } else if stream_exceeded {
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

fn extract_run_metric(
    stdout_bytes: &[u8],
    work_dir: &Path,
    stem: &str,
    metric_output: Option<&str>,
) -> Option<Value> {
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

    let default_json = work_dir.join("results").join(format!("{stem}.json"));
    if let Ok(bytes) = read_regular_file(&default_json)
        && let Ok(text) = String::from_utf8(bytes)
        && let Some(metric) = extract_metric_from_json_text(&text)
    {
        return Some(metric);
    }

    if let Some(rel) = metric_output {
        let candidate = work_dir.join(rel);
        if let Ok(bytes) = read_regular_file(&candidate)
            && let Ok(text) = String::from_utf8(bytes)
            && let Some(metric) = extract_metric_from_json_text(&text)
        {
            return Some(metric);
        }
    }

    None
}

fn build_output_seal(
    run_root: &Path,
    stem: &str,
    declared_outputs: &[String],
) -> CoreResult<Vec<Value>> {
    let mut rel_paths = BTreeSet::new();
    rel_paths.insert("stdout".to_string());
    rel_paths.insert("stderr".to_string());
    rel_paths.insert(format!("work/results/{stem}.json"));
    for item in declared_outputs {
        if item == "stdout" || item == "stderr" {
            rel_paths.insert(item.clone());
        } else {
            let norm = normalize_safe_rel_path("declared_output", item, false)?;
            rel_paths.insert(format!("work/{norm}"));
        }
    }

    let mut sealed = Vec::new();
    for rel in rel_paths {
        let full = run_root.join(&rel);
        match fs::symlink_metadata(&full) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CoreError::Validation(format!(
                        "output_seal_symlink: refusing symlink output '{rel}'"
                    )));
                }
                if meta.is_file() {
                    let bytes = read_regular_file(&full)?;
                    sealed.push(json!({
                        "path": rel,
                        "sha256": compute_sha256_hex(&bytes),
                        "size": bytes.len() as u64,
                    }));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(CoreError::format_io(&full, err)),
        }
    }
    Ok(sealed)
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
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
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

pub fn bind_experiment_run(
    workspace: &Path,
    binding: &RunBindingInput,
    expected_revision: u64,
    request_id: &str,
) -> CoreResult<Value> {
    validate_identifier_token("admission_id", &binding.admission_id)?;
    validate_identifier_token("cycle_id", &binding.cycle_id)?;
    validate_positive_timeout(binding.timeout_seconds)?;
    if binding.backend.trim().is_empty() {
        return Err(CoreError::Usage("backend must not be empty".into()));
    }
    let (script_abs, script_rel, _stem) = resolve_experiment_script(workspace, &binding.script)?;
    let script_bytes = read_regular_file(&script_abs)?;
    let program_sha256 = compute_sha256_hex(&script_bytes);

    let mut norm_inputs = Vec::with_capacity(binding.inputs.len());
    for raw_in in &binding.inputs {
        let rel = normalize_safe_rel_path("input", raw_in, false)?;
        let abs = verify_no_symlink_components(workspace, &rel)?;
        let _ = read_regular_file(&abs)?;
        norm_inputs.push(rel);
    }

    let mut norm_outputs = Vec::with_capacity(binding.declared_outputs.len());
    for raw_out in &binding.declared_outputs {
        if raw_out == "stdout" || raw_out == "stderr" {
            norm_outputs.push(raw_out.clone());
        } else {
            norm_outputs.push(normalize_safe_rel_path("declared_output", raw_out, false)?);
        }
    }

    let norm_metric_output = match &binding.metric_output {
        Some(raw) => Some(normalize_safe_rel_path("metric_output", raw, false)?),
        None => None,
    };

    let binding_core = json!({
        "admission_id": binding.admission_id,
        "cycle_id": binding.cycle_id,
        "script": script_rel,
        "backend": binding.backend,
        "timeout_seconds": binding.timeout_seconds,
        "seed": binding.seed,
        "inputs": norm_inputs,
        "declared_outputs": norm_outputs,
        "metric_output": norm_metric_output,
        "interpreter": binding.interpreter,
        "program_sha256": program_sha256,
    });
    let binding_digest = compute_canonical_digest(&binding_core)?;
    let mut binding_record = binding_core.clone();
    if let Some(obj) = binding_record.as_object_mut() {
        obj.insert("id".into(), Value::String(binding.admission_id.clone()));
        obj.insert(
            "binding_digest".into(),
            Value::String(binding_digest.clone()),
        );
    }

    let admission_record = json!({
        "id": binding.admission_id,
        "admission_id": binding.admission_id,
        "cycle_id": binding.cycle_id,
        "script": script_rel,
        "backend": binding.backend,
        "binding_digest": binding_digest,
    });

    let store = ResearchStore::open(workspace, false)?;
    store.mutate(
        "execution.bind",
        binding_core,
        expected_revision,
        request_id,
        |tx| {
            tx.put_record(
                "execution_admission",
                &binding.admission_id,
                admission_record.clone(),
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

pub async fn run_admitted_experiment(
    workspace: &Path,
    options: &RunExperimentOptions,
) -> CoreResult<Value> {
    validate_identifier_token("admission_id", &options.admission_id)?;
    validate_positive_timeout(options.timeout_seconds)?;
    if options.stream_limit_bytes == 0 {
        return Err(CoreError::Usage(
            "stream_limit_bytes must be greater than zero".into(),
        ));
    }
    if options.request_id.trim().is_empty() {
        return Err(CoreError::Usage("request_id must not be empty".into()));
    }

    let (script_abs, script_rel, stem) = resolve_experiment_script(workspace, &options.script)?;
    let store = ResearchStore::open(workspace, false)?;
    let snapshot = store.load_snapshot()?;

    if let Some(expected) = options.expected_revision
        && snapshot.revision != expected
    {
        return Err(CoreError::Validation(format!(
            "stale_revision: expected revision {expected}, current revision is {}",
            snapshot.revision
        )));
    }

    let binding_val = snapshot
        .get_record("execution_binding", &options.admission_id)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "execution_binding_missing: no binding for admission '{}'",
                options.admission_id
            ))
        })?;
    let binding: RunBindingInput = serde_json::from_value(binding_val.clone()).map_err(|e| {
        CoreError::Validation(format!("invalid stored execution_binding record: {e}"))
    })?;
    let bound_program_sha = binding_val
        .get("program_sha256")
        .and_then(Value::as_str)
        .unwrap_or("");
    let binding_digest = binding_val
        .get("binding_digest")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let script_bytes = read_regular_file(&script_abs)?;
    let live_program_sha = compute_sha256_hex(&script_bytes);

    let bound_script_rel = binding
        .script
        .strip_prefix("experiment/")
        .unwrap_or(&binding.script);
    if bound_script_rel != script_rel
        || binding.backend != options.backend
        || binding.timeout_seconds.to_bits() != options.timeout_seconds.to_bits()
        || binding.seed != options.seed
        || (!bound_program_sha.is_empty() && bound_program_sha != live_program_sha)
    {
        return Err(CoreError::Validation(format!(
            "execution_identity_mismatch: run parameters or script hash do not match binding for '{}'",
            options.admission_id
        )));
    }

    let run_id = compute_canonical_digest(&json!({"admission_id": options.admission_id}))?;
    let run_dir = workspace.join("research").join("runs").join(&run_id);
    let work_dir = run_dir.join("work");
    for sub in ["logs", "results", "plots"] {
        fs::create_dir_all(work_dir.join(sub))
            .map_err(|e| CoreError::format_io(&work_dir.join(sub), e))?;
    }

    stage_readonly_file(&work_dir.join(&script_rel), &script_bytes)?;
    for input_rel in &binding.inputs {
        let abs_in = verify_no_symlink_components(workspace, input_rel)?;
        let bytes = read_regular_file(&abs_in)?;
        stage_readonly_file(&work_dir.join(input_rel), &bytes)?;
    }

    let interpreter = binding
        .interpreter
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "python3".to_string());
    let actual_argv = vec![interpreter.clone(), script_rel.clone()];

    let config_doc = json!({
        "admission_id": options.admission_id,
        "cycle_id": binding.cycle_id,
        "script": script_rel,
        "backend": options.backend,
        "timeout_seconds": options.timeout_seconds,
        "seed": options.seed,
        "declared_outputs": binding.declared_outputs,
        "metric_output": binding.metric_output,
        "interpreter": interpreter,
        "program_sha256": live_program_sha,
        "binding_digest": binding_digest,
    });
    let config_sha256 =
        write_canonical_json_file(&run_dir.join("config.json"), &config_doc, false)?;

    let prelaunch_doc = json!({
        "id": options.admission_id,
        "admission_id": options.admission_id,
        "run_id": run_id,
        "config_sha256": config_sha256,
        "binding_digest": binding_digest,
        "program_sha256": live_program_sha,
        "backend": options.backend,
    });
    let prelaunch_req = format!("{}:prelaunch", options.request_id);
    if let Some(expected) = options.expected_revision {
        let _ = store.mutate(
            "execution.prelaunch",
            prelaunch_doc.clone(),
            expected,
            &prelaunch_req,
            |tx| {
                tx.put_record(
                    "execution_prelaunch",
                    &options.admission_id,
                    prelaunch_doc.clone(),
                )?;
                Ok(prelaunch_doc)
            },
        )?;
    } else {
        let _ = store.mutate_serialized(
            "execution.prelaunch",
            prelaunch_doc.clone(),
            &prelaunch_req,
            |tx, _| {
                tx.put_record(
                    "execution_prelaunch",
                    &options.admission_id,
                    prelaunch_doc.clone(),
                )?;
                Ok(prelaunch_doc)
            },
        )?;
    }

    let stdout_path = run_dir.join("stdout");
    let stderr_path = run_dir.join("stderr");
    let args = vec![script_rel.clone()];
    let outcome = execute_capped_command(CappedCommandParams {
        program: &interpreter,
        args: &args,
        work_dir: &work_dir,
        stdout_path: &stdout_path,
        stderr_path: &stderr_path,
        timeout_seconds: options.timeout_seconds,
        stream_limit_bytes: options.stream_limit_bytes,
        seed: options.seed,
    })
    .await?;

    let stdout_bytes = read_regular_file(&stdout_path)?;
    let stderr_bytes = read_regular_file(&stderr_path)?;
    let sealed_files = build_output_seal(&run_dir, &stem, &binding.declared_outputs)?;
    let terminal_doc = json!({
        "status": outcome.status,
        "exit_code": outcome.exit_code,
        "duration_s": outcome.duration_s,
        "binding_digest": binding_digest,
        "config_sha256": config_sha256,
        "actual_argv": actual_argv,
        "runtime": build_runtime_json(),
        "backend": options.backend,
        "output_seal": {
            "schema_version": 1,
            "origin": "worker",
            "files": sealed_files,
        },
    });
    let _ = write_canonical_json_file(&run_dir.join("terminal.json"), &terminal_doc, false)?;

    let mut combined_log = Vec::with_capacity(stdout_bytes.len() + stderr_bytes.len() + 48);
    combined_log.extend_from_slice(b"----- STDOUT -----\n");
    combined_log.extend_from_slice(&stdout_bytes);
    combined_log.extend_from_slice(b"\n----- STDERR -----\n");
    combined_log.extend_from_slice(&stderr_bytes);

    let artifacts = store.build_artifact_store();
    let log_ref = artifacts.put_bytes(&combined_log, "text/plain")?;

    let metric = if outcome.status == "completed" {
        extract_run_metric(
            &stdout_bytes,
            &work_dir,
            &stem,
            binding.metric_output.as_deref(),
        )
    } else {
        None
    };
    let timed_out = outcome.status == "timed_out";
    let ok = outcome.status == "completed" && metric.is_some();
    let returncode = if timed_out {
        -1
    } else {
        outcome.exit_code.unwrap_or(-1)
    };
    let stderr_tail = format_stderr_tail(&stderr_bytes);

    let summary_doc = json!({
        "admission_id": options.admission_id,
        "cycle_id": binding.cycle_id,
        "node": stem,
        "ok": ok,
        "is_buggy": !ok,
        "returncode": returncode,
        "timed_out": timed_out,
        "duration_s": outcome.duration_s,
        "metric": metric,
        "seed": options.seed,
        "log": log_ref.path,
        "log_artifact": log_ref,
        "stderr_tail": stderr_tail,
        "backend": options.backend,
        "program_sha256": live_program_sha,
        "timeout_seconds": options.timeout_seconds,
        "scientific_validation": false,
        "status": outcome.status,
    });
    let _ = write_canonical_json_file(&run_dir.join("summary.json"), &summary_doc, false)?;

    let exec_key = format!("launched-{run_id}");
    let exec_doc = json!({
        "id": exec_key,
        "admission_id": options.admission_id,
        "cycle_id": binding.cycle_id,
        "run_id": run_id,
        "status": outcome.status,
        "terminal": terminal_doc,
        "log_artifact": log_ref,
    });
    let obs_doc = json!({
        "id": options.admission_id,
        "admission_id": options.admission_id,
        "execution_id": exec_key,
        "summary": summary_doc,
    });

    let observe_req = format!("{}:observe", options.request_id);
    let _ = store.mutate_serialized(
        "execution.observe",
        json!({"admission_id": options.admission_id, "run_id": run_id}),
        &observe_req,
        |tx, _| {
            tx.put_record("execution", &exec_key, exec_doc.clone())?;
            tx.put_record(
                "execution_observation",
                &options.admission_id,
                obs_doc.clone(),
            )?;
            Ok(summary_doc.clone())
        },
    )?;

    Ok(summary_doc)
}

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

fn snapshot_output_tree(
    root: &Path,
    rel_prefix: &str,
    out: &mut BTreeMap<String, (u128, String)>,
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
            snapshot_output_tree(root, &rel, out)?;
        } else if meta.is_file() {
            let bytes = read_regular_file(&path)?;
            out.insert(rel, (compute_mtime_ns(&meta), compute_sha256_hex(&bytes)));
        }
    }
    Ok(())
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

pub async fn run_exploratory_probe(workspace: &Path, options: &ProbeOptions) -> CoreResult<Value> {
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
    if has_any_program_flag {
        let cycle_ok = options
            .cycle_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let prog_ok = options
            .program_path
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !cycle_ok || !prog_ok {
            return Err(CoreError::Usage(
                "--cycle-id and --program-path must both be provided together".into(),
            ));
        }
    }

    let store = ResearchStore::open(workspace, false)?;
    let snapshot = store.load_snapshot()?;
    if let Some(cycle_id) = options.cycle_id.as_deref()
        && snapshot.get_record("cycle_plan", cycle_id).is_some()
    {
        return Err(CoreError::Validation(format!(
            "preplan_cycle_frozen: cycle '{cycle_id}' already has a committed cycle_plan"
        )));
    }

    let script_bytes = read_regular_file(&options.script)?;
    let script_name = options
        .script
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| {
            CoreError::Usage(format!(
                "invalid probe script file name: {}",
                options.script.display()
            ))
        })?
        .to_string();

    let mut staged_inputs: Vec<(String, Vec<u8>)> = Vec::with_capacity(options.inputs.len());
    for (idx, input_path) in options.inputs.iter().enumerate() {
        let bytes = read_regular_file(input_path)?;
        let name = input_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| {
                CoreError::Usage(format!(
                    "invalid probe input file name: {}",
                    input_path.display()
                ))
            })?;
        staged_inputs.push((format!("inputs/{idx}/{name}"), bytes));
    }

    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let run_tag = format!("run-{now_nanos}-{pid}");
    let run_key = format!("{}:{run_tag}", options.id);
    let run_dir = workspace
        .join("research")
        .join("probes")
        .join(&options.id)
        .join(&run_tag);
    let work_dir = run_dir.join("work");
    let prog_rel = format!("program/{script_name}");
    stage_readonly_file(&work_dir.join(&prog_rel), &script_bytes)?;
    for (rel, bytes) in &staged_inputs {
        stage_readonly_file(&work_dir.join(rel), bytes)?;
    }

    let scan_root = if output_dir_rel == "." {
        work_dir.clone()
    } else {
        let dir = work_dir.join(&output_dir_rel);
        fs::create_dir_all(&dir).map_err(|e| CoreError::format_io(&dir, e))?;
        dir
    };

    let mut before_tree = BTreeMap::new();
    snapshot_output_tree(&scan_root, "", &mut before_tree)?;

    let interpreter = detect_probe_interpreter(&options.script, &script_bytes);
    let config_doc = json!({
        "id": options.id,
        "question": options.question,
        "script": prog_rel,
        "output_dir": output_dir_rel,
        "timeout_seconds": options.timeout_seconds,
        "cycle_id": options.cycle_id,
        "program_path": options.program_path,
        "read_outputs": options.read_outputs,
        "interpreter": interpreter,
    });
    let config_sha256 =
        write_canonical_json_file(&run_dir.join("config.json"), &config_doc, false)?;

    let intent_req = format!("probe:{run_key}:intent");
    let _ = store.mutate_serialized(
        "probe.launch",
        json!({"id": options.id, "run_tag": run_tag, "config_sha256": config_sha256}),
        &intent_req,
        |tx, _| {
            tx.put_record(
                "probe_intent",
                &run_key,
                json!({
                    "id": run_key,
                    "probe_id": options.id,
                    "question": options.question,
                    "cycle_id": options.cycle_id,
                    "program_path": options.program_path,
                }),
            )?;
            tx.put_record(
                "probe_launch",
                &run_key,
                json!({
                    "id": run_key,
                    "probe_id": options.id,
                    "config_sha256": config_sha256,
                    "run_dir": format!("research/probes/{}/{run_tag}", options.id),
                }),
            )?;
            Ok(json!({"run_key": run_key}))
        },
    )?;

    let stdout_path = run_dir.join("stdout");
    let stderr_path = run_dir.join("stderr");
    let args = vec![prog_rel.clone()];
    let outcome = execute_capped_command(CappedCommandParams {
        program: &interpreter,
        args: &args,
        work_dir: &work_dir,
        stdout_path: &stdout_path,
        stderr_path: &stderr_path,
        timeout_seconds: options.timeout_seconds,
        stream_limit_bytes: options.stream_limit_bytes,
        seed: None,
    })
    .await?;

    let mut after_tree = BTreeMap::new();
    let capture_failure = snapshot_output_tree(&scan_root, "", &mut after_tree)
        .err()
        .map(|e| e.to_string());

    let outputs_unread = options.cycle_id.is_some() && options.read_outputs.is_empty();
    let artifacts = store.build_artifact_store();
    let stdout_bytes = read_regular_file(&stdout_path)?;
    let stderr_bytes = read_regular_file(&stderr_path)?;
    let stdout_ref = store_probe_blob(&artifacts, &stdout_bytes, "text/plain", outputs_unread)?;
    let stderr_ref = store_probe_blob(&artifacts, &stderr_bytes, "text/plain", outputs_unread)?;

    let mut captured_outputs: Vec<Value> = Vec::new();
    let mut artifact_entries: Vec<Value> = vec![
        json!({"role": "stdout", "artifact": stdout_ref}),
        json!({"role": "stderr", "artifact": stderr_ref}),
    ];
    if capture_failure.is_none() {
        for (rel, after_sig) in &after_tree {
            let changed = before_tree.get(rel).is_none_or(|prev| prev != after_sig);
            if !changed {
                continue;
            }
            let bytes = read_regular_file(&scan_root.join(rel))?;
            let media = guess_media_type(rel);
            let aref = store_probe_blob(&artifacts, &bytes, media, outputs_unread)?;
            captured_outputs.push(json!({"path": rel, "artifact": aref}));
            artifact_entries.push(json!({"role": "output", "path": rel, "artifact": aref}));
        }
    }

    let exit_status = if capture_failure.is_some() {
        Value::String("failed".into())
    } else {
        match outcome.status.as_str() {
            "timed_out" => Value::String("timed_out".into()),
            "partial" => Value::String("output_bound".into()),
            "completed" => Value::Number(0.into()),
            _ => outcome
                .exit_code
                .map_or_else(|| Value::String("failed".into()), |c| json!(c)),
        }
    };

    let terminal_doc = json!({
        "status": outcome.status,
        "exit_code": outcome.exit_code,
        "exit_status": exit_status,
        "duration_s": outcome.duration_s,
        "config_sha256": config_sha256,
        "capture_failure": capture_failure,
        "runtime": build_runtime_json(),
    });
    let _ = write_canonical_json_file(&run_dir.join("terminal.json"), &terminal_doc, false)?;

    let probe_record = json!({
        "id": options.id,
        "run_key": run_key,
        "question": options.question,
        "observation": options.observation,
        "cycle_id": options.cycle_id,
        "program_path": options.program_path,
        "read_outputs": options.read_outputs,
        "outputs_unread": outputs_unread,
        "exit_status": exit_status,
        "duration_s": outcome.duration_s,
        "stdout": stdout_ref,
        "stderr": stderr_ref,
        "outputs": captured_outputs,
        "capture_failure": capture_failure,
    });

    let finish_req = format!("probe:{run_key}:record");
    store.mutate_serialized(
        "probe.record",
        json!({"id": options.id, "run_key": run_key}),
        &finish_req,
        |tx, _| {
            tx.put_record(
                "probe_artifact",
                &run_key,
                json!({
                    "id": run_key,
                    "probe_id": options.id,
                    "sealed": outputs_unread,
                    "artifacts": artifact_entries,
                }),
            )?;
            tx.put_record("probe", &options.id, probe_record.clone())?;
            Ok(probe_record)
        },
    )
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
    if compute_canonical_digest(&job_doc).ok()? != ready_sha {
        return None;
    }
    let config = job_doc.get("config")?;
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

async fn execute_released_colab_job(ctx: &ColabReleaseContext<'_>) -> CoreResult<bool> {
    let go_path = ctx.job_dir.join(format!("GO-{}", ctx.nonce));
    let started_path = ctx.job_dir.join(format!("STARTED-{}", ctx.nonce));
    let result_dir = ctx.sync_root.join("results").join(ctx.job_id);
    if !go_path.is_file() || started_path.exists() || result_dir.join("DONE").exists() {
        return Ok(false);
    }

    let go_bytes = read_regular_file(&go_path)?;
    let go_raw = String::from_utf8(go_bytes)
        .map_err(|e| CoreError::Validation(format!("invalid UTF-8 in GO file: {e}")))?;
    let go_doc = parse_strict_json(&go_raw, 64)?;
    if go_doc.get("admission_id") != ctx.job_doc.get("admission_id")
        || go_doc.get("job_sha256").and_then(Value::as_str) != Some(ctx.job_sha)
        || encode_canonical_json(go_doc.get("worker").unwrap_or(&Value::Null))?
            != encode_canonical_json(ctx.worker)?
    {
        return Ok(false);
    }

    let started_doc = encode_canonical_json(&json!({
        "job_sha256": ctx.job_sha,
        "worker_nonce": ctx.nonce,
    }))?;
    if !create_exclusive_private_file(&started_path, started_doc.as_bytes())? {
        return Ok(false);
    }

    let config = ctx
        .job_doc
        .get("config")
        .ok_or_else(|| CoreError::Validation("colab job missing config object".into()))?;
    let work_parent = ctx.sync_root.join("_work").join(ctx.job_id).join(ctx.nonce);
    let work_dir = work_parent.join("work");
    for sub in ["logs", "results", "plots"] {
        fs::create_dir_all(work_dir.join(sub))
            .map_err(|e| CoreError::format_io(&work_dir.join(sub), e))?;
    }

    if let Some(files) = config.get("files").and_then(Value::as_array) {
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
            let src = verify_no_symlink_components(ctx.job_dir, &rel)?;
            let bytes = read_regular_file(&src)?;
            if compute_sha256_hex(&bytes) != expected_sha {
                return Err(CoreError::Validation(format!(
                    "colab input digest mismatch for '{rel}'"
                )));
            }
            stage_readonly_file(&work_dir.join(&rel), &bytes)?;
        }
    }

    let script_raw = config
        .get("script")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Validation("colab config missing script".into()))?;
    let script_rel = normalize_safe_rel_path("config.script", script_raw, false)?;
    let stem = Path::new(&script_rel)
        .file_stem()
        .and_then(|s| s.to_str())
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
    let declared_outputs: Vec<String> = config
        .get("declared_outputs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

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
    })
    .await?;

    let sealed_files = build_output_seal(&work_parent, &stem, &declared_outputs)?;
    fs::create_dir_all(&result_dir).map_err(|e| CoreError::format_io(&result_dir, e))?;
    for entry in &sealed_files {
        if let Some(rel) = entry.get("path").and_then(Value::as_str) {
            let bytes = read_regular_file(&work_parent.join(rel))?;
            let dest = result_dir.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
            }
            write_atomic_bytes(&dest, &bytes, false)?;
        }
    }

    let terminal_doc = json!({
        "status": outcome.status,
        "exit_code": outcome.exit_code,
        "duration_s": outcome.duration_s,
        "config_sha256": ctx.config_sha,
        "actual_argv": [interpreter, script_rel],
        "runtime": build_runtime_json(),
        "backend": "colab",
        "output_seal": {
            "schema_version": 1,
            "origin": "worker",
            "files": sealed_files,
        },
    });
    let manifest_doc = json!({
        "job_sha256": ctx.job_sha,
        "worker": ctx.worker,
        "terminal": terminal_doc,
        "files": sealed_files,
    });
    let manifest_sha =
        write_canonical_json_file(&result_dir.join("manifest.json"), &manifest_doc, false)?;
    write_atomic_bytes(&result_dir.join("DONE"), manifest_sha.as_bytes(), false)?;
    Ok(true)
}

pub async fn serve_colab_once(
    sync_root: &Path,
    stream_limit_bytes: u64,
) -> CoreResult<ColabScanResult> {
    if !sync_root.is_dir() {
        return Err(CoreError::Usage(format!(
            "EXACTORY_LAB_COLAB_DIR is not an existing directory: {}",
            sync_root.display()
        )));
    }
    if stream_limit_bytes == 0 {
        return Err(CoreError::Usage(
            "stream_limit_bytes must be greater than zero".into(),
        ));
    }

    write_runner_alive(sync_root)?;
    let jobs_dir = sync_root.join("jobs");
    if !jobs_dir.is_dir() {
        return Ok(ColabScanResult {
            claimed: Vec::new(),
            executed: None,
        });
    }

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

    for (idx, job_id) in job_ids.iter().enumerate() {
        let job_dir = jobs_dir.join(job_id);
        let Some((job_doc, job_sha, config_sha)) = verify_colab_job(&job_dir, job_id) else {
            continue;
        };

        let processed_path = job_dir.join("PROCESSED");
        if !processed_path.exists() {
            let nonce = generate_worker_nonce(job_id, idx);
            let worker = json!({
                "worker_nonce": nonce,
                "runtime": build_runtime_json(),
                "job_sha256": job_sha,
            });
            let worker_bytes = encode_canonical_json(&worker)?;
            if create_exclusive_private_file(&processed_path, worker_bytes.as_bytes())? {
                let claims_dir = job_dir.join("claims");
                fs::create_dir_all(&claims_dir)
                    .map_err(|e| CoreError::format_io(&claims_dir, e))?;
                write_atomic_bytes(
                    &claims_dir.join(format!("{nonce}.json")),
                    worker_bytes.as_bytes(),
                    false,
                )?;
                claimed.push(job_id.clone());
            }
            continue;
        }

        if executed.is_none()
            && let Ok(proc_bytes) = read_regular_file(&processed_path)
            && let Ok(proc_raw) = String::from_utf8(proc_bytes)
            && let Ok(worker) = parse_strict_json(&proc_raw, 32)
            && let Some(nonce) = worker.get("worker_nonce").and_then(Value::as_str)
            && validate_identifier_token("worker_nonce", nonce).is_ok()
            && execute_released_colab_job(&ColabReleaseContext {
                sync_root,
                job_dir: &job_dir,
                job_id,
                job_doc: &job_doc,
                job_sha: &job_sha,
                config_sha: &config_sha,
                worker: &worker,
                nonce,
                stream_limit_bytes,
            })
            .await?
        {
            executed = Some(job_id.clone());
        }
    }

    Ok(ColabScanResult { claimed, executed })
}

pub async fn serve_colab_loop(
    sync_root: &Path,
    poll_secs: f64,
    run_once: bool,
) -> CoreResult<ColabScanResult> {
    validate_positive_timeout(poll_secs)?;
    if run_once {
        return serve_colab_once(sync_root, DEFAULT_STREAM_LIMIT_BYTES).await;
    }
    let sleep_dur = Duration::from_secs_f64(poll_secs);
    loop {
        let last = serve_colab_once(sync_root, DEFAULT_STREAM_LIMIT_BYTES).await?;
        tokio::select! {
            () = tokio::time::sleep(sleep_dur) => {}
            _ = tokio::signal::ctrl_c() => return Ok(last),
        }
    }
}
