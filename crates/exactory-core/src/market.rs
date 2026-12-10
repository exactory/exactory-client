use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Client;
pub use reqwest::Method;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use serde_json::Value;
use tracing::debug;
use url::Url;

use crate::CLI_VERSION_STR;
use crate::config::ApiBaseUrl;
use crate::error::{CoreError, CoreResult};
use crate::http_guard::{
    DEFAULT_ERROR_BODY_MAX_CHARS, build_no_redirect_client, send_same_origin_request,
    truncate_error_body,
};
use crate::secret::SecretString;
use crate::validation::{build_api_path, encode_uri_component};

const MARKET_TIMEOUT_SECS: u64 = 30;
const MAX_PUBLIC_MATH_PAGE_BYTES: usize = 16 * 1024 * 1024;
pub const AUTH_EMAIL_CODES_PATH: &str = "/api/v1/email-codes";
pub const AUTH_EMAIL_CODE_KEYS_PATH: &str = "/api/v1/api-keys";
pub const AUTH_PASSWORD_SIGNUP_PATH: &str = "/api/v1/auth/signup";
pub const AUTH_PASSWORD_KEYS_PATH: &str = "/api/v1/auth/api-keys";

#[must_use]
pub fn build_default_key_label() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or_else(|| "local".into());
    format!("exactory-cli on {host}")
}

pub fn extract_issued_api_key(body: &Value) -> CoreResult<SecretString> {
    let raw_key = body
        .get("apiKey")
        .or_else(|| body.get("api_key"))
        .or_else(|| body.get("key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Validation("login response did not include an API key".into()))?;
    Ok(SecretString::new(raw_key))
}

const AUTH_MISSING_ERR_MSG: &str = "EXACTORY_API_KEY is not set and no credentials file was found. Run `exactory login --email <your email>` or set EXACTORY_API_KEY.";

#[derive(Debug, Clone)]
pub struct MarketResponse {
    pub status: u16,
    pub body: Value,
}

pub struct MarketClient {
    base_url: ApiBaseUrl,
    api_key: Option<SecretString>,
    client: Client,
    cwd: PathBuf,
}

impl fmt::Debug for MarketClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MarketClient")
            .field("base_url", &self.base_url.as_str())
            .field("has_api_key", &self.api_key.is_some())
            .field("cwd", &self.cwd)
            .finish()
    }
}

impl MarketClient {
    pub fn build(
        base_url: ApiBaseUrl,
        api_key: Option<SecretString>,
        cwd: PathBuf,
    ) -> CoreResult<Self> {
        let user_agent = format!("exactory-client/{CLI_VERSION_STR}");
        let client =
            build_no_redirect_client(&user_agent, Duration::from_secs(MARKET_TIMEOUT_SECS))?;
        Ok(Self {
            base_url,
            api_key,
            client,
            cwd,
        })
    }

    #[must_use]
    pub fn base_url(&self) -> &ApiBaseUrl {
        &self.base_url
    }

    pub async fn send_request(
        &self,
        method: Method,
        api_path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        requires_auth: bool,
    ) -> CoreResult<MarketResponse> {
        let is_read = method == Method::GET || method == Method::HEAD;
        let is_login_endpoint = matches!(
            api_path,
            AUTH_EMAIL_CODES_PATH
                | AUTH_EMAIL_CODE_KEYS_PATH
                | AUTH_PASSWORD_SIGNUP_PATH
                | AUTH_PASSWORD_KEYS_PATH
        );
        let is_preflight_endpoint =
            method == Method::POST && api_path == "/api/v1/math-problems/preflight";
        if !is_read && !is_login_endpoint && !is_preflight_endpoint {
            let gate_name = resolve_public_write_gate(&method, api_path);
            let public_action = format!("{method} {api_path}");
            check_public_write_override_guard(&self.cwd, gate_name, &public_action)?;
        }

        let mut url =
            Url::parse(&format!("{}{}", self.base_url.as_str(), api_path)).map_err(|e| {
                CoreError::Validation(format!("invalid API URL path '{api_path}': {e}"))
            })?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if requires_auth {
            let key = self
                .api_key
                .as_ref()
                .filter(|k| !k.is_empty())
                .ok_or_else(|| CoreError::AuthMissing(AUTH_MISSING_ERR_MSG.into()))?;
            let auth_header = HeaderValue::from_str(&format!("Bearer {}", key.expose_secret()))
                .map_err(|_| {
                    CoreError::Usage("EXACTORY_API_KEY contains invalid HTTP header bytes".into())
                })?;
            headers.insert(AUTHORIZATION, auth_header);
        }

        let body_bytes = match body {
            Some(val) => Some(
                serde_json::to_vec(val)
                    .map_err(|e| CoreError::Json(format!("failed to encode request body: {e}")))?,
            ),
            None => None,
        };

        debug!(method = %method, path = %api_path, auth = requires_auth, "sending market request");
        let response =
            send_same_origin_request(&self.client, method, &url, headers, body_bytes).await?;
        let status = response.status();
        let response_headers = if status.is_success() {
            HeaderMap::new()
        } else {
            response.headers().clone()
        };
        let raw_text = response
            .text()
            .await
            .map_err(|e| CoreError::Network(format!("failed to read response body: {e}")))?;

        if !status.is_success() {
            let parsed_err = serde_json::from_str::<Value>(&raw_text).ok();
            let retry_after_seconds =
                parse_retry_after_seconds(&response_headers, parsed_err.as_ref());
            let error_code = parsed_err
                .as_ref()
                .and_then(|v| v.get("error"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let successor_id = parsed_err
                .as_ref()
                .and_then(|v| v.get("successorId"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let message = parsed_err
                .as_ref()
                .and_then(|v| v.get("message").or_else(|| v.get("error")))
                .and_then(Value::as_str)
                .map_or_else(
                    || {
                        status
                            .canonical_reason()
                            .unwrap_or("request failed")
                            .to_string()
                    },
                    str::to_string,
                );
            let detail = truncate_error_body(&raw_text, DEFAULT_ERROR_BODY_MAX_CHARS);
            return Err(CoreError::Http {
                status: status.as_u16(),
                message,
                detail,
                error_code,
                successor_id,
                retry_after_seconds,
            });
        }

        let parsed = if raw_text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str::<Value>(&raw_text)
                .map_err(|e| CoreError::Json(format!("invalid JSON response body: {e}")))?
        };

        Ok(MarketResponse {
            status: status.as_u16(),
            body: parsed,
        })
    }

    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub async fn post_math_preflight(&self, payload: &Value) -> CoreResult<MarketResponse> {
        self.send_request(
            Method::POST,
            "/api/v1/math-problems/preflight",
            &[],
            Some(payload),
            true,
        )
        .await
    }

    /// Fetch the public math problem SSR page without attaching account credentials.
    pub async fn fetch_public_math_page(&self, problem_id: &str) -> CoreResult<(u16, String)> {
        if problem_id.trim().is_empty() || matches!(problem_id, "." | "..") {
            return Err(CoreError::Validation(
                "The public ID must be a nonempty routable identifier.".into(),
            ));
        }
        let encoded = encode_uri_component(problem_id);
        let url = Url::parse(&format!("{}/math/{encoded}", self.base_url.as_str()))
            .map_err(|e| CoreError::Validation(format!("invalid public math page URL: {e}")))?;
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("text/html"));
        let response =
            send_same_origin_request(&self.client, Method::GET, &url, headers, None).await?;
        let status = response.status().as_u16();
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| CoreError::Network(format!("failed to read public math page: {e}")))?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_PUBLIC_MATH_PAGE_BYTES {
                return Err(CoreError::Validation(format!(
                    "public math page exceeded maximum size of {MAX_PUBLIC_MATH_PAGE_BYTES} bytes"
                )));
            }
            bytes.extend_from_slice(&chunk);
        }
        let html = String::from_utf8(bytes).map_err(|e| {
            CoreError::Validation(format!("public math page is invalid UTF-8: {e}"))
        })?;
        Ok((status, html))
    }

