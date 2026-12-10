use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use reqwest::header::{
    ACCEPT, AUTHORIZATION, COOKIE, ETAG, HeaderMap, HeaderName, HeaderValue, IF_NONE_MATCH,
    LOCATION, PROXY_AUTHORIZATION, RETRY_AFTER,
};
use reqwest::{Client, Method, StatusCode};
use semver::Version;
use serde::{Deserialize, Serialize};
use tar::Archive;
use tracing::debug;
use url::Url;

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{
    compute_sha256_hex, ensure_private_dir, read_regular_file_capped, write_atomic_bytes,
    write_atomic_executable_bytes,
};
use crate::http_guard::{build_no_redirect_client, is_redirect_status, truncate_error_body};
use crate::settings::UpdateMode;

pub const UPDATE_STATE_SCHEMA_VERSION: u32 = 1;
pub const RELEASE_TAG_PREFIX: &str = "exactory--v";
pub const DEFAULT_CHECK_COOLDOWN_SECS: i64 = 3_600;
pub const DEFAULT_ERROR_COOLDOWN_SECS: i64 = 900;
pub const MAX_RETRY_AFTER_SECS: i64 = 6 * 3_600;
pub const DEFAULT_METADATA_TIMEOUT_SECS: u64 = 15;
pub const PLUGIN_CHECKSUM_TIMEOUT_SECS: u64 = 15;
pub const PLUGIN_ARCHIVE_TIMEOUT_SECS: u64 = 60;
pub const FOREGROUND_LOCK_WAIT_MS: u64 = 10_000;
pub const FOREGROUND_LOCK_POLL_MS: u64 = 200;
pub const MAX_EXTRACTED_BINARY_BYTES: u64 = 256 * 1024 * 1024;
pub const UPDATE_MODE_ENV_NAME: &str = "EXACTORY_UPDATE_MODE";
pub const UPDATE_REEXEC_ENV_NAME: &str = "EXACTORY_UPDATE_REEXECED";

const PRODUCTION_API_BASE_URL: &str = "https://api.github.com";
const PRODUCTION_DOWNLOAD_BASE_URL: &str =
    "https://github.com/exactory/exactory-client/releases/download";
