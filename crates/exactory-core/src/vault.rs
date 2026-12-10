use std::collections::BTreeMap;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::credentials::{WhoamiStatus, inspect_whoami};
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{ensure_private_dir, open_verified_regular_file, write_atomic_bytes};
use crate::secret::SecretString;

const VAULT_SCHEMA_VERSION: u32 = 1;
const MAX_VAULT_FILE_BYTES: u64 = 256 * 1024;
const MAX_SECRET_KEY_LEN: usize = 64;
const MAX_SECRET_VALUE_BYTES: usize = 16 * 1024;
pub const EXACTORY_API_KEY_NAME: &str = "EXACTORY_API_KEY";

#[derive(Debug, Clone, Copy)]
pub struct SecretDescriptor {
    pub key: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub create_url: &'static str,
}

pub const KNOWN_SECRETS: &[SecretDescriptor] = &[
    SecretDescriptor {
        key: "OPENAI_API_KEY",
        category: "ai",
        description: "OpenAI Responses API key",
        create_url: "https://platform.openai.com/api-keys",
    },
    SecretDescriptor {
        key: "ANTHROPIC_API_KEY",
        category: "ai",
        description: "Anthropic Messages API key",
        create_url: "https://console.anthropic.com/settings/keys",
    },
    SecretDescriptor {
        key: "GEMINI_API_KEY",
        category: "ai",
        description: "Google Gemini API key (OpenAI-compatible endpoint)",
        create_url: "https://aistudio.google.com/apikey",
    },
    SecretDescriptor {
        key: "OPENROUTER_API_KEY",
        category: "ai",
        description: "OpenRouter unified model gateway API key",
        create_url: "https://openrouter.ai/keys",
    },
    SecretDescriptor {
        key: "OPENAI_COMPATIBLE_API_KEY",
        category: "ai",
        description: "Bearer key for a custom OpenAI-compatible base URL",
        create_url: "",
    },
    SecretDescriptor {
        key: "ZENODO_SANDBOX_TOKEN",
        category: "zenodo",
        description: "Zenodo sandbox personal access token for test deposits",
        create_url: "https://sandbox.zenodo.org/account/settings/applications/tokens/new/",
    },
    SecretDescriptor {
        key: "ZENODO_TOKEN",
        category: "zenodo",
        description: "Zenodo production personal access token for DOI minting",
        create_url: "https://zenodo.org/account/settings/applications/tokens/new/",
    },
    SecretDescriptor {
        key: "CROSSREF_API_KEY",
        category: "registry",
        description: "Optional Crossref API key for higher metadata rate limits",
        create_url: "https://www.crossref.org/documentation/metadata-plus/",
    },
    SecretDescriptor {
        key: "OPENALEX_API_KEY",
        category: "registry",
        description: "Optional OpenAlex API key for bibliographic lookups",
        create_url: "https://openalex.org/settings/api",
    },
    SecretDescriptor {
        key: "NCBI_API_KEY",
        category: "registry",
        description: "Optional NCBI E-utilities API key for PubMed lookups",
        create_url: "https://www.ncbi.nlm.nih.gov/account/settings/",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretSource {
    Environment,
    Vault,
    CredentialsFile,
    None,
}

impl SecretSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::Vault => "vault",
            Self::CredentialsFile => "credentials_file",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretStatus {
    pub key: String,
    pub category: String,
    pub set: bool,
    pub source: SecretSource,
    pub description: String,
}

#[derive(Serialize, Deserialize)]
struct VaultFile {
    #[serde(default = "default_vault_version")]
    version: u32,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
}

fn default_vault_version() -> u32 {
    VAULT_SCHEMA_VERSION
}

pub fn normalize_secret_key(raw: &str) -> CoreResult<String> {
    let lowered = raw.trim().to_ascii_lowercase();
    let aliased = match lowered.as_str() {
        "exactory" | "exactory-api-key" => return Ok(EXACTORY_API_KEY_NAME.to_string()),
        "openai" | "openai-api-key" => return Ok("OPENAI_API_KEY".to_string()),
        "anthropic" | "claude" | "anthropic-api-key" => return Ok("ANTHROPIC_API_KEY".to_string()),
        "gemini" | "google" | "gemini-api-key" => return Ok("GEMINI_API_KEY".to_string()),
        "openrouter" | "open-router" | "openrouter-api-key" => {
            return Ok("OPENROUTER_API_KEY".to_string());
        }
        "custom" | "openai-compatible" | "openai-compatible-api-key" => {
            return Ok("OPENAI_COMPATIBLE_API_KEY".to_string());
        }
        "zenodo-sandbox" | "zenodo_sandbox" | "sandbox" => {
            return Ok("ZENODO_SANDBOX_TOKEN".to_string());
        }
        "zenodo" | "zenodo-prod" | "zenodo-production" | "zenodo_production" => {
            return Ok("ZENODO_TOKEN".to_string());
        }
        "crossref" | "crossref-api-key" => return Ok("CROSSREF_API_KEY".to_string()),
        "openalex" | "openalex-api-key" => return Ok("OPENALEX_API_KEY".to_string()),
        "ncbi" | "pubmed" | "ncbi-api-key" => return Ok("NCBI_API_KEY".to_string()),
        _ => raw.trim().to_ascii_uppercase(),
    };
    if aliased.is_empty() || aliased.len() > MAX_SECRET_KEY_LEN {
        return Err(CoreError::Usage(format!(
            "secret key name must be 1..={MAX_SECRET_KEY_LEN} uppercase ASCII letters, digits, or underscores"
        )));
    }
    let is_valid = aliased.bytes().enumerate().all(|(idx, b)| match b {
        b'A'..=b'Z' => true,
        b'0'..=b'9' | b'_' => idx > 0,
        _ => false,
    });
    if !is_valid {
        return Err(CoreError::Usage(format!(
            "invalid secret key name '{raw}'; use A-Z, 0-9, and '_' (starting with a letter), or a known alias like openai, anthropic, gemini, openrouter, zenodo, zenodo-sandbox"
        )));
    }
    Ok(aliased)
}

fn validate_secret_value(key: &str, value: &SecretString) -> CoreResult<String> {
    let trimmed = value.expose_secret().trim();
    if trimmed.is_empty() {
        return Err(CoreError::Usage(format!(
            "secret value for {key} must not be empty"
        )));
    }
    if trimmed.len() > MAX_SECRET_VALUE_BYTES {
        return Err(CoreError::Usage(format!(
            "secret value for {key} exceeds {MAX_SECRET_VALUE_BYTES}-byte limit"
        )));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(CoreError::Usage(format!(
            "secret value for {key} contains disallowed control characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn read_private_vault_bytes(path: &Path) -> CoreResult<Option<Vec<u8>>> {
    let file = match open_verified_regular_file(path) {
        Ok(handle) => handle,
        Err(CoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    #[cfg(unix)]
    {
        let mode = file
            .metadata()
            .map_err(|e| CoreError::format_io(path, e))?
            .permissions()
            .mode()
            & 0o777;
        if mode & 0o077 != 0 {
            return Err(CoreError::Validation(format!(
                "refusing secret vault {} with insecure mode {:04o}; run `chmod 600 {}`",
                path.display(),
                mode,
                path.display()
            )));
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_VAULT_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| CoreError::format_io(path, e))?;
    if bytes.len() as u64 > MAX_VAULT_FILE_BYTES {
        return Err(CoreError::Validation(format!(
            "secret vault {} exceeds {MAX_VAULT_FILE_BYTES}-byte limit",
            path.display()
        )));
    }
    Ok(Some(bytes))
}

pub fn load_secret_vault(path: &Path) -> CoreResult<BTreeMap<String, SecretString>> {
    let Some(bytes) = read_private_vault_bytes(path)? else {
        return Ok(BTreeMap::new());
    };
    let parsed: VaultFile = serde_json::from_slice(&bytes).map_err(|_| {
        CoreError::Json(format!(
            "failed to parse secret vault {} (details redacted)",
            path.display()
        ))
    })?;
    if parsed.version != VAULT_SCHEMA_VERSION {
        return Err(CoreError::Validation(format!(
            "unsupported secret vault schema version {}",
            parsed.version
        )));
    }
    Ok(parsed
        .secrets
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| (k, SecretString::new(v.trim())))
        .collect())
}

fn write_secret_vault(path: &Path, entries: &BTreeMap<String, SecretString>) -> CoreResult<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_private_dir(parent)?;
    }
    let raw_map: BTreeMap<String, String> = entries
        .iter()
        .map(|(k, v)| (k.clone(), v.expose_secret().to_string()))
        .collect();
    let payload = VaultFile {
        version: VAULT_SCHEMA_VERSION,
        secrets: raw_map,
    };
    let mut rendered = serde_json::to_string_pretty(&payload)
        .map_err(|_| CoreError::Json("failed to serialize secret vault".into()))?;
    for mut secret_text in payload.secrets.into_values() {
        secret_text.zeroize();
    }
    rendered.push('\n');
    let result = write_atomic_bytes(path, rendered.as_bytes(), true);
    rendered.zeroize();
    result
}

pub fn set_vault_secret(path: &Path, raw_key: &str, value: &SecretString) -> CoreResult<String> {
    let key = normalize_secret_key(raw_key)?;
    let clean_value = validate_secret_value(&key, value)?;
    let mut entries = load_secret_vault(path)?;
    entries.insert(key.clone(), SecretString::new(clean_value));
    write_secret_vault(path, &entries)?;
    Ok(key)
}

pub fn remove_vault_secret(path: &Path, raw_key: &str) -> CoreResult<bool> {
    let key = normalize_secret_key(raw_key)?;
    let mut entries = load_secret_vault(path)?;
    let was_present = entries.remove(&key).is_some();
    if was_present {
        write_secret_vault(path, &entries)?;
    }
    Ok(was_present)
}

pub fn resolve_secret_with_source(
    raw_key: &str,
    env_value: Option<&str>,
    vault_path: &Path,
) -> CoreResult<(Option<SecretString>, SecretSource)> {
    let key = normalize_secret_key(raw_key)?;
    if let Some(raw) = env_value {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok((Some(SecretString::new(trimmed)), SecretSource::Environment));
        }
    }
    let vault = load_secret_vault(vault_path)?;
    if let Some(secret) = vault.get(&key) {
        return Ok((Some(secret.clone()), SecretSource::Vault));
    }
    Ok((None, SecretSource::None))
}

#[must_use]
pub fn load_secret_env_first(raw_key: &str, vault_path: &Path) -> Option<SecretString> {
    let env_val = std::env::var(raw_key).ok();
    resolve_secret_with_source(raw_key, env_val.as_deref(), vault_path)
        .ok()
        .and_then(|(secret, _)| secret)
}

pub fn list_secret_statuses(
    vault_path: &Path,
    credentials_path: &Path,
    env_lookup: impl Fn(&str) -> Option<String>,
) -> CoreResult<Vec<SecretStatus>> {
    let vault = load_secret_vault(vault_path)?;
    let mut statuses = Vec::with_capacity(KNOWN_SECRETS.len() + 1);

    let ex_env = env_lookup(EXACTORY_API_KEY_NAME);
    let ex_source = match inspect_whoami(ex_env.as_deref(), credentials_path) {
        WhoamiStatus::Environment => SecretSource::Environment,
        WhoamiStatus::File { .. } => SecretSource::CredentialsFile,
        WhoamiStatus::None => {
            if vault.contains_key(EXACTORY_API_KEY_NAME) {
                SecretSource::Vault
            } else {
                SecretSource::None
            }
        }
    };
    statuses.push(SecretStatus {
        key: EXACTORY_API_KEY_NAME.to_string(),
        category: "exactory".to_string(),
        set: ex_source != SecretSource::None,
        source: ex_source,
        description: "Exactory account API key".to_string(),
    });

    for desc in KNOWN_SECRETS {
        let env_set = env_lookup(desc.key).is_some_and(|v| !v.trim().is_empty());
        let source = if env_set {
            SecretSource::Environment
        } else if vault.contains_key(desc.key) {
            SecretSource::Vault
        } else {
            SecretSource::None
        };
        statuses.push(SecretStatus {
            key: desc.key.to_string(),
            category: desc.category.to_string(),
            set: source != SecretSource::None,
            source,
            description: desc.description.to_string(),
        });
    }

    for extra_key in vault.keys() {
        let already_listed =
            extra_key == EXACTORY_API_KEY_NAME || KNOWN_SECRETS.iter().any(|d| d.key == extra_key);
        if !already_listed {
            let env_set = env_lookup(extra_key).is_some_and(|v| !v.trim().is_empty());
            statuses.push(SecretStatus {
                key: extra_key.clone(),
                category: "custom".to_string(),
                set: true,
                source: if env_set {
                    SecretSource::Environment
                } else {
                    SecretSource::Vault
                },
                description: "Custom stored secret".to_string(),
            });
        }
    }

    Ok(statuses)
}
