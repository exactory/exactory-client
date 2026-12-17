use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::Utc;
use reqwest::Method;
use reqwest::header::{
    ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::CLI_VERSION_STR;
use crate::assets::compute_constitution_sha256;
use crate::config::has_matching_origin;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_file_hashes, read_regular_file, write_atomic_bytes};
use crate::http_guard::{
    DEFAULT_ERROR_BODY_MAX_CHARS, build_no_redirect_client, send_same_origin_request,
    truncate_error_body,
};
use crate::lab::{RuntimeStamp, is_legacy_sqlite_workspace};
use crate::market::{MarketClient, check_public_write_override_guard};
use crate::secret::SecretString;
use crate::store::ResearchStore;
use crate::validation::{
    DEFAULT_JSON_MAX_DEPTH, build_api_path, encode_uri_component, parse_strict_json, validate_uuid,
};

const ZENODO_TIMEOUT_SECS: u64 = 180;
const COMPOUND_ARCHIVE_SUFFIXES: &[&str] = &[".tar.gz", ".tar.bz2", ".tar.xz"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZenodoEnvironment {
    #[default]
    Sandbox,
    Production,
}

impl ZenodoEnvironment {
    #[must_use]
    pub fn default_api_url(self) -> &'static str {
        match self {
            Self::Sandbox => "https://sandbox.zenodo.org/api",
            Self::Production => "https://zenodo.org/api",
        }
    }

    #[must_use]
    pub fn doi_prefix(self) -> &'static str {
        match self {
            Self::Sandbox => "10.5072/",
            Self::Production => "10.5281/",
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Production => "production",
        }
    }

    pub fn from_label(raw: &str) -> CoreResult<Self> {
        match raw {
            "sandbox" => Ok(Self::Sandbox),
            "production" => Ok(Self::Production),
            other => Err(CoreError::Validation(format!(
                "invalid Zenodo environment '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftState {
    pub version: u32,
    pub title: String,
    pub corpus: String,
    pub category: String,
    pub created: String,
    pub runtime: RuntimeStamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DepositState {
    pub environment: String,
    pub deposition_id: u64,
    pub draft_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concept_doi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProblemRef {
    pub problem_id: String,
    pub api_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProblemDepositJournal {
    pub operation_id: String,
    pub environment: String,
    pub base_url: String,
    pub path: String,
    pub settled: bool,
    pub attached: bool,
    pub math_problem: ProblemRef,
    pub deposition_id: u64,
    pub draft_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DepositOptions {
    pub workspace: PathBuf,
    pub environment: ZenodoEnvironment,
    pub zenodo_api_url_override: Option<String>,
    pub should_publish: bool,
    pub is_new_version: bool,
    pub is_publish_confirmed: bool,
    pub pdf_path: Option<PathBuf>,
    pub abstract_file: PathBuf,
    pub sources_path: Option<PathBuf>,
    pub creators: Vec<String>,
    pub math_problem_id: Option<String>,
    pub api_base_url: String,
}

#[derive(Debug, Clone)]
pub struct DepositOutcome {
    pub lines: Vec<String>,
    pub json: Value,
}

#[must_use]
pub fn is_inside_zenodo_api(base_api_url: &Url, target: &Url) -> bool {
    has_matching_origin(base_api_url, target)
        && (target.path() == "/api" || target.path().starts_with("/api/"))
}

pub fn init_draft_workspace(
    dir: &Path,
    title: &str,
    category: &str,
    corpus: &str,
) -> CoreResult<DraftState> {
    if title.trim().is_empty() {
        return Err(CoreError::Validation("title must not be empty".into()));
    }
    let _init_lock = crate::store::acquire_workspace_init_lock(dir)?;
    let draft_json_path = dir.join(".exactory").join("draft.json");
    if draft_json_path.exists() {
        return Err(CoreError::Validation(format!(
            "draft workspace already initialized at {}",
            draft_json_path.display()
        )));
    }

    for rel in [".exactory", "draft", "evidence", "research", "learnings"] {
        let sub = dir.join(rel);
        fs::create_dir_all(&sub).map_err(|e| CoreError::format_io(&sub, e))?;
    }

    let state = DraftState {
        version: 2,
        title: title.to_string(),
        corpus: corpus.to_string(),
        category: category.to_string(),
        created: Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        runtime: RuntimeStamp {
            kind: "exactory-rust".into(),
            version: CLI_VERSION_STR.into(),
            constitution_sha256: compute_constitution_sha256(),
        },
    };
    let _store = ResearchStore::open(dir, true)?;

    let lit_path = dir.join("research").join("literature.md");
    if !lit_path.exists() {
        write_atomic_bytes(&lit_path, b"# Literature Notes\n", true)?;
    }

    let mut rendered = serde_json::to_string_pretty(&state)
        .map_err(|e| CoreError::Json(format!("failed to serialize draft.json: {e}")))?;
    rendered.push('\n');
    write_atomic_bytes(&draft_json_path, rendered.as_bytes(), false)?;

    Ok(state)
}

#[must_use]
pub fn has_exactory_authorship_evidence(workspace: &Path, pdf_path: &Path) -> bool {
    let Ok(draft_canon) = fs::canonicalize(workspace.join("draft")) else {
        return false;
    };
    let Ok(pdf_canon) = fs::canonicalize(pdf_path) else {
        return false;
    };
    if !pdf_canon.starts_with(&draft_canon) {
        return false;
    }
    let auth_path = workspace.join(".exactory").join("authorship.json");
    let Ok(bytes) = read_regular_file(&auth_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    val.get("written_by_exactory").and_then(Value::as_bool) == Some(true)
}

#[must_use]
pub fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

#[must_use]
pub fn build_deposit_metadata(
    title: &str,
    abstract_text: &str,
    creators: &[String],
    has_authorship: bool,
    math_problem: Option<(&str, &str)>,
) -> Value {
    let mut paragraphs: Vec<String> = abstract_text
        .split("\n\n")
        .map(|block| block.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|block| !block.is_empty())
        .map(|block| format!("<p>{}</p>", escape_html_text(&block)))
        .collect();

    let primary_creator = creators.first().map_or("the author", String::as_str);
    let disclosure = if has_authorship {
        format!(
            "Disclosure: This preprint was written by exactory.ai and deposited by {primary_creator}."
        )
    } else {
        format!(
            "Disclosure: This preprint was prepared with AI assistance and deposited through exactory.ai by {primary_creator}."
        )
    };
    paragraphs.push(format!("<p>{}</p>", escape_html_text(&disclosure)));

    let creator_entries: Vec<Value> = creators
        .iter()
        .map(|name| json!({ "name": name }))
        .collect();
    let mut meta = json!({
        "upload_type": "publication",
        "publication_type": "preprint",
        "title": title,
        "creators": creator_entries,
        "description": paragraphs.join("\n"),
    });

    if let Some(obj) = meta.as_object_mut() {
        if has_authorship {
            obj.insert("keywords".into(), json!(["Written by exactory.ai"]));
        }
        if let Some((problem_id, api_url)) = math_problem {
            let trimmed_api = api_url.trim_end_matches('/');
            obj.insert(
                "related_identifiers".into(),
                json!([{
                    "identifier": format!("{trimmed_api}/math/{problem_id}"),
                    "relation": "references"
                }]),
            );
        }
    }
    meta
}

fn load_draft_title(workspace: &Path) -> CoreResult<String> {
    let path = workspace.join(".exactory").join("draft.json");
    if !path.exists() {
        return Err(CoreError::Usage(format!("missing {}", path.display())));
    }
    let bytes = read_regular_file(&path)?;
    let raw = String::from_utf8(bytes)
        .map_err(|e| CoreError::Usage(format!("draft.json is not valid UTF-8: {e}")))?;
    let val = parse_strict_json(&raw, DEFAULT_JSON_MAX_DEPTH)
        .map_err(|e| CoreError::Usage(format!("invalid draft.json: {e}")))?;
    val.get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| CoreError::Usage("draft.json must contain a non-empty 'title'".into()))
}

fn resolve_pdf_path(
    workspace: &Path,
    cwd: &Path,
    override_path: Option<&Path>,
) -> CoreResult<PathBuf> {
    if let Some(p) = override_path {
        let resolved =
            crate::store::reject_sealed_workspace_path_with_base(workspace, cwd, p, "draft PDF")?;
        if !resolved.is_file() {
            return Err(CoreError::Usage(format!(
                "PDF file not found: {}",
                p.display()
            )));
        }
        return Ok(resolved);
    }
    let draft_dir = workspace.join("draft");
    let entries = fs::read_dir(&draft_dir).map_err(|e| {
        CoreError::Usage(format!(
            "cannot read draft directory {}: {e}",
            draft_dir.display()
        ))
    })?;
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_pdf = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        if !is_pdf || !path.is_file() {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(best, _)| mtime > *best) {
            newest = Some((mtime, path));
        }
    }
    let chosen = newest
        .map(|(_, path)| path)
        .ok_or_else(|| CoreError::Usage("no PDF found under draft/; pass --pdf PATH".into()))?;
    crate::store::reject_sealed_workspace_path_with_base(workspace, cwd, &chosen, "draft PDF")
}

fn format_sources_upload_name(sources_path: &Path) -> String {
    let file_name = sources_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sources.zip");
    let lower = file_name.to_ascii_lowercase();
    for suffix in COMPOUND_ARCHIVE_SUFFIXES {
        if lower.ends_with(suffix) {
            return format!("supplementary-sources{suffix}");
        }
    }
    match sources_path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("supplementary-sources.{ext}"),
        _ => "supplementary-sources".into(),
    }
}

fn save_json_readonly<T: Serialize>(path: &Path, value: &T) -> CoreResult<()> {
    let mut rendered = serde_json::to_string_pretty(value)
        .map_err(|e| CoreError::Json(format!("failed to serialize {}: {e}", path.display())))?;
    rendered.push('\n');
    write_atomic_bytes(path, rendered.as_bytes(), false)
}

fn load_problem_journal(workspace: &Path) -> CoreResult<Option<ProblemDepositJournal>> {
    let path = workspace.join(".exactory").join("problem-deposit.json");
    if !path.exists() {
        return Ok(None);
    }
    let bytes = read_regular_file(&path)?;
    let raw = String::from_utf8(bytes).map_err(|e| {
        CoreError::Validation(format!("problem-deposit.json is invalid UTF-8: {e}"))
    })?;
    let val = parse_strict_json(&raw, DEFAULT_JSON_MAX_DEPTH)?;
    let journal: ProblemDepositJournal = serde_json::from_value(val)
        .map_err(|e| CoreError::Validation(format!("invalid problem-deposit.json: {e}")))?;
    let env = ZenodoEnvironment::from_label(&journal.environment)?;
    if journal.operation_id.trim().is_empty()
        || journal.math_problem.problem_id.trim().is_empty()
        || journal.math_problem.api_url.trim().is_empty()
    {
        return Err(CoreError::Validation(
            "problem-deposit.json has empty required identifier".into(),
        ));
    }
    if journal.attached && (!journal.settled || journal.doi.is_none()) {
        return Err(CoreError::Validation(
            "problem-deposit.json marks attached=true without settled=true and doi".into(),
        ));
    }
    if let Some(doi) = &journal.doi
        && !doi.starts_with(env.doi_prefix())
    {
        return Err(CoreError::Validation(format!(
            "problem-deposit.json DOI '{doi}' does not match prefix {}",
            env.doi_prefix()
        )));
    }
    Ok(Some(journal))
}

struct ZenodoSession<'a> {
    client: &'a reqwest::Client,
    workspace: &'a Path,
    base_api_url: &'a Url,
    token: &'a SecretString,
}

impl<'a> ZenodoSession<'a> {
    async fn send_request(
        &self,
        target_url: &Url,
        method: Method,
        content_type: Option<&str>,
        accept: Option<&str>,
        body: Option<Vec<u8>>,
    ) -> CoreResult<(u16, Value)> {
        if !is_inside_zenodo_api(self.base_api_url, target_url) {
            return Err(CoreError::RefusedRedirect(format!(
                "refused sending Zenodo token outside approved /api origin: {}",
                target_url.path()
            )));
        }
        if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
            let action = format!("{method} {}", target_url.path());
            check_public_write_override_guard(self.workspace, Some("publication"), &action)?;
        }

        let mut headers = HeaderMap::new();
        let auth_val = HeaderValue::from_str(&format!("Bearer {}", self.token.expose_secret()))
            .map_err(|_| {
                CoreError::Usage("Zenodo token contains invalid HTTP header bytes".into())
            })?;
        headers.insert(AUTHORIZATION, auth_val);
        if let Some(ct) = content_type {
            let hv = HeaderValue::from_str(ct)
                .map_err(|e| CoreError::Validation(format!("invalid content type: {e}")))?;
            headers.insert(CONTENT_TYPE, hv);
        }
        if let Some(ac) = accept {
            let hv = HeaderValue::from_str(ac)
                .map_err(|e| CoreError::Validation(format!("invalid accept header: {e}")))?;
            headers.insert(ACCEPT, hv);
        }
        if let Some(bytes) = &body {
            let len_hv = HeaderValue::from_str(&bytes.len().to_string())
                .map_err(|e| CoreError::Validation(format!("invalid content length: {e}")))?;
            headers.insert(CONTENT_LENGTH, len_hv);
        }

        let resp = send_same_origin_request(self.client, method, target_url, headers, body).await?;
        let status = resp.status();
        let raw = resp
            .text()
            .await
            .map_err(|e| CoreError::Network(format!("failed reading Zenodo response: {e}")))?;
        if !status.is_success() {
            return Err(CoreError::Http {
                status: status.as_u16(),
                message: status
                    .canonical_reason()
                    .unwrap_or("Zenodo API request failed")
                    .to_string(),
                detail: truncate_error_body(&raw, DEFAULT_ERROR_BODY_MAX_CHARS),
                error_code: None,
                successor_id: None,
                retry_after_seconds: None,
            });
        }
        let parsed = if raw.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&raw)
                .map_err(|e| CoreError::Json(format!("invalid Zenodo JSON response: {e}")))?
        };
        Ok((status.as_u16(), parsed))
    }

    async fn upload_verified_file(
        &self,
        bucket_url: &str,
        cwd: &Path,
        source_path: &Path,
        upload_name: &str,
        label: &str,
    ) -> CoreResult<()> {
        let resolved_source = crate::store::reject_sealed_workspace_path_with_base(
            self.workspace,
            cwd,
            source_path,
            label,
        )?;
        let first_hashes = compute_file_hashes(&resolved_source)?;
        let (_rechecked, bytes) = crate::store::read_non_sealed_regular_file(
            self.workspace,
            cwd,
            &resolved_source,
            label,
        )?;
        let second_hashes = compute_file_hashes(&resolved_source)?;
        if first_hashes != second_hashes || bytes.len() as u64 != first_hashes.size_bytes {
            return Err(CoreError::Validation(format!(
                "file changed while snapshotting upload: {}",
                source_path.display()
            )));
        }
        let target = Url::parse(&format!(
            "{}/{}",
            bucket_url.trim_end_matches('/'),
            encode_uri_component(upload_name)
        ))
        .map_err(|e| CoreError::Validation(format!("invalid Zenodo bucket URL: {e}")))?;

        let (_, resp) = self
            .send_request(
                &target,
                Method::PUT,
                Some("application/octet-stream"),
                None,
                Some(bytes),
            )
            .await?;

        if let Some(remote_checksum) = resp.get("checksum").and_then(Value::as_str) {
            let remote_md5 = remote_checksum
                .strip_prefix("md5:")
                .unwrap_or(remote_checksum);
            if !remote_md5.eq_ignore_ascii_case(&first_hashes.md5_hex) {
                return Err(CoreError::Validation(format!(
                    "Zenodo MD5 mismatch for '{upload_name}': expected {}, got {remote_md5}",
                    first_hashes.md5_hex
                )));
            }
        }
        Ok(())
    }
}

fn validate_deposition_answer(
    answer: &Value,
    expected_id: u64,
    require_published: bool,
) -> CoreResult<()> {
    let actual_id = answer
        .get("id")
        .and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(str::to_string))
        })
        .ok_or_else(|| CoreError::Validation("Zenodo response missing deposition id".into()))?;
    if actual_id != expected_id.to_string() {
        return Err(CoreError::Validation(format!(
            "Zenodo response id '{actual_id}' does not match expected '{expected_id}'"
        )));
    }
    if require_published {
        let is_submitted = answer.get("submitted").and_then(Value::as_bool) == Some(true);
        let has_doi = answer
            .get("doi")
            .and_then(Value::as_str)
            .is_some_and(|d| !d.trim().is_empty());
        if !is_submitted || !has_doi {
            return Err(CoreError::Validation(
                "Zenodo publish response did not confirm submitted=true and non-empty doi".into(),
            ));
        }
    }
    Ok(())
}

