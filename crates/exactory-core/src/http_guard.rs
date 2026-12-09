use std::time::Duration;

use reqwest::header::{HeaderMap, LOCATION};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Response, StatusCode};
use url::Url;

use crate::config::has_matching_origin;
use crate::error::{CoreError, CoreResult};

pub const DEFAULT_ERROR_BODY_MAX_CHARS: usize = 2000;
const MAX_REDIRECT_HOPS_COUNT: usize = 5;

pub fn build_no_redirect_client(user_agent: &str, timeout: Duration) -> CoreResult<Client> {
    Client::builder()
        .user_agent(user_agent)
        .timeout(timeout)
        .redirect(Policy::none())
        .build()
        .map_err(|e| CoreError::Network(format!("failed to build HTTP client: {e}")))
}

#[must_use]
pub fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

pub async fn send_same_origin_request(
    client: &Client,
    method: Method,
    url: &Url,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
) -> CoreResult<Response> {
    let origin = url.clone();
    let mut current_url = url.clone();
    let is_read_method = method == Method::GET || method == Method::HEAD;

    for hop in 0..=MAX_REDIRECT_HOPS_COUNT {
        let mut req = client
            .request(method.clone(), current_url.clone())
            .headers(headers.clone());
        if let Some(payload) = &body {
            req = req.body(payload.clone());
        }
        let response = req.send().await.map_err(|e| {
            CoreError::Network(format!("request to {} failed: {e}", current_url.path()))
        })?;

        let status = response.status();
        if !is_redirect_status(status) {
            return Ok(response);
        }

        let hop_number = hop + 1;
        let current_origin = current_url.origin().ascii_serialization();

        if !is_read_method {
            return Err(CoreError::RefusedRedirect(format!(
                "refused HTTP {} redirect at hop {hop_number} on {method} {current_origin}",
                status.as_u16()
            )));
        }

        if hop == MAX_REDIRECT_HOPS_COUNT {
            return Err(CoreError::RefusedRedirect(format!(
                "exceeded {MAX_REDIRECT_HOPS_COUNT} same-origin redirects at hop {hop_number} on {current_origin}"
            )));
        }

        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                CoreError::RefusedRedirect(format!(
                    "HTTP {} redirect at hop {hop_number} on {current_origin} missing valid Location header",
                    status.as_u16()
                ))
            })?;

        let next_url = current_url.join(location).map_err(|e| {
            CoreError::RefusedRedirect(format!(
                "invalid redirect target at hop {hop_number} on {current_origin}: {e}"
            ))
        })?;

        if !has_matching_origin(&origin, &next_url) {
            return Err(CoreError::RefusedRedirect(format!(
                "refused cross-origin redirect at hop {hop_number} from {current_origin} to {}",
                next_url.origin().ascii_serialization()
            )));
        }

        current_url = next_url;
    }

    Err(CoreError::RefusedRedirect(format!(
        "redirect limit exceeded after {MAX_REDIRECT_HOPS_COUNT} hops on {}",
        current_url.origin().ascii_serialization()
    )))
}

#[must_use]
pub fn truncate_error_body(raw: &str, max_chars: usize) -> String {
    let mut out: String = raw.chars().take(max_chars).collect();
    if raw.chars().count() > max_chars {
        out.push_str("...[truncated]");
    }
    out
}