const PRODUCTION_ALLOWED_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const RELEASES_LIST_PATH: &str = "/repos/exactory/exactory-client/releases?per_page=30";
const RELEASES_LATEST_PATH: &str = "/repos/exactory/exactory-client/releases/latest";
const GITHUB_API_VERSION_HEADER: &str = "x-github-api-version";
const GITHUB_API_VERSION_VALUE: &str = "2022-11-28";
const MAX_REDIRECT_HOPS_COUNT: usize = 5;
const MAX_METADATA_JSON_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SHA256SUMS_BYTES: u64 = 256 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_STATE_FILE_BYTES: u64 = 256 * 1024;
const MAX_MANIFEST_FILE_BYTES: u64 = 128 * 1024;
const MAX_INSTALLED_TARGETS_COUNT: usize = 16;
const MAX_FAILED_TARGETS_COUNT: usize = 32;
const MAX_ETAG_LEN: usize = 256;
const MAX_LAST_ERROR_CHARS: usize = 300;
const STATE_FILE_NAME: &str = "update-state.json";
const LOCK_FILE_NAME: &str = "update.lock";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShadowPosition {
    Before,
    After,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowBinary {
    pub path: String,
    pub position: ShadowPosition,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetVersionRecord {
    #[serde(default)]
    pub last_installed_version: Option<String>,
    #[serde(default)]
    pub last_seen_version: Option<String>,
    #[serde(default)]
    pub updated_unix: i64,
}

fn default_update_schema_version() -> u32 {
    UPDATE_STATE_SCHEMA_VERSION
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateState {
    #[serde(default = "default_update_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub last_checked_unix: Option<i64>,
    #[serde(default)]
    pub next_allowed_check_unix: Option<i64>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub etag_url: Option<String>,
    #[serde(default)]
    pub latest_available_version: Option<String>,
    #[serde(default)]
    pub installed_targets: BTreeMap<String, TargetVersionRecord>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub failed_targets: BTreeMap<String, i64>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            schema_version: UPDATE_STATE_SCHEMA_VERSION,
            last_checked_unix: None,
            next_allowed_check_unix: None,
            etag: None,
            etag_url: None,
            latest_available_version: None,
            installed_targets: BTreeMap::new(),
            last_error: None,
            failed_targets: BTreeMap::new(),
        }
    }
}

impl UpdateState {
    #[must_use]
    pub fn find_target_record(&self, target_path: &Path) -> Option<&TargetVersionRecord> {
        let key = format_canonical_key(target_path);
        self.installed_targets.get(&key)
    }

    pub fn record_target_installed(&mut self, target_path: &Path, version: &str, now_unix: i64) {
        let key = format_canonical_key(target_path);
        let entry = self.installed_targets.entry(key).or_default();
        entry.last_installed_version = Some(version.to_string());
        entry.updated_unix = now_unix;
        self.prune_installed_targets();
    }

    #[must_use]
    pub fn is_plugin_target_in_cooldown(
        &self,
        plugin_root: &Path,
        version: &str,
        now_unix: i64,
    ) -> bool {
        let key = format_plugin_failure_key(plugin_root, version);
        self.failed_targets
            .get(&key)
            .is_some_and(|retry_after| now_unix < *retry_after)
    }

    pub fn record_plugin_target_failure(
        &mut self,
        plugin_root: &Path,
        version: &str,
        retry_after_unix: i64,
        now_unix: i64,
    ) {
        let key = format_plugin_failure_key(plugin_root, version);
        self.failed_targets.insert(key, retry_after_unix);
        self.prune_failed_targets(now_unix);
    }

    pub fn clear_plugin_target_failure(&mut self, plugin_root: &Path, version: &str) {
        let key = format_plugin_failure_key(plugin_root, version);
        self.failed_targets.remove(&key);
    }

    fn prune_installed_targets(&mut self) {
        if self.installed_targets.len() <= MAX_INSTALLED_TARGETS_COUNT {
            return;
        }
        let mut by_age: Vec<(i64, String)> = self
            .installed_targets
            .iter()
            .map(|(k, v)| (v.updated_unix, k.clone()))
            .collect();
        by_age.sort();
        let excess = self
            .installed_targets
            .len()
            .saturating_sub(MAX_INSTALLED_TARGETS_COUNT);
        for (_, key) in by_age.into_iter().take(excess) {
            self.installed_targets.remove(&key);
        }
    }

    fn prune_failed_targets(&mut self, now_unix: i64) {
        self.failed_targets
            .retain(|_, retry_after| *retry_after > now_unix);
        if self.failed_targets.len() <= MAX_FAILED_TARGETS_COUNT {
            return;
        }
        let mut by_expiry: Vec<(i64, String)> = self
            .failed_targets
            .iter()
            .map(|(k, v)| (*v, k.clone()))
            .collect();
        by_expiry.sort();
        let excess = self
            .failed_targets
            .len()
            .saturating_sub(MAX_FAILED_TARGETS_COUNT);
        for (_, key) in by_expiry.into_iter().take(excess) {
            self.failed_targets.remove(&key);
        }
    }
}

#[derive(Debug)]
pub struct UpdateLockGuard {
    _file: File,
}

#[derive(Debug, Clone)]
pub struct UpdateEndpoints {
    api_base_url: String,
    download_base_url: String,
    allowed_hosts: Vec<String>,
    require_https: bool,
}

impl UpdateEndpoints {
    #[must_use]
    pub fn production() -> Self {
        Self {
            api_base_url: PRODUCTION_API_BASE_URL.to_string(),
            download_base_url: PRODUCTION_DOWNLOAD_BASE_URL.to_string(),
            allowed_hosts: PRODUCTION_ALLOWED_HOSTS
                .iter()
                .map(|host| (*host).to_string())
                .collect(),
            require_https: true,
        }
    }

    pub fn with_custom_bases(
        api_base_url: &str,
        download_base_url: &str,
        allowed_hosts: Vec<String>,
        require_https: bool,
    ) -> CoreResult<Self> {
        let normalized_hosts: Vec<String> = allowed_hosts
            .into_iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        if normalized_hosts.is_empty() {
            return Err(CoreError::Usage(
                "update endpoint allowed_hosts must not be empty".into(),
            ));
        }
        let api = api_base_url.trim_end_matches('/').to_string();
        let download = download_base_url.trim_end_matches('/').to_string();
        let endpoints = Self {
            api_base_url: api,
            download_base_url: download,
            allowed_hosts: normalized_hosts,
            require_https,
        };
        let parsed_api = parse_validated_url(&endpoints.api_base_url, &endpoints)?;
        let parsed_dl = parse_validated_url(&endpoints.download_base_url, &endpoints)?;
        let _ = (parsed_api, parsed_dl);
        Ok(endpoints)
    }

    fn build_metadata_url(&self, current: &Version) -> CoreResult<Url> {
        let suffix = if current.pre.is_empty() {
            RELEASES_LATEST_PATH
        } else {
            RELEASES_LIST_PATH
        };
        parse_validated_url(&format!("{}{suffix}", self.api_base_url), self)
    }

    fn build_release_asset_url(&self, version: &str, file_name: &str) -> CoreResult<Url> {
        let raw = format!(
            "{}/{RELEASE_TAG_PREFIX}{version}/{file_name}",
            self.download_base_url
        );
        parse_validated_url(&raw, self)
    }

    fn is_host_allowed(&self, host: &str) -> bool {
        self.allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitHubReleaseEntry {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseSource {
    Track,
    ExactVersion(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateTargetPlan {
    pub target_path: PathBuf,
    pub source: ReleaseSource,
    pub is_plugin_managed_default: bool,
    pub skip_current_version_check: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    UpToDate,
    Available,
    Installed,
    Declined,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateReport {
    pub status: UpdateStatus,
    pub current_version: String,
    pub target_version: Option<String>,
    pub target_path: String,
    pub update_mode: UpdateMode,
    pub shadow_paths: Vec<ShadowBinary>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BannerUpdateState {
    pub just_updated: bool,
    pub pending_restart_version: Option<String>,
}

pub struct UpdateRuntimeOptions<'a> {
    pub state_dir: &'a Path,
    pub current_version: &'a str,
    pub current_exe: &'a Path,
    pub plugin_root: Option<&'a Path>,
    pub path_env: Option<&'a OsStr>,
    pub effective_mode: UpdateMode,
    pub endpoints: &'a UpdateEndpoints,
    pub now_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundOutcome {
    Installed {
        version: String,
        shadow_paths: Vec<ShadowBinary>,
    },
    Available {
        version: String,
    },
    UpToDate,
    Skipped,
}

pub struct ForegroundUpdateRequest<'a> {
    pub check_only: bool,
    pub plugin_bin: bool,
    pub explicit_version: Option<&'a str>,
    pub assume_yes: bool,
    pub is_interactive: bool,
    pub checksum_timeout: Duration,
    pub archive_timeout: Duration,
    pub lock_wait: Duration,
    pub lock_poll: Duration,
}

struct FetchResponse {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

struct MetadataFetchError {
    error: CoreError,
    retry_after_unix: i64,
}

#[derive(Deserialize)]
struct PluginManifestVersion {
    version: String,
}

#[must_use]
pub fn resolve_current_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

#[must_use]
pub fn canonicalize_or_owned(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn format_canonical_key(path: &Path) -> String {
    canonicalize_or_owned(path).display().to_string()
}

fn format_plugin_failure_key(plugin_root: &Path, version: &str) -> String {
    format!("{}::{version}", format_canonical_key(plugin_root))
}

#[must_use]
pub fn resolve_plugin_native_path(plugin_root: &Path) -> PathBuf {
    canonicalize_or_owned(plugin_root).join("bin/exactory-native")
}

pub fn resolve_current_target_triple() -> CoreResult<&'static str> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => Ok("aarch64-apple-darwin"),
        ("x86_64", "macos") => Ok("x86_64-apple-darwin"),
        ("x86_64", "linux") => Ok("x86_64-unknown-linux-gnu"),
        ("aarch64", "linux") => Ok("aarch64-unknown-linux-gnu"),
        (arch, os) => Err(CoreError::Usage(format!(
            "unsupported platform for self-update: {arch}-{os}"
        ))),
    }
}

#[must_use]
pub fn resolve_effective_update_mode(
    config_mode: UpdateMode,
    env_value: Option<&str>,
) -> (UpdateMode, Option<String>) {
    let Some(raw) = env_value.map(str::trim).filter(|v| !v.is_empty()) else {
        return (config_mode, None);
    };
    match UpdateMode::parse_label(raw) {
        Ok(mode) => (mode, None),
        Err(err) => (
            config_mode,
            Some(format!(
                "warning: ignoring invalid {UPDATE_MODE_ENV_NAME} ({err}); using configured mode '{}'",
                config_mode.as_str()
            )),
        ),
    }
}

pub fn parse_strict_update_mode(
    config_mode: UpdateMode,
    env_value: Option<&str>,
) -> CoreResult<UpdateMode> {
    let Some(raw) = env_value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(config_mode);
    };
    UpdateMode::parse_label(raw)
        .map_err(|err| CoreError::Usage(format!("invalid {UPDATE_MODE_ENV_NAME}: {err}")))
}

#[must_use]
pub fn is_auto_update_eligible(
    is_debug: bool,
    exactory_bin: Option<&OsStr>,
    ci_env: Option<&str>,
    env_update_mode: Option<&str>,
    effective_mode: UpdateMode,
) -> bool {
    if is_debug || exactory_bin.is_some_and(|v| !v.is_empty()) {
        return false;
    }
    if effective_mode == UpdateMode::Off {
        return false;
    }
    let has_explicit_env_mode = env_update_mode.is_some_and(|v| !v.trim().is_empty());
    let is_ci = ci_env.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    });
    !is_ci || has_explicit_env_mode
}

pub fn validate_release_version(raw: &str) -> CoreResult<Version> {
    let bytes = raw.as_bytes();
    let has_valid_start = bytes.first().is_some_and(u8::is_ascii_alphanumeric);
    let has_valid_chars = bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-');
    if raw.is_empty() || !has_valid_start || !has_valid_chars || raw.contains("..") {
        return Err(CoreError::Usage(format!("invalid release version: '{raw}'")));
    }
    Version::parse(raw)
        .map_err(|_| CoreError::Usage(format!("release version must be valid SemVer: '{raw}'")))
}

pub fn read_plugin_manifest_version(plugin_root: &Path) -> CoreResult<String> {
    let manifest_path = canonicalize_or_owned(plugin_root).join(".claude-plugin/plugin.json");
    let raw = read_regular_file_capped(&manifest_path, MAX_MANIFEST_FILE_BYTES)?;
    let parsed: PluginManifestVersion = serde_json::from_slice(&raw).map_err(|e| {
        CoreError::Validation(format!(
            "invalid plugin manifest {}: {e}",
            manifest_path.display()
        ))
    })?;
    let trimmed = parsed.version.trim();
    validate_release_version(trimmed)?;
    Ok(trimmed.to_string())
}

pub fn resolve_update_plan(
    current_exe: &Path,
    plugin_root: Option<&Path>,
    plugin_bin: bool,
    explicit_version: Option<&str>,
) -> CoreResult<UpdateTargetPlan> {
    let current_canon = canonicalize_or_owned(current_exe);
    let validated_explicit = explicit_version
        .map(|raw| {
            let trimmed = raw.trim();
            validate_release_version(trimmed)?;
            Ok::<String, CoreError>(trimmed.to_string())
        })
        .transpose()?;

    if plugin_bin {
        let Some(root) = plugin_root.filter(|p| !p.as_os_str().is_empty()) else {
            return Err(CoreError::Usage(
                "--plugin-bin requires EXACTORY_PLUGIN_ROOT to be set".into(),
            ));
        };
        let target_path = resolve_plugin_native_path(root);
        let differs_from_running = target_path != current_canon;
        return match validated_explicit {
            Some(version) => Ok(UpdateTargetPlan {
                target_path,
                source: ReleaseSource::ExactVersion(version),
                is_plugin_managed_default: false,
                skip_current_version_check: true,
            }),
            None => {
                let manifest_version = read_plugin_manifest_version(root)?;
                Ok(UpdateTargetPlan {
                    target_path,
                    source: ReleaseSource::ExactVersion(manifest_version),
                    is_plugin_managed_default: true,
                    skip_current_version_check: differs_from_running,
                })
            }
        };
    }

    if let Some(version) = validated_explicit {
        return Ok(UpdateTargetPlan {
            target_path: current_canon,
            source: ReleaseSource::ExactVersion(version),
            is_plugin_managed_default: false,
            skip_current_version_check: true,
        });
    }

    if let Some(root) = plugin_root.filter(|p| !p.as_os_str().is_empty())
        && current_canon == resolve_plugin_native_path(root)
    {
        let manifest_version = read_plugin_manifest_version(root)?;
        return Ok(UpdateTargetPlan {
            target_path: current_canon,
            source: ReleaseSource::ExactVersion(manifest_version),
            is_plugin_managed_default: true,
            skip_current_version_check: false,
        });
    }

    Ok(UpdateTargetPlan {
        target_path: current_canon,
        source: ReleaseSource::Track,
        is_plugin_managed_default: false,
        skip_current_version_check: false,
    })
}

#[must_use]
pub fn select_next_release_version(
    current: &Version,
    releases: &[GitHubReleaseEntry],
) -> Option<String> {
    let allow_prerelease = !current.pre.is_empty();
    let mut best: Option<(Version, String)> = None;
    for entry in releases {
        if entry.draft {
            continue;
        }
        let Some(raw_ver) = entry.tag_name.strip_prefix(RELEASE_TAG_PREFIX) else {
            continue;
        };
        let Ok(parsed) = validate_release_version(raw_ver) else {
            continue;
        };
        if !allow_prerelease && (entry.prerelease || !parsed.pre.is_empty()) {
            continue;
        }
        if parsed <= *current {
            continue;
        }
        if best.as_ref().is_none_or(|(prev, _)| parsed > *prev) {
            best = Some((parsed, raw_ver.to_string()));
        }
    }
    best.map(|(_, raw)| raw)
}

pub fn parse_sha256sums_entry(contents: &str, archive_name: &str) -> CoreResult<String> {
    let mut expected: Option<String> = None;
    let mut match_count: usize = 0;
    for raw_line in contents.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(split_idx) = line.find(|c: char| c.is_ascii_whitespace()) else {
            continue;
        };
        let hash_part = &line[..split_idx];
        let mut file_part = line[split_idx..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(stripped) = file_part.strip_prefix('*') {
            file_part = stripped;
        }
        if let Some(stripped) = file_part.strip_prefix("./") {
            file_part = stripped;
        }
        if file_part == archive_name {
            expected = Some(hash_part.to_ascii_lowercase());
            match_count = match_count.saturating_add(1);
        }
    }
    if match_count != 1 {
        return Err(CoreError::Validation(format!(
            "expected one SHA256SUMS entry for {archive_name}, found {match_count}"
        )));
    }
    let digest = expected.unwrap_or_default();
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CoreError::Validation(format!(
            "invalid SHA-256 digest in SHA256SUMS for {archive_name}"
        )));
    }
    Ok(digest)
}

pub fn extract_verified_binary_from_targz(
    archive_bytes: &[u8],
    expected_sha256_hex: &str,
    version: &str,
    target_triple: &str,
    max_binary_bytes: u64,
) -> CoreResult<Vec<u8>> {
    let expected = expected_sha256_hex.to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CoreError::Validation("invalid expected SHA-256 digest".into()));
    }
    let actual = compute_sha256_hex(archive_bytes);
    if actual != expected {
        return Err(CoreError::Validation(format!(
            "SHA-256 verification failed for exactory {version} archive"
        )));
    }

    let expected_nested_dir = format!("exactory-{version}-{target_triple}");
    let decoder = GzDecoder::new(archive_bytes);
    let mut archive = Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| CoreError::Validation(format!("failed reading release archive: {e}")))?;

    let mut matched: Option<Vec<u8>> = None;
    for entry_result in entries {
        let entry = entry_result
            .map_err(|e| CoreError::Validation(format!("corrupt tar entry in archive: {e}")))?;
        let entry_path = entry
            .path()
            .map_err(|e| CoreError::Validation(format!("invalid entry path in archive: {e}")))?;
        let mut normal_parts = Vec::new();
        for component in entry_path.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => normal_parts.push(part),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(CoreError::Validation(
                        "refusing release archive containing path traversal or absolute path"
                            .into(),
                    ));
                }
            }
        }
        let is_match = match normal_parts.as_slice() {
            [file] => *file == OsStr::new("exactory"),
            [dir, file] => {
                *dir == OsStr::new(expected_nested_dir.as_str()) && *file == OsStr::new("exactory")
            }
            _ => false,
        };
        if !is_match {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            return Err(CoreError::Validation(
                "refusing non-regular exactory entry in release archive".into(),
            ));
        }
        if matched.is_some() {
            return Err(CoreError::Validation(
                "refusing release archive with duplicate exactory entries".into(),
            ));
        }
        let mut buf = Vec::new();
        entry
            .take(max_binary_bytes.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| CoreError::Validation(format!("failed extracting exactory binary: {e}")))?;
        if buf.len() as u64 > max_binary_bytes {
            return Err(CoreError::Validation(format!(
                "extracted exactory binary exceeds {max_binary_bytes}-byte limit"
            )));
        }
        matched = Some(buf);
    }

    matched.ok_or_else(|| {
        CoreError::Validation("release archive does not contain an exactory binary".into())
    })
}