fn require_journal_origin_match(
    journal: &ProblemDepositJournal,
    current_api_url: &str,
) -> CoreResult<()> {
    if journal.environment == "production"
        && journal.math_problem.api_url.trim_end_matches('/')
            != current_api_url.trim_end_matches('/')
    {
        return Err(CoreError::Validation(format!(
            "problem-deposit.json api_url '{}' does not match current EXACTORY_API_URL '{}'",
            journal.math_problem.api_url, current_api_url
        )));
    }
    Ok(())
}

pub async fn deposit_draft(
    options: &DepositOptions,
    zenodo_token: &SecretString,
    market_client: Option<&MarketClient>,
) -> CoreResult<DepositOutcome> {
    if is_legacy_sqlite_workspace(&options.workspace) {
        return Err(CoreError::Validation(
            "this workspace uses a v1 Python research.sqlite3 store; finish managed deposits with exactory-client exactory--v0.94.2"
                .into(),
        ));
    }

    if options.environment == ZenodoEnvironment::Production
        && options.should_publish
        && !options.is_publish_confirmed
    {
        return Err(CoreError::Validation(
            "production publish requires --confirm-publish".into(),
        ));
    }

    if options.creators.is_empty() {
        return Err(CoreError::Usage(
            "at least one --creator is required".into(),
        ));
    }

    let validated_problem_id = match &options.math_problem_id {
        Some(id) => Some(validate_uuid("--math-problem", id)?),
        None => None,
    };

    // Handle any pending problem-deposit journal before starting a new deposition.
    if let Some(mut journal) = load_problem_journal(&options.workspace)? {
        if journal.settled && !journal.attached && journal.environment == "production" {
            require_journal_origin_match(&journal, &options.api_base_url)?;
            if options.should_publish {
                let Some(ref pid) = validated_problem_id else {
                    return Err(CoreError::Validation(
                        "unattached production problem deposit exists; run `exactory draft attach-problem` first"
                            .into(),
                    ));
                };
                if !pid.eq_ignore_ascii_case(&journal.math_problem.problem_id) {
                    return Err(CoreError::Validation(format!(
                        "pending production deposit is for problem {}, refusing publish for {pid}",
                        journal.math_problem.problem_id
                    )));
                }
                let mc = market_client.ok_or_else(|| {
                    CoreError::AuthMissing(
                        "market client required to attach pending problem deposit".into(),
                    )
                })?;
                let doi = journal
                    .doi
                    .clone()
                    .ok_or_else(|| CoreError::Validation("settled journal missing doi".into()))?;
                mc.post_problem_link(
                    &journal.math_problem.problem_id,
                    "papers",
                    &json!({ "identifier": doi }),
                )
                .await?;
                journal.attached = true;
                save_json_readonly(
                    &options.workspace.join(".exactory/problem-deposit.json"),
                    &journal,
                )?;
                let out_val =
                    serde_json::to_value(&journal).map_err(|e| CoreError::Json(e.to_string()))?;
                return Ok(DepositOutcome {
                    lines: Vec::new(),
                    json: out_val,
                });
            }
        } else if !journal.settled {
            return Err(CoreError::Validation(
                "an unsettled .exactory/problem-deposit.json exists; run `exactory draft attach-problem` first"
                    .into(),
            ));
        }
    }

    let title = load_draft_title(&options.workspace)?;
    let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
    let pdf_path = resolve_pdf_path(&options.workspace, &cwd, options.pdf_path.as_deref())?;
    // Validate PDF and optional sources archive against the sealed-artifact policy and regular-file
    // checks BEFORE making any external API or Zenodo mutation calls (P1-7).
    let _ = crate::store::read_non_sealed_regular_file(
        &options.workspace,
        &cwd,
        &pdf_path,
        "draft PDF",
    )?;
    let validated_sources_path = if let Some(ref sp) = options.sources_path {
        let (resolved_sp, _bytes) = crate::store::read_non_sealed_regular_file(
            &options.workspace,
            &cwd,
            sp,
            "draft sources archive",
        )?;
        Some(resolved_sp)
    } else {
        None
    };
    let (_resolved_abs, abs_bytes) = crate::store::read_non_sealed_regular_file(
        &options.workspace,
        &cwd,
        &options.abstract_file,
        "draft abstract",
    )
    .map_err(|e| match e {
        CoreError::Validation(msg) if msg.starts_with("artifact_sealed:") => {
            CoreError::Validation(msg)
        }
        other => CoreError::Usage(format!("cannot read abstract file: {other}")),
    })?;
    let abstract_raw = String::from_utf8(abs_bytes)
        .map_err(|e| CoreError::Usage(format!("abstract file is not valid UTF-8: {e}")))?;
    let abstract_text = abstract_raw.trim();
    if abstract_text.is_empty() {
        return Err(CoreError::Usage("abstract file must not be empty".into()));
    }

    if let Some(ref pid) = validated_problem_id {
        let mc = market_client.ok_or_else(|| {
            CoreError::AuthMissing("EXACTORY_API_KEY is required when using --math-problem".into())
        })?;
        let prob_path = build_api_path(&["math-problems", pid])?;
        let resp = mc
            .send_request(Method::GET, &prob_path, &[], None, true)
            .await?;
        let is_removed = resp.body.get("removed").and_then(Value::as_bool);
        if is_removed != Some(false) {
            return Err(CoreError::Validation(format!(
                "math problem {pid} is removed or did not confirm removed=false"
            )));
        }
    }

    let base_api_str = options
        .zenodo_api_url_override
        .as_deref()
        .unwrap_or_else(|| options.environment.default_api_url())
        .trim_end_matches('/');
    let base_api_url = Url::parse(base_api_str)
        .map_err(|e| CoreError::Usage(format!("invalid Zenodo API URL: {e}")))?;

    let ua = format!("exactory-draft/{CLI_VERSION_STR}");
    let client = build_no_redirect_client(&ua, Duration::from_secs(ZENODO_TIMEOUT_SECS))?;
    let zenodo = ZenodoSession {
        client: &client,
        workspace: &options.workspace,
        base_api_url: &base_api_url,
        token: zenodo_token,
    };
    let mut lines = Vec::new();

    let created = if options.is_new_version {
        let deposit_path = options.workspace.join(".exactory/deposit.json");
        let prior_bytes = read_regular_file(&deposit_path).map_err(|e| {
            CoreError::Validation(format!(
                "--new-version requires .exactory/deposit.json: {e}"
            ))
        })?;
        let prior: DepositState = serde_json::from_slice(&prior_bytes)
            .map_err(|e| CoreError::Validation(format!("invalid .exactory/deposit.json: {e}")))?;
        if prior.environment != options.environment.as_str() {
            return Err(CoreError::Validation(format!(
                "prior deposit environment '{}' does not match '{}'",
                prior.environment,
                options.environment.as_str()
            )));
        }
        let nv_url = Url::parse(&format!(
            "{base_api_str}/deposit/depositions/{}/actions/newversion",
            prior.deposition_id
        ))
        .map_err(|e| CoreError::Validation(e.to_string()))?;
        let (_, nv_body) = zenodo
            .send_request(&nv_url, Method::POST, Some("application/json"), None, None)
            .await?;
        let latest_draft = nv_body
            .get("links")
            .and_then(|l| l.get("latest_draft"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation("newversion response missing links.latest_draft".into())
            })?;
        let draft_url = Url::parse(latest_draft)
            .map_err(|e| CoreError::Validation(format!("invalid latest_draft URL: {e}")))?;
        let (_, draft_body) = zenodo
            .send_request(&draft_url, Method::GET, None, None, None)
            .await?;
        draft_body
    } else {
        let create_url = Url::parse(&format!("{base_api_str}/deposit/depositions"))
            .map_err(|e| CoreError::Validation(e.to_string()))?;
        let (_, body) = zenodo
            .send_request(
                &create_url,
                Method::POST,
                Some("application/json"),
                None,
                Some(b"{}".to_vec()),
            )
            .await?;
        body
    };

    let deposition_id = created
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| CoreError::Validation("Zenodo create response missing integer id".into()))?;
    let bucket_url = created
        .get("links")
        .and_then(|l| l.get("bucket"))
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Validation("Zenodo create response missing links.bucket".into()))?
        .to_string();
    let draft_html_url = created
        .get("links")
        .and_then(|l| l.get("html"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    lines.push(format!(
        "Deposition {deposition_id} is open on Zenodo: {draft_html_url}"
    ));

    zenodo
        .upload_verified_file(&bucket_url, &cwd, &pdf_path, "paper.pdf", "draft PDF")
        .await?;

    if let Some(ref sources_path) = validated_sources_path {
        let upload_name = format_sources_upload_name(sources_path);
        zenodo
            .upload_verified_file(
                &bucket_url,
                &cwd,
                sources_path,
                &upload_name,
                "draft sources archive",
            )
            .await?;
    }

    let has_authorship = has_exactory_authorship_evidence(&options.workspace, &pdf_path);
    let metadata = build_deposit_metadata(
        &title,
        abstract_text,
        &options.creators,
        has_authorship,
        validated_problem_id
            .as_deref()
            .map(|pid| (pid, options.api_base_url.as_str())),
    );
    let meta_url = Url::parse(&format!(
        "{base_api_str}/deposit/depositions/{deposition_id}"
    ))
    .map_err(|e| CoreError::Validation(e.to_string()))?;
    let meta_payload = serde_json::to_vec(&json!({ "metadata": metadata }))
        .map_err(|e| CoreError::Json(e.to_string()))?;
    let (_, meta_resp) = zenodo
        .send_request(
            &meta_url,
            Method::PUT,
            Some("application/json"),
            None,
            Some(meta_payload),
        )
        .await?;
    validate_deposition_answer(&meta_resp, deposition_id, false)?;

    let rdm_url = Url::parse(&format!("{base_api_str}/records/{deposition_id}/draft"))
        .map_err(|e| CoreError::Validation(e.to_string()))?;
    if let Ok((_, mut rdm_doc)) = zenodo
        .send_request(
            &rdm_url,
            Method::GET,
            None,
            Some("application/vnd.inveniordm.v1+json"),
            None,
        )
        .await
        && let Some(obj) = rdm_doc.as_object_mut()
    {
        let files_entry = obj.entry("files").or_insert_with(|| json!({}));
        if let Some(files_obj) = files_entry.as_object_mut() {
            files_obj.insert("default_preview".into(), Value::String("paper.pdf".into()));
        }
        let rdm_payload =
            serde_json::to_vec(&rdm_doc).map_err(|e| CoreError::Json(e.to_string()))?;
        let _ = zenodo
            .send_request(
                &rdm_url,
                Method::PUT,
                Some("application/json"),
                None,
                Some(rdm_payload),
            )
            .await?;
    }

    let mut state = DepositState {
        environment: options.environment.as_str().into(),
        deposition_id,
        draft_url: draft_html_url.clone(),
        doi: None,
        concept_doi: None,
        record_url: None,
    };
    save_json_readonly(&options.workspace.join(".exactory/deposit.json"), &state)?;

    let mut journal_opt = validated_problem_id
        .as_ref()
        .map(|pid| ProblemDepositJournal {
            operation_id: format!("direct-{deposition_id}-{}", Utc::now().timestamp()),
            environment: options.environment.as_str().into(),
            base_url: base_api_str.to_string(),
            path: "direct".into(),
            settled: !options.should_publish,
            attached: false,
            math_problem: ProblemRef {
                problem_id: pid.clone(),
                api_url: options.api_base_url.trim_end_matches('/').to_string(),
            },
            deposition_id,
            draft_url: draft_html_url.clone(),
            doi: None,
        });
    if let Some(ref journal) = journal_opt {
        save_json_readonly(
            &options.workspace.join(".exactory/problem-deposit.json"),
            journal,
        )?;
    }

    if options.should_publish {
        let publish_url = Url::parse(&format!(
            "{base_api_str}/deposit/depositions/{deposition_id}/actions/publish"
        ))
        .map_err(|e| CoreError::Validation(e.to_string()))?;
        let (_, pub_resp) = zenodo
            .send_request(
                &publish_url,
                Method::POST,
                Some("application/json"),
                None,
                None,
            )
            .await?;
        validate_deposition_answer(&pub_resp, deposition_id, true)?;

        let doi = pub_resp
            .get("doi")
            .and_then(Value::as_str)
            .map(str::to_string);
        state.doi.clone_from(&doi);
        state.concept_doi = pub_resp
            .get("conceptdoi")
            .and_then(Value::as_str)
            .map(str::to_string);
        state.record_url = pub_resp
            .get("links")
            .and_then(|l| l.get("record_html").or_else(|| l.get("html")))
            .and_then(Value::as_str)
            .map(str::to_string);
        save_json_readonly(&options.workspace.join(".exactory/deposit.json"), &state)?;

        let rec_display = state.record_url.as_deref().unwrap_or(&state.draft_url);
        lines.push(format!(
            "The record is published: {} ({rec_display})",
            state.doi.as_deref().unwrap_or("")
        ));

        if let Some(ref mut journal) = journal_opt {
            journal.settled = true;
            journal.doi.clone_from(&doi);
            save_json_readonly(
                &options.workspace.join(".exactory/problem-deposit.json"),
                journal,
            )?;

            if options.environment == ZenodoEnvironment::Production
                && let (Some(doi_str), Some(mc)) = (doi.as_deref(), market_client)
            {
                mc.post_problem_link(
                    &journal.math_problem.problem_id,
                    "papers",
                    &json!({ "identifier": doi_str }),
                )
                .await?;
                journal.attached = true;
                save_json_readonly(
                    &options.workspace.join(".exactory/problem-deposit.json"),
                    journal,
                )?;
            }
        }
    } else {
        lines.push(format!(
            "The draft deposit is created. Review it at: {draft_html_url}"
        ));
    }

    let state_json = serde_json::to_value(&state).map_err(|e| CoreError::Json(e.to_string()))?;
    Ok(DepositOutcome {
        lines,
        json: state_json,
    })
}

pub async fn attach_problem_deposit(
    workspace: &Path,
    api_base_url: &str,
    zenodo_token: Option<&SecretString>,
    market_client: &MarketClient,
) -> CoreResult<Option<Value>> {
    let Some(mut journal) = load_problem_journal(workspace)? else {
        return Ok(None);
    };

    if journal.settled && journal.attached {
        return Ok(None);
    }

    require_journal_origin_match(&journal, api_base_url)?;
    let mut did_settle = false;

    if !journal.settled {
        let token = zenodo_token.ok_or_else(|| {
            CoreError::Usage(
                "Zenodo token is required to settle an unsettled deposit journal".into(),
            )
        })?;
        let base_api_url = Url::parse(journal.base_url.trim_end_matches('/'))
            .map_err(|e| CoreError::Validation(format!("invalid journal base_url: {e}")))?;
        let get_url = Url::parse(&format!(
            "{}/deposit/depositions/{}",
            journal.base_url.trim_end_matches('/'),
            journal.deposition_id
        ))
        .map_err(|e| CoreError::Validation(e.to_string()))?;
        let ua = format!("exactory-draft/{CLI_VERSION_STR}");
        let client = build_no_redirect_client(&ua, Duration::from_secs(ZENODO_TIMEOUT_SECS))?;
        let zenodo = ZenodoSession {
            client: &client,
            workspace,
            base_api_url: &base_api_url,
            token,
        };
        let (_, resp) = zenodo
            .send_request(&get_url, Method::GET, None, None, None)
            .await?;
        validate_deposition_answer(&resp, journal.deposition_id, false)?;
        if resp.get("submitted").and_then(Value::as_bool) == Some(true) {
            journal.doi = resp.get("doi").and_then(Value::as_str).map(str::to_string);
        }
        journal.settled = true;
        did_settle = true;
        save_json_readonly(&workspace.join(".exactory/problem-deposit.json"), &journal)?;
    }

    if journal.environment == "production"
        && !journal.attached
        && let Some(doi) = journal.doi.clone()
    {
        market_client
            .post_problem_link(
                &journal.math_problem.problem_id,
                "papers",
                &json!({ "identifier": doi }),
            )
            .await?;
        journal.attached = true;
        save_json_readonly(&workspace.join(".exactory/problem-deposit.json"), &journal)?;
    }

    if did_settle {
        Ok(Some(
            serde_json::to_value(&journal).map_err(|e| CoreError::Json(e.to_string()))?,
        ))
    } else {
        Ok(None)
    }
}
