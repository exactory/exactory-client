use std::time::Duration;

use chrono::{Datelike, Duration as ChronoDuration, NaiveDate};
use quick_xml::Reader;
use quick_xml::events::Event;
use reqwest::Method;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::CLI_VERSION_STR;
use crate::error::{CoreError, CoreResult};
use crate::http_guard::{build_no_redirect_client, send_same_origin_request};
use crate::validation::encode_uri_component;

pub const DEFAULT_ARXIV_BASE_URL: &str = "https://export.arxiv.org";
pub const DEFAULT_ZENODO_BASE_URL: &str = "https://zenodo.org";
const COHORT_TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CohortDefinition {
    pub corpus: String,
    pub primary_category: String,
    pub window_start: String,
    pub window_end: String,
}

pub fn compute_cohort_window(published: &str) -> CoreResult<(String, String)> {
    let prefix = published.trim();
    if prefix.len() < 7 || prefix.as_bytes().get(4) != Some(&b'-') {
        return Err(CoreError::Validation(format!(
            "published date must start with YYYY-MM (got '{published}')"
        )));
    }
    let year: i32 = prefix
        .get(0..4)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| {
            CoreError::Validation(format!("invalid publication year in '{published}'"))
        })?;
    let month: u32 = prefix
        .get(5..7)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| {
            CoreError::Validation(format!("invalid publication month in '{published}'"))
        })?;
    if !(1..=12).contains(&month) {
        return Err(CoreError::Validation(format!(
            "publication month must be 01..12 (got '{month}')"
        )));
    }
    if prefix.len() >= 10 && prefix.as_bytes().get(7) == Some(&b'-') {
        let day: u32 = prefix
            .get(8..10)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| {
                CoreError::Validation(format!("invalid publication day in '{published}'"))
            })?;
        if NaiveDate::from_ymd_opt(year, month, day).is_none() {
            return Err(CoreError::Validation(format!(
                "invalid calendar date in '{published}'"
            )));
        }
    }

    let first_of_pub_month = NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(|| {
        CoreError::Validation(format!("cannot build date for {year:04}-{month:02}-01"))
    })?;
    let window_end = first_of_pub_month - ChronoDuration::days(1);

    let total_months = year * 12 + (month as i32 - 1) - 6;
    let start_year = total_months.div_euclid(12);
    let start_month = (total_months.rem_euclid(12) + 1) as u32;
    let window_start = NaiveDate::from_ymd_opt(start_year, start_month, 1).ok_or_else(|| {
        CoreError::Validation(format!(
            "cannot build window start date for {start_year:04}-{start_month:02}-01"
        ))
    })?;

    Ok((
        format!(
            "{:04}-{:02}-{:02}",
            window_start.year(),
            window_start.month(),
            window_start.day()
        ),
        format!(
            "{:04}-{:02}-{:02}",
            window_end.year(),
            window_end.month(),
            window_end.day()
        ),
    ))
}

pub async fn freeze_cohort_from_arxiv(
    base_url: &str,
    arxiv_id: &str,
    corpus_override: Option<&str>,
    category_override: Option<&str>,
) -> CoreResult<CohortDefinition> {
    let ua = format!("exactory-cohort/{CLI_VERSION_STR}");
    let client = build_no_redirect_client(&ua, Duration::from_secs(COHORT_TIMEOUT_SECS))?;
    let root = base_url.trim_end_matches('/');
    let url = Url::parse(&format!(
        "{root}/api/query?id_list={}",
        encode_uri_component(arxiv_id.trim())
    ))
    .map_err(|e| CoreError::Validation(format!("invalid arXiv query URL: {e}")))?;

    let resp = send_same_origin_request(&client, Method::GET, &url, HeaderMap::new(), None).await?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| CoreError::Network(format!("failed to read arXiv response: {e}")))?;
    if !status.is_success() {
        return Err(CoreError::Network(format!(
            "arXiv API returned HTTP {}",
            status.as_u16()
        )));
    }

    let (published, primary_cat) = parse_arxiv_entry_meta(&body)?;
    let (window_start, window_end) = compute_cohort_window(&published)?;
    let corpus = corpus_override.unwrap_or("arxiv").to_string();
    let primary_category = match category_override {
        Some(cat) if !cat.trim().is_empty() => cat.trim().to_string(),
        _ => primary_cat.ok_or_else(|| {
            CoreError::Validation(format!(
                "arXiv record '{arxiv_id}' did not include primary_category; pass --category"
            ))
        })?,
    };

    Ok(CohortDefinition {
        corpus,
        primary_category,
        window_start,
        window_end,
    })
}

pub async fn freeze_cohort_from_zenodo(
    base_url: &str,
    record_id: &str,
    corpus: &str,
    category: &str,
) -> CoreResult<CohortDefinition> {
    let ua = format!("exactory-cohort/{CLI_VERSION_STR}");
    let client = build_no_redirect_client(&ua, Duration::from_secs(COHORT_TIMEOUT_SECS))?;
    let root = base_url.trim_end_matches('/');
    let url = Url::parse(&format!(
        "{root}/api/records/{}",
        encode_uri_component(record_id.trim())
    ))
    .map_err(|e| CoreError::Validation(format!("invalid Zenodo record URL: {e}")))?;

    let resp = send_same_origin_request(&client, Method::GET, &url, HeaderMap::new(), None).await?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| CoreError::Network(format!("failed to read Zenodo response: {e}")))?;
    if !status.is_success() {
        return Err(CoreError::Network(format!(
            "Zenodo API returned HTTP {}",
            status.as_u16()
        )));
    }

    let parsed: Value = serde_json::from_str(&body)
        .map_err(|e| CoreError::Json(format!("invalid Zenodo JSON: {e}")))?;
    let published = parsed
        .get("metadata")
        .and_then(|m| m.get("publication_date"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Validation(format!(
                "Zenodo record '{record_id}' missing metadata.publication_date"
            ))
        })?;
    let (window_start, window_end) = compute_cohort_window(published)?;
    Ok(CohortDefinition {
        corpus: corpus.to_string(),
        primary_category: category.to_string(),
        window_start,
        window_end,
    })
}

fn parse_arxiv_entry_meta(xml: &str) -> CoreResult<(String, Option<String>)> {
    let mut reader = Reader::from_str(xml);
    let mut in_entry = false;
    let mut in_published = false;
    let mut published = String::new();
    let mut primary_category: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "entry" => in_entry = true,
                "published" if in_entry => in_published = true,
                "primary_category" if in_entry && primary_category.is_none() => {
                    primary_category = read_term_attribute(&e);
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => {
                if in_entry
                    && e.local_name().as_ref() == "primary_category"
                    && primary_category.is_none()
                {
                    primary_category = read_term_attribute(&e);
                }
            }
            Ok(Event::Text(t)) if in_published => {
                published.push_str(t.as_ref());
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "published" => in_published = false,
                "entry" if in_entry => break,
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(CoreError::Validation(format!(
                    "failed to parse arXiv Atom XML: {err}"
                )));
            }
            _ => {}
        }
    }

    let trimmed = published.trim().to_string();
    if trimmed.is_empty() {
        return Err(CoreError::Validation(
            "no entry with <published> found in arXiv Atom response".into(),
        ));
    }
    Ok((trimmed, primary_category))
}

fn read_term_attribute(e: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == "term" {
            let text = attr.value.as_ref().trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}