#[must_use]
pub fn load_update_state(state_dir: &Path) -> UpdateState {
    let state_path = state_dir.join(STATE_FILE_NAME);
    let Ok(bytes) = read_regular_file_capped(&state_path, MAX_STATE_FILE_BYTES) else {
        return UpdateState::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub fn save_update_state(state_dir: &Path, state: &UpdateState) -> CoreResult<()> {
    ensure_private_dir(state_dir)?;
    let mut normalized = state.clone();
    normalized.schema_version = UPDATE_STATE_SCHEMA_VERSION;
    normalized.prune_installed_targets();
    let state_path = state_dir.join(STATE_FILE_NAME);
    let bytes = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| CoreError::Json(format!("failed encoding update state: {e}")))?;
    write_atomic_bytes(&state_path, &bytes, true)
}

fn open_update_lock_file(state_dir: &Path) -> CoreResult<(PathBuf, File)> {
    ensure_private_dir(state_dir)?;
    let lock_path = state_dir.join(LOCK_FILE_NAME);
    if let Ok(meta) = fs::symlink_metadata(&lock_path)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(CoreError::Validation(format!(
            "refusing symlink or non-regular lock file: {}",
            lock_path.display()
        )));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options
        .open(&lock_path)
        .map_err(|e| CoreError::format_io(&lock_path, e))?;
    Ok((lock_path, file))
}

pub fn try_acquire_update_lock(state_dir: &Path) -> CoreResult<Option<UpdateLockGuard>> {
    let (lock_path, file) = open_update_lock_file(state_dir)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(UpdateLockGuard { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(CoreError::format_io(&lock_path, err)),
    }
}

pub async fn acquire_update_lock_with_wait(
    state_dir: &Path,
    timeout: Duration,
    poll_interval: Duration,
) -> CoreResult<UpdateLockGuard> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(guard) = try_acquire_update_lock(state_dir)? {
            return Ok(guard);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(CoreError::Validation(
                "another exactory update is in progress; retry shortly".into(),
            ));
        }
        let sleep_for = poll_interval.min(deadline.saturating_duration_since(now));
        tokio::time::sleep(sleep_for).await;
    }
}

