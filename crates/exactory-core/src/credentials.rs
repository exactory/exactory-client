use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{ensure_private_dir, read_regular_file, write_atomic_bytes};
use crate::secret::SecretString;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCredentials {
    pub api_key: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum WhoamiStatus {
    Environment,
    File {
        path: String,
        email: String,
        label: String,
    },
    None,
}

#[must_use]
pub fn load_api_key(env_api_key: Option<&str>, credentials_path: &Path) -> Option<SecretString> {
    if let Some(raw) = env_api_key {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(SecretString::new(trimmed));
        }
    }
    let stored = read_stored_credentials(credentials_path)?;
    let trimmed = stored.api_key.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(SecretString::new(trimmed))
    }
}

pub fn save_api_key(
    credentials_path: &Path,
    api_key: &SecretString,
    email: &str,
    label: &str,
) -> CoreResult<()> {
    if let Some(parent) = credentials_path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_private_dir(parent)?;
    }

    let mut payload = StoredCredentials {
        api_key: api_key.expose_secret().to_string(),
        email: email.to_string(),
        label: label.to_string(),
    };
    let mut rendered = serde_json::to_string_pretty(&payload)
        .map_err(|e| CoreError::Json(format!("failed to serialize credentials: {e}")))?;
    payload.api_key.zeroize();
    rendered.push('\n');
    let result = write_atomic_bytes(credentials_path, rendered.as_bytes(), true);
    rendered.zeroize();
    result
}

pub fn remove_credentials(credentials_path: &Path) -> CoreResult<Option<String>> {
    match fs::remove_file(credentials_path) {
        Ok(()) => Ok(Some(credentials_path.display().to_string())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CoreError::format_io(credentials_path, err)),
    }
}

#[must_use]
pub fn inspect_whoami(env_api_key: Option<&str>, credentials_path: &Path) -> WhoamiStatus {
    if env_api_key.is_some_and(|raw| !raw.trim().is_empty()) {
        return WhoamiStatus::Environment;
    }
    if let Some(stored) = read_stored_credentials(credentials_path)
        && !stored.api_key.trim().is_empty()
    {
        return WhoamiStatus::File {
            path: credentials_path.display().to_string(),
            email: stored.email,
            label: stored.label,
        };
    }
    WhoamiStatus::None
}

fn read_stored_credentials(credentials_path: &Path) -> Option<StoredCredentials> {
    let bytes = read_regular_file(credentials_path).ok()?;
    serde_json::from_slice::<StoredCredentials>(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    #[test]
    fn saves_loads_prioritizes_env_and_removes_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let path = dir.path().join("exactory").join("credentials.json");

        assert_eq!(inspect_whoami(None, &path), WhoamiStatus::None);
        assert!(load_api_key(None, &path).is_none());

        let file_key = SecretString::new("exk_file_key_123");
        save_api_key(&path, &file_key, "dev@exactory.ai", "laptop")?;

        #[cfg(unix)]
        {
            let dir_mode = fs::metadata(path.parent().ok_or("no parent")?)?
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(&path)?.permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let loaded = load_api_key(None, &path).ok_or("expected key")?;
        assert_eq!(loaded.expose_secret(), "exk_file_key_123");
        assert_eq!(
            inspect_whoami(None, &path),
            WhoamiStatus::File {
                path: path.display().to_string(),
                email: "dev@exactory.ai".into(),
                label: "laptop".into(),
            }
        );

        let env_loaded = load_api_key(Some("  exk_env_key_999  "), &path).ok_or("expected env")?;
        assert_eq!(env_loaded.expose_secret(), "exk_env_key_999");
        assert_eq!(
            inspect_whoami(Some("exk_env_key_999"), &path),
            WhoamiStatus::Environment
        );

        let removed = remove_credentials(&path)?;
        assert_eq!(removed, Some(path.display().to_string()));
        assert_eq!(remove_credentials(&path)?, None);
        Ok(())
    }
}
