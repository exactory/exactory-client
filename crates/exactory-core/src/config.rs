use std::path::{Path, PathBuf};
use url::Url;

use crate::error::{CoreError, CoreResult};

const INVALID_API_URL_ERR_MSG: &str = "EXACTORY_API_URL must be an http or https URL with a host, optional port 1..65535, no credentials, no spaces, and no query or fragment";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiBaseUrl {
    raw: String,
    parsed: Url,
}

impl ApiBaseUrl {
    pub fn parse(raw: &str) -> CoreResult<Self> {
        if raw.is_empty()
            || raw
                .chars()
                .any(|c| !(('\x21'..='\x7e').contains(&c)) || c == '?' || c == '#')
        {
            return Err(CoreError::Usage(INVALID_API_URL_ERR_MSG.into()));
        }

        let stripped = raw.trim_end_matches('/');
        if stripped.is_empty() {
            return Err(CoreError::Usage(INVALID_API_URL_ERR_MSG.into()));
        }

        let parsed =
            Url::parse(stripped).map_err(|_| CoreError::Usage(INVALID_API_URL_ERR_MSG.into()))?;

        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(CoreError::Usage(INVALID_API_URL_ERR_MSG.into()));
        }

        if parsed.host_str().is_none_or(str::is_empty) {
            return Err(CoreError::Usage(INVALID_API_URL_ERR_MSG.into()));
        }

        let after_scheme = stripped
            .split_once("://")
            .map(|(_, rest)| rest)
            .ok_or_else(|| CoreError::Usage(INVALID_API_URL_ERR_MSG.into()))?;
        let authority = after_scheme.split('/').next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
            return Err(CoreError::Usage(INVALID_API_URL_ERR_MSG.into()));
        }

        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(CoreError::Usage(INVALID_API_URL_ERR_MSG.into()));
        }

        if parsed.port() == Some(0) || parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(CoreError::Usage(INVALID_API_URL_ERR_MSG.into()));
        }

        Ok(Self {
            raw: stripped.to_string(),
            parsed,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    #[must_use]
    pub fn as_url(&self) -> &Url {
        &self.parsed
    }

    #[must_use]
    pub fn has_same_origin(&self, other: &Url) -> bool {
        has_matching_origin(&self.parsed, other)
    }
}

#[must_use]
pub fn has_matching_origin(left: &Url, right: &Url) -> bool {
    left.scheme().eq_ignore_ascii_case(right.scheme())
        && left
            .host_str()
            .zip(right.host_str())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        && left.port_or_known_default() == right.port_or_known_default()
}

pub fn resolve_config_dir(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> CoreResult<PathBuf> {
    let config_root = resolve_xdg_root(xdg_config_home, home_dir, ".config")?;
    Ok(config_root.join("exactory"))
}

pub fn resolve_credentials_path(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> CoreResult<PathBuf> {
    Ok(resolve_config_dir(xdg_config_home, home_dir)?.join("credentials.json"))
}

pub fn resolve_app_config_path(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> CoreResult<PathBuf> {
    Ok(resolve_config_dir(xdg_config_home, home_dir)?.join("config.json"))
}

pub fn resolve_secrets_path(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> CoreResult<PathBuf> {
    Ok(resolve_config_dir(xdg_config_home, home_dir)?.join("secrets.json"))
}

pub fn resolve_state_dir(
    xdg_state_home: Option<&str>,
    home_dir: Option<&Path>,
) -> CoreResult<PathBuf> {
    let state_root = resolve_xdg_root(xdg_state_home, home_dir, ".local/state")?;
    Ok(state_root.join("exactory"))
}

pub fn resolve_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn resolve_xdg_root(
    xdg_value: Option<&str>,
    home_dir: Option<&Path>,
    fallback_suffix: &str,
) -> CoreResult<PathBuf> {
    if let Some(raw) = xdg_value {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let home = home_dir
        .ok_or_else(|| CoreError::Usage("cannot determine home directory from HOME".into()))?;
    Ok(home.join(fallback_suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_api_base_urls_and_strips_trailing_slash() -> CoreResult<()> {
        let url = ApiBaseUrl::parse("https://www.exactory.ai/")?;
        assert_eq!(url.as_str(), "https://www.exactory.ai");
        let local = ApiBaseUrl::parse("http://127.0.0.1:8080///")?;
        assert_eq!(local.as_str(), "http://127.0.0.1:8080");
        assert!(
            local.has_same_origin(
                &Url::parse("http://127.0.0.1:8080/api/v1/me")
                    .map_err(|e| CoreError::Usage(e.to_string()))?
            )
        );
        assert!(
            !local.has_same_origin(
                &Url::parse("https://127.0.0.1:8080/api/v1/me")
                    .map_err(|e| CoreError::Usage(e.to_string()))?
            )
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_api_base_urls_with_usage_exit_code() {
        let invalid_cases = [
            "",
            "ftp://example.com",
            "https://user:pass@example.com",
            "https://@example.com",
            "https://example.com:0",
            "https://example.com?a=1",
            "https://example.com#frag",
            "https://example.com/has space",
            "https:///missing-host",
            "https://example.com/\tbad",
        ];
        for raw in invalid_cases {
            let err = ApiBaseUrl::parse(raw);
            assert!(err.is_err(), "expected failure for {raw:?}");
            if let Err(e) = err {
                assert_eq!(e.resolve_exit_code(), 2, "expected exit code 2 for {raw:?}");
            }
        }
    }

    #[test]
    fn resolves_xdg_and_default_credentials_paths() -> CoreResult<()> {
        let home = Path::new("/tmp/fake-home");
        assert_eq!(
            resolve_credentials_path(Some(" /tmp/xdg "), Some(home))?,
            PathBuf::from("/tmp/xdg/exactory/credentials.json")
        );
        assert_eq!(
            resolve_credentials_path(Some("   "), Some(home))?,
            PathBuf::from("/tmp/fake-home/.config/exactory/credentials.json")
        );
        assert_eq!(
            resolve_credentials_path(None, Some(home))?,
            PathBuf::from("/tmp/fake-home/.config/exactory/credentials.json")
        );
        assert_eq!(
            resolve_state_dir(None, Some(home))?,
            PathBuf::from("/tmp/fake-home/.local/state/exactory")
        );
        Ok(())
    }
}