#[must_use]
pub fn is_version_strictly_newer(candidate: &str, current: &str) -> bool {
    match (Version::parse(candidate), Version::parse(current)) {
        (Ok(cand), Ok(curr)) => cand > curr,
        _ => false,
    }
}

#[must_use]
pub fn acknowledge_running_version(
    state_dir: &Path,
    current_exe: &Path,
    current_version: &str,
    now_unix: i64,
) -> BannerUpdateState {
    let mut state = load_update_state(state_dir);
    let key = format_canonical_key(current_exe);
    let Some(record) = state.installed_targets.get(&key) else {
        return BannerUpdateState::default();
    };
    let installed = record.last_installed_version.as_deref();
    let seen = record.last_seen_version.as_deref();
    if installed == Some(current_version) && seen != Some(current_version) {
        if let Some(mut_record) = state.installed_targets.get_mut(&key) {
            mut_record.last_seen_version = Some(current_version.to_string());
            mut_record.updated_unix = now_unix;
        }
        if let Err(err) = save_update_state(state_dir, &state) {
            debug!(error = %err, "failed saving acknowledged update version");
        }
        return BannerUpdateState {
            just_updated: true,
            pending_restart_version: None,
        };
    }
    let pending_restart_version = installed
        .filter(|ver| is_version_strictly_newer(ver, current_version))
        .map(str::to_string);
    BannerUpdateState {
        just_updated: false,
        pending_restart_version,
    }
}