    pub async fn post_math_problem(&self, payload: &Value) -> CoreResult<(MarketResponse, bool)> {
        let response = self
            .send_request(
                Method::POST,
                "/api/v1/math-problems",
                &[],
                Some(payload),
                true,
            )
            .await?;
        let is_echo_ok = match payload.get("changesIfResolved") {
            Some(sent) => response.body.get("changesIfResolved") == Some(sent),
            None => true,
        };
        Ok((response, is_echo_ok))
    }

    pub async fn post_problem_link(
        &self,
        problem_id: &str,
        subresource: &str,
        payload: &Value,
    ) -> CoreResult<MarketResponse> {
        let api_path = build_api_path(&["math-problems", problem_id, subresource])?;
        match self
            .send_request(Method::POST, &api_path, &[], Some(payload), true)
            .await
        {
            Ok(resp) => Ok(resp),
            Err(CoreError::Http {
                status: 409,
                detail,
                message,
                ..
            }) => Err(CoreError::RemovedProblemLink(format!(
                "{message}: {detail}"
            ))),
            Err(other) => Err(other),
        }
    }
}

fn parse_retry_after_seconds(headers: &HeaderMap, parsed_err: Option<&Value>) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .or_else(|| {
            parsed_err
                .and_then(|value| {
                    value
                        .get("retryAfterSeconds")
                        .or_else(|| value.get("retry_after_seconds"))
                })
                .and_then(Value::as_u64)
        })
}

fn resolve_public_write_gate(method: &Method, api_path: &str) -> Option<&'static str> {
    if *method != Method::POST {
        return None;
    }
    if api_path == "/api/v1/verifications" {
        return Some("submitted");
    }
    if api_path == "/api/v1/math-problems" {
        return Some("post");
    }
    if api_path.starts_with("/api/v1/verifications/") && api_path.ends_with("/verdicts") {
        return Some("verification");
    }
    None
}

pub fn check_public_write_override_guard(
    cwd: &Path,
    gate_name: Option<&str>,
    public_action: &str,
) -> CoreResult<()> {
    for ancestor in cwd.ancestors() {
        let meta_dir = ancestor.join(".exactory");
        let auto_dir = meta_dir.join("automatic-passes");
        if auto_dir.is_dir()
            && let Ok(entries) = fs::read_dir(&auto_dir)
        {
            let has_pass = entries.flatten().any(|entry| {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                !name_str.starts_with('.') && name_str.ends_with(".json")
            });
            if has_pass {
                let gate_label = gate_name.unwrap_or("public_write");
                return Err(CoreError::GateDenied(format!(
                    "blocked {public_action} (gate: {gate_label}): unresolved automatic-pass marker exists under {}",
                    auto_dir.display()
                )));
            }
        }

        let unrecorded_path = meta_dir.join("unrecorded-overrides.jsonl");
        if unrecorded_path.is_file()
            && let Ok(content) = fs::read_to_string(&unrecorded_path)
            && content.lines().any(|line| !line.trim().is_empty())
        {
            let gate_label = gate_name.unwrap_or("public_write");
            return Err(CoreError::GateDenied(format!(
                "blocked {public_action} (gate: {gate_label}): unrecorded override entries exist in {}",
                unrecorded_path.display()
            )));
        }

        if meta_dir.join("draft.json").exists()
            || meta_dir.join("study.json").exists()
            || meta_dir.join("research.sqlite3").exists()
        {
            break;
        }
    }
    Ok(())
}