#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[must_use]
pub fn scan_shadow_binaries(
    target_path: &Path,
    path_env: Option<&OsStr>,
    plugin_root: Option<&Path>,
) -> Vec<ShadowBinary> {
    let Some(raw_path) = path_env else {
        return Vec::new();
    };
    let target_canon = canonicalize_or_owned(target_path);
    let wrapper_canon = plugin_root
        .filter(|p| !p.as_os_str().is_empty())
        .map(|root| canonicalize_or_owned(&root.join("bin/exactory")));
    let mut seen_target = false;
    let mut seen_paths = HashSet::new();
    let mut shadows = Vec::new();

    for dir in std::env::split_paths(raw_path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join("exactory");
        if !is_executable_file(&candidate) {
            continue;
        }
        let canon = canonicalize_or_owned(&candidate);
        if canon == target_canon {
            seen_target = true;
            continue;
        }
        if wrapper_canon.as_deref() == Some(canon.as_path()) {
            continue;
        }
        if seen_paths.insert(canon.clone()) {
            let position = if seen_target {
                ShadowPosition::After
            } else {
                ShadowPosition::Before
            };
            shadows.push(ShadowBinary {
                path: canon.display().to_string(),
                position,
            });
        }
    }

    if !seen_target {
        for shadow in &mut shadows {
            shadow.position = ShadowPosition::After;
        }
    }
    shadows
}

#[must_use]
pub fn format_shadow_notice(shadow_paths: &[ShadowBinary]) -> Option<String> {
    if shadow_paths.is_empty() {
        return None;
    }
    let before: Vec<&str> = shadow_paths
        .iter()
        .filter(|s| s.position == ShadowPosition::Before)
        .map(|s| s.path.as_str())
        .collect();
    let after: Vec<&str> = shadow_paths
        .iter()
        .filter(|s| s.position == ShadowPosition::After)
        .map(|s| s.path.as_str())
        .collect();
    if !before.is_empty() {
        let mut msg = format!(
            "warning: another exactory appears earlier on PATH and takes precedence: {}",
            before.join(", ")
        );
        if !after.is_empty() {
            msg.push_str(&format!("; trailing copies: {}", after.join(", ")));
        }
        return Some(msg);
    }
    let noun = if after.len() == 1 { "copy" } else { "copies" };
    Some(format!(
        "note: other exactory {noun} found on PATH: {}",
        after.join(", ")
    ))
}

#[must_use]
pub fn parse_retry_after_secs(headers: &HeaderMap, now_unix: i64) -> Option<i64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<i64>() {
        return Some(seconds.clamp(0, MAX_RETRY_AFTER_SECS));
    }
    let parsed = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    let delta = parsed.timestamp().saturating_sub(now_unix);
    Some(delta.clamp(0, MAX_RETRY_AFTER_SECS))
}

#[must_use]
pub fn sanitize_error_for_state(err: &CoreError) -> String {
    let raw = err.to_string();
    let stripped = raw.split('?').next().unwrap_or(&raw);
    truncate_error_body(stripped, MAX_LAST_ERROR_CHARS)
}

fn format_safe_url(url: &Url) -> String {
    format!("{}{}", url.origin().ascii_serialization(), url.path())
}

fn parse_validated_url(raw: &str, endpoints: &UpdateEndpoints) -> CoreResult<Url> {
    let parsed =
        Url::parse(raw).map_err(|_| CoreError::RefusedRedirect("invalid update URL".into()))?;
    validate_endpoint_url(&parsed, endpoints)?;
    Ok(parsed)
}

fn validate_endpoint_url(url: &Url, endpoints: &UpdateEndpoints) -> CoreResult<()> {
    let valid_scheme = if endpoints.require_https {
        url.scheme().eq_ignore_ascii_case("https")
    } else {
        matches!(url.scheme(), "http" | "https")
    };
    if !valid_scheme {
        return Err(CoreError::RefusedRedirect(format!(
            "refused non-HTTPS update URL scheme '{}'",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CoreError::RefusedRedirect(
            "refused update URL containing embedded credentials".into(),
        ));
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| CoreError::RefusedRedirect("update URL missing host".into()))?;
    if !endpoints.is_host_allowed(host) {
        return Err(CoreError::RefusedRedirect(format!(
            "refused update redirect or host outside allowlist: {host}"
        )));
    }
    Ok(())
}

fn strip_sensitive_headers(headers: &mut HeaderMap) {
    headers.remove(AUTHORIZATION);
    headers.remove(PROXY_AUTHORIZATION);
    headers.remove(COOKIE);
}

async fn fetch_allowlisted_bytes(
    client: &Client,
    method: Method,
    initial_url: &Url,
    mut headers: HeaderMap,
    endpoints: &UpdateEndpoints,
    max_bytes: u64,
) -> CoreResult<FetchResponse> {
    if method != Method::GET && method != Method::HEAD {
        return Err(CoreError::RefusedRedirect(format!(
            "refused unsupported update HTTP method {method}"
        )));
    }
    strip_sensitive_headers(&mut headers);
    validate_endpoint_url(initial_url, endpoints)?;
    let mut current_url = initial_url.clone();

    for hop in 0..=MAX_REDIRECT_HOPS_COUNT {
        let mut hop_headers = headers.clone();
        strip_sensitive_headers(&mut hop_headers);
        let mut response = client
            .request(method.clone(), current_url.clone())
            .headers(hop_headers)
            .send()
            .await
            .map_err(|e| {
                CoreError::Network(format!(
                    "update request to {} failed: {}",
                    format_safe_url(&current_url),
                    truncate_error_body(&e.without_url().to_string(), 160)
                ))
            })?;

        let status = response.status();
        if is_redirect_status(status) {
            if hop == MAX_REDIRECT_HOPS_COUNT {
                return Err(CoreError::RefusedRedirect(format!(
                    "exceeded {MAX_REDIRECT_HOPS_COUNT} redirects fetching {}",
                    format_safe_url(&current_url)
                )));
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    CoreError::RefusedRedirect(format!(
                        "HTTP {} redirect missing valid Location header on {}",
                        status.as_u16(),
                        format_safe_url(&current_url)
                    ))
                })?;
            let next_url = current_url.join(location).map_err(|_| {
                CoreError::RefusedRedirect(format!(
                    "invalid redirect target on {}",
                    format_safe_url(&current_url)
                ))
            })?;
            validate_endpoint_url(&next_url, endpoints)?;
            current_url = next_url;
            continue;
        }

        if let Some(content_len) = response.content_length()
            && content_len > max_bytes
        {
            return Err(CoreError::Validation(format!(
                "update response from {} exceeds {max_bytes}-byte limit",
                format_safe_url(&current_url)
            )));
        }

        let resp_headers = response.headers().clone();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| {
            CoreError::Network(format!(
                "failed reading update response body from {}: {}",
                format_safe_url(&current_url),
                truncate_error_body(&e.without_url().to_string(), 160)
            ))
        })? {
            let next_len = (bytes.len() as u64)
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| CoreError::Validation("update response size overflow".into()))?;
            if next_len > max_bytes {
                return Err(CoreError::Validation(format!(
                    "update response from {} exceeds {max_bytes}-byte limit",
                    format_safe_url(&current_url)
                )));
            }
            bytes.extend_from_slice(&chunk);
        }

        return Ok(FetchResponse {
            status,
            headers: resp_headers,
            bytes,
        });
    }

    Err(CoreError::RefusedRedirect(format!(
        "redirect limit exceeded after {MAX_REDIRECT_HOPS_COUNT} hops"
    )))
}

async fn query_track_latest(
    opts: &UpdateRuntimeOptions<'_>,
    state: &mut UpdateState,
    timeout: Duration,
) -> Result<Option<String>, MetadataFetchError> {
    let default_retry = opts.now_unix.saturating_add(DEFAULT_ERROR_COOLDOWN_SECS);
    let current = match validate_release_version(opts.current_version) {
        Ok(ver) => ver,
        Err(error) => {
            return Err(MetadataFetchError {
                error,
                retry_after_unix: default_retry,
            });
        }
    };
    let url = match opts.endpoints.build_metadata_url(&current) {
        Ok(u) => u,
        Err(error) => {
            return Err(MetadataFetchError {
                error,
                retry_after_unix: default_retry,
            });
        }
    };
    let user_agent = format!("exactory/{}", opts.current_version);
    let client = match build_no_redirect_client(&user_agent, timeout) {
        Ok(c) => c,
        Err(error) => {
            return Err(MetadataFetchError {
                error,
                retry_after_unix: default_retry,
            });
        }
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/vnd.github+json"),
    );
    headers.insert(
        HeaderName::from_static(GITHUB_API_VERSION_HEADER),
        HeaderValue::from_static(GITHUB_API_VERSION_VALUE),
    );
    if state.etag_url.as_deref() == Some(url.as_str())
        && let Some(raw_etag) = state.etag.as_deref()
        && let Ok(val) = HeaderValue::from_str(raw_etag)
    {
        headers.insert(IF_NONE_MATCH, val);
    }

    let resp = match fetch_allowlisted_bytes(
        &client,
        Method::GET,
        &url,
        headers,
        opts.endpoints,
        MAX_METADATA_JSON_BYTES,
    )
    .await
    {
        Ok(r) => r,
        Err(error) => {
            return Err(MetadataFetchError {
                error,
                retry_after_unix: default_retry,
            });
        }
    };

    if resp.status == StatusCode::NOT_MODIFIED {
        state.last_checked_unix = Some(opts.now_unix);
        state.next_allowed_check_unix = Some(opts.now_unix.saturating_add(DEFAULT_CHECK_COOLDOWN_SECS));
        state.last_error = None;
        let retained = if state.etag_url.as_deref() == Some(url.as_str()) {
            state
                .latest_available_version
                .as_deref()
                .filter(|v| is_version_strictly_newer(v, opts.current_version))
                .map(str::to_string)
        } else {
            None
        };
        return Ok(retained);
    }

    if !resp.status.is_success() {
        let retry_secs = if matches!(
            resp.status,
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
        ) {
            parse_retry_after_secs(&resp.headers, opts.now_unix)
                .unwrap_or(DEFAULT_ERROR_COOLDOWN_SECS)
        } else {
            DEFAULT_ERROR_COOLDOWN_SECS
        };
        let error = CoreError::Http {
            status: resp.status.as_u16(),
            message: format!("failed querying release metadata ({})", format_safe_url(&url)),
            detail: String::new(),
            error_code: None,
            successor_id: None,
        };
        return Err(MetadataFetchError {
            error,
            retry_after_unix: opts.now_unix.saturating_add(retry_secs),
        });
    }

    let entries: Vec<GitHubReleaseEntry> = if current.pre.is_empty() {
        match serde_json::from_slice::<GitHubReleaseEntry>(&resp.bytes) {
            Ok(single) => vec![single],
            Err(e) => {
                return Err(MetadataFetchError {
                    error: CoreError::Json(format!("invalid release metadata JSON: {e}")),
                    retry_after_unix: default_retry,
                });
            }
        }
    } else {
        match serde_json::from_slice::<Vec<GitHubReleaseEntry>>(&resp.bytes) {
            Ok(list) => list,
            Err(e) => {
                return Err(MetadataFetchError {
                    error: CoreError::Json(format!("invalid releases list JSON: {e}")),
                    retry_after_unix: default_retry,
                });
            }
        }
    };

    let next_version = select_next_release_version(&current, &entries);
    state.etag = resp
        .headers
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= MAX_ETAG_LEN)
        .map(str::to_string);
    state.etag_url = state.etag.as_ref().map(|_| url.as_str().to_string());
    state.last_checked_unix = Some(opts.now_unix);
    state.next_allowed_check_unix = Some(opts.now_unix.saturating_add(DEFAULT_CHECK_COOLDOWN_SECS));
    state.latest_available_version = next_version.clone();
    state.last_error = None;
    Ok(next_version)
}

pub async fn check_target_update(
    opts: &UpdateRuntimeOptions<'_>,
    plan: &UpdateTargetPlan,
) -> CoreResult<Option<String>> {
    match &plan.source {
        ReleaseSource::ExactVersion(version) => {
            if !plan.skip_current_version_check && version == opts.current_version {
                Ok(None)
            } else {
                Ok(Some(version.clone()))
            }
        }
        ReleaseSource::Track => {
            let mut state = load_update_state(opts.state_dir);
            let result = query_track_latest(
                opts,
                &mut state,
                Duration::from_secs(DEFAULT_METADATA_TIMEOUT_SECS),
            )
            .await;
            match result {
                Ok(found) => {
                    if let Err(err) = save_update_state(opts.state_dir, &state) {
                        debug!(error = %err, "failed saving release metadata state");
                    }
                    Ok(found)
                }
                Err(meta_err) => {
                    state.last_error = Some(sanitize_error_for_state(&meta_err.error));
                    state.next_allowed_check_unix = Some(meta_err.retry_after_unix);
                    if let Err(err) = save_update_state(opts.state_dir, &state) {
                        debug!(error = %err, "failed saving release metadata failure");
                    }
                    Err(meta_err.error)
                }
            }
        }
    }
}

pub async fn install_release_version(
    opts: &UpdateRuntimeOptions<'_>,
    target_path: &Path,
    version: &str,
    checksum_timeout: Duration,
    archive_timeout: Duration,
) -> CoreResult<Vec<ShadowBinary>> {
    validate_release_version(version)?;
    let target_triple = resolve_current_target_triple()?;
    let archive_name = format!("exactory-{version}-{target_triple}.tar.gz");
    let sums_url = opts.endpoints.build_release_asset_url(version, "SHA256SUMS")?;
    let archive_url = opts
        .endpoints
        .build_release_asset_url(version, &archive_name)?;

    let user_agent = format!("exactory/{}", opts.current_version);
    let sums_client = build_no_redirect_client(&user_agent, checksum_timeout)?;
    let sums_resp = fetch_allowlisted_bytes(
        &sums_client,
        Method::GET,
        &sums_url,
        HeaderMap::new(),
        opts.endpoints,
        MAX_SHA256SUMS_BYTES,
    )
    .await?;
    if !sums_resp.status.is_success() {
        let message = if sums_resp.status == StatusCode::NOT_FOUND {
            format!("release exactory--v{version} or SHA256SUMS is not published on GitHub")
        } else {
            format!("failed downloading SHA256SUMS for exactory {version}")
        };
        return Err(CoreError::Http {
            status: sums_resp.status.as_u16(),
            message,
            detail: String::new(),
            error_code: None,
            successor_id: None,
        });
    }
    let sums_text = String::from_utf8(sums_resp.bytes).map_err(|_| {
        CoreError::Validation(format!("SHA256SUMS for exactory {version} is not UTF-8"))
    })?;
    let expected_sha = parse_sha256sums_entry(&sums_text, &archive_name)?;

    let archive_client = build_no_redirect_client(&user_agent, archive_timeout)?;
    let archive_resp = fetch_allowlisted_bytes(
        &archive_client,
        Method::GET,
        &archive_url,
        HeaderMap::new(),
        opts.endpoints,
        MAX_ARCHIVE_BYTES,
    )
    .await?;
    if !archive_resp.status.is_success() {
        return Err(CoreError::Http {
            status: archive_resp.status.as_u16(),
            message: format!("failed downloading {archive_name}"),
            detail: String::new(),
            error_code: None,
            successor_id: None,
        });
    }

    let binary_bytes = extract_verified_binary_from_targz(
        &archive_resp.bytes,
        &expected_sha,
        version,
        target_triple,
        MAX_EXTRACTED_BINARY_BYTES,
    )?;

    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
        && matches!(fs::symlink_metadata(parent), Err(err) if err.kind() == io::ErrorKind::NotFound)
    {
        fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
    }
    write_atomic_executable_bytes(target_path, &binary_bytes)?;

    let mut state = load_update_state(opts.state_dir);
    state.record_target_installed(target_path, version, opts.now_unix);
    state.last_error = None;
    if let Some(root) = opts.plugin_root
        && canonicalize_or_owned(target_path) == resolve_plugin_native_path(root)
    {
        state.clear_plugin_target_failure(root, version);
    }
    if let Err(err) = save_update_state(opts.state_dir, &state) {
        debug!(error = %err, "failed saving installed update record");
    }

    Ok(scan_shadow_binaries(
        target_path,
        opts.path_env,
        opts.plugin_root,
    ))
}

pub async fn run_background_update(
    opts: &UpdateRuntimeOptions<'_>,
    is_eligible: bool,
    ignore_cooldown: bool,
) -> CoreResult<BackgroundOutcome> {
    if !is_eligible || opts.effective_mode == UpdateMode::Off {
        return Ok(BackgroundOutcome::Skipped);
    }
    let Some(_lock) = try_acquire_update_lock(opts.state_dir)? else {
        return Ok(BackgroundOutcome::Skipped);
    };
    let mut state = load_update_state(opts.state_dir);
    if !ignore_cooldown
        && state
            .next_allowed_check_unix
            .is_some_and(|next_allowed| opts.now_unix < next_allowed)
    {
        return Ok(BackgroundOutcome::Skipped);
    }

    let found = match query_track_latest(
        opts,
        &mut state,
        Duration::from_secs(DEFAULT_METADATA_TIMEOUT_SECS),
    )
    .await
    {
        Ok(ver) => {
            if let Err(err) = save_update_state(opts.state_dir, &state) {
                debug!(error = %err, "failed saving update state after check");
            }
            ver
        }
        Err(meta_err) => {
            debug!(error = %meta_err.error, "background update check failed");
            state.last_error = Some(sanitize_error_for_state(&meta_err.error));
            state.next_allowed_check_unix = Some(meta_err.retry_after_unix);
            let _ = save_update_state(opts.state_dir, &state);
            return Ok(BackgroundOutcome::Skipped);
        }
    };

    let Some(candidate) = found else {
        return Ok(BackgroundOutcome::UpToDate);
    };

    match opts.effective_mode {
        UpdateMode::Ask => Ok(BackgroundOutcome::Available { version: candidate }),
        UpdateMode::Auto => {
            if state
                .find_target_record(opts.current_exe)
                .and_then(|r| r.last_installed_version.as_deref())
                == Some(candidate.as_str())
            {
                return Ok(BackgroundOutcome::Skipped);
            }
            match install_release_version(
                opts,
                opts.current_exe,
                &candidate,
                Duration::from_secs(PLUGIN_CHECKSUM_TIMEOUT_SECS),
                Duration::from_secs(PLUGIN_ARCHIVE_TIMEOUT_SECS),
            )
            .await
            {
                Ok(shadow_paths) => Ok(BackgroundOutcome::Installed {
                    version: candidate,
                    shadow_paths,
                }),
                Err(err) => {
                    debug!(error = %err, version = %candidate, "background update install failed");
                    let mut failed_state = load_update_state(opts.state_dir);
                    failed_state.last_error = Some(sanitize_error_for_state(&err));
                    failed_state.next_allowed_check_unix =
                        Some(opts.now_unix.saturating_add(DEFAULT_ERROR_COOLDOWN_SECS));
                    let _ = save_update_state(opts.state_dir, &failed_state);
                    Ok(BackgroundOutcome::Skipped)
                }
            }
        }
        UpdateMode::Off => Ok(BackgroundOutcome::Skipped),
    }
}

fn is_already_staged_for_current(
    state_dir: &Path,
    plan: &UpdateTargetPlan,
    current_exe: &Path,
    explicit_version: Option<&str>,
    target_version: &str,
) -> bool {
    if explicit_version.is_some() || plan.target_path != canonicalize_or_owned(current_exe) {
        return false;
    }
    load_update_state(state_dir)
        .find_target_record(&plan.target_path)
        .and_then(|r| r.last_installed_version.as_deref())
        == Some(target_version)
}

pub async fn execute_foreground_update<F>(
    opts: &UpdateRuntimeOptions<'_>,
    req: &ForegroundUpdateRequest<'_>,
    confirm_fn: F,
) -> CoreResult<UpdateReport>
where
    F: FnOnce(&str, &str, bool) -> CoreResult<bool>,
{
    let plan = resolve_update_plan(
        opts.current_exe,
        opts.plugin_root,
        req.plugin_bin,
        req.explicit_version,
    )?;
    let target_path_str = plan.target_path.display().to_string();
    let plugin_note = if plan.is_plugin_managed_default {
        " (plugin-managed binary follows plugin.json; pass --version to override)"
    } else {
        ""
    };
    let Some(target_version) = check_target_update(opts, &plan).await? else {
        let shadow_paths = scan_shadow_binaries(&plan.target_path, opts.path_env, opts.plugin_root);
        return Ok(UpdateReport {
            status: UpdateStatus::UpToDate,
            current_version: opts.current_version.to_string(),
            target_version: None,
            target_path: target_path_str,
            update_mode: opts.effective_mode,
            shadow_paths,
            message: format!("exactory v{} is up to date{plugin_note}", opts.current_version),
        });
    };

    if req.check_only {
        let shadow_paths = scan_shadow_binaries(&plan.target_path, opts.path_env, opts.plugin_root);
        return Ok(UpdateReport {
            status: UpdateStatus::Available,
            current_version: opts.current_version.to_string(),
            target_version: Some(target_version.clone()),
            target_path: target_path_str,
            update_mode: opts.effective_mode,
            shadow_paths,
            message: format!(
                "update available: v{} -> v{target_version}{plugin_note}",
                opts.current_version
            ),
        });
    }

    if is_already_staged_for_current(
        opts.state_dir,
        &plan,
        opts.current_exe,
        req.explicit_version,
        &target_version,
    ) {
        let shadow_paths = scan_shadow_binaries(&plan.target_path, opts.path_env, opts.plugin_root);
        return Ok(UpdateReport {
            status: UpdateStatus::Skipped,
            current_version: opts.current_version.to_string(),
            target_version: Some(target_version.clone()),
            target_path: target_path_str.clone(),
            update_mode: opts.effective_mode,
            shadow_paths,
            message: format!(
                "exactory v{target_version} is already installed at {target_path_str} (active on next run){plugin_note}"
            ),
        });
    }

    if opts.effective_mode == UpdateMode::Ask && !req.assume_yes {
        if !req.is_interactive {
            let shadow_paths =
                scan_shadow_binaries(&plan.target_path, opts.path_env, opts.plugin_root);
            return Ok(UpdateReport {
                status: UpdateStatus::Available,
                current_version: opts.current_version.to_string(),
                target_version: Some(target_version.clone()),
                target_path: target_path_str,
                update_mode: opts.effective_mode,
                shadow_paths,
                message: format!(
                    "update available: v{} -> v{target_version}; re-run with --yes to install{plugin_note}",
                    opts.current_version
                ),
            });
        }
        if !confirm_fn(opts.current_version, &target_version, req.plugin_bin)? {
            return Ok(UpdateReport {
                status: UpdateStatus::Declined,
                current_version: opts.current_version.to_string(),
                target_version: Some(target_version.clone()),
                target_path: target_path_str,
                update_mode: opts.effective_mode,
                shadow_paths: Vec::new(),
                message: format!("update to v{target_version} declined"),
            });
        }
    }

    let _lock = acquire_update_lock_with_wait(opts.state_dir, req.lock_wait, req.lock_poll).await?;
    if is_already_staged_for_current(
        opts.state_dir,
        &plan,
        opts.current_exe,
        req.explicit_version,
        &target_version,
    ) {
        let shadow_paths = scan_shadow_binaries(&plan.target_path, opts.path_env, opts.plugin_root);
        return Ok(UpdateReport {
            status: UpdateStatus::Skipped,
            current_version: opts.current_version.to_string(),
            target_version: Some(target_version.clone()),
            target_path: target_path_str.clone(),
            update_mode: opts.effective_mode,
            shadow_paths,
            message: format!(
                "exactory v{target_version} is already installed at {target_path_str} (active on next run){plugin_note}"
            ),
        });
    }

    let shadow_paths = install_release_version(
        opts,
        &plan.target_path,
        &target_version,
        req.checksum_timeout,
        req.archive_timeout,
    )
    .await?;
    let restart_suffix = if plan.target_path == canonicalize_or_owned(opts.current_exe) {
        " (active on next run)"
    } else {
        ""
    };
    Ok(UpdateReport {
        status: UpdateStatus::Installed,
        current_version: opts.current_version.to_string(),
        target_version: Some(target_version.clone()),
        target_path: target_path_str.clone(),
        update_mode: opts.effective_mode,
        shadow_paths,
        message: format!(
            "installed exactory v{target_version} to {target_path_str}{restart_suffix}{plugin_note}"
        ),
    })
}
