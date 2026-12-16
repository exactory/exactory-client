use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use md5::Md5;
use sha2::{Digest, Sha256};

use crate::error::{CoreError, CoreResult};

const MAX_TEMP_ATTEMPTS_COUNT: u32 = 64;
const HASH_CHUNK_SIZE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHashes {
    pub size_bytes: u64,
    pub sha256_hex: String,
    pub md5_hex: String,
}

#[must_use]
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn open_verified_regular_file(path: &Path) -> CoreResult<File> {
    let meta = fs::symlink_metadata(path).map_err(|e| CoreError::format_io(path, e))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(CoreError::Validation(format!(
            "refusing symlink or non-regular file: {}",
            path.display()
        )));
    }
    let file = File::open(path).map_err(|e| CoreError::format_io(path, e))?;
    let opened = file.metadata().map_err(|e| CoreError::format_io(path, e))?;
    if !opened.file_type().is_file() {
        return Err(CoreError::Validation(format!(
            "refusing non-regular file: {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
        return Err(CoreError::Validation(format!(
            "refusing file replaced during open: {}",
            path.display()
        )));
    }
    Ok(file)
}

pub fn read_confined_regular_file(root: &Path, rel: &str) -> CoreResult<Option<Vec<u8>>> {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') {
        return Err(CoreError::Validation(format!(
            "invalid confined relative path: '{rel}'"
        )));
    }
    let root_meta = match fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::format_io(root, err)),
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "confined root must be a real directory: {}",
            root.display()
        )));
    }
    let canon_root = fs::canonicalize(root).map_err(|e| CoreError::format_io(root, e))?;
    let mut cur = root.to_path_buf();
    let segments: Vec<&str> = rel.split('/').collect();
    for (idx, seg) in segments.iter().enumerate() {
        if seg.is_empty() || *seg == "." || *seg == ".." {
            return Err(CoreError::Validation(format!(
                "invalid confined relative path segment in '{rel}'"
            )));
        }
        cur.push(seg);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(CoreError::format_io(&cur, err)),
        };
        if meta.file_type().is_symlink() {
            return Err(CoreError::Validation(format!(
                "output_seal_symlink: refusing symlink component '{}' in '{}'",
                cur.display(),
                rel
            )));
        }
        let is_last = idx + 1 == segments.len();
        if is_last {
            if !meta.file_type().is_file() {
                return Err(CoreError::Validation(format!(
                    "refusing non-regular file at confined path '{rel}'"
                )));
            }
        } else if !meta.is_dir() {
            return Err(CoreError::Validation(format!(
                "refusing non-directory intermediate path '{}' in '{rel}'",
                cur.display()
            )));
        }
    }
    let canon_target = fs::canonicalize(&cur).map_err(|e| CoreError::format_io(&cur, e))?;
    if !canon_target.starts_with(&canon_root) {
        return Err(CoreError::Validation(format!(
            "confined path '{rel}' escapes root '{}'",
            root.display()
        )));
    }
    let mut file = open_verified_regular_file(&cur)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)
        .map_err(|e| CoreError::format_io(&cur, e))?;
    Ok(Some(buf))
}

pub fn compute_file_hashes(path: &Path) -> CoreResult<FileHashes> {
    let mut file = open_verified_regular_file(path)?;
    let mut sha_hasher = Sha256::new();
    let mut md5_hasher = Md5::new();
    let mut buf = vec![0u8; HASH_CHUNK_SIZE_BYTES];
    let mut total_bytes: u64 = 0;

    loop {
        let read_count = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(CoreError::format_io(path, err)),
        };
        let count_u64 = u64::try_from(read_count)
            .map_err(|_| CoreError::Validation("file read size overflow".into()))?;
        let slice = &buf[..read_count];
        sha_hasher.update(slice);
        md5_hasher.update(slice);
        total_bytes = total_bytes
            .checked_add(count_u64)
            .ok_or_else(|| CoreError::Validation("file size overflow".into()))?;
    }

    Ok(FileHashes {
        size_bytes: total_bytes,
        sha256_hex: hex::encode(sha_hasher.finalize()),
        md5_hex: hex::encode(md5_hasher.finalize()),
    })
}

pub fn ensure_private_dir(path: &Path) -> CoreResult<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(CoreError::Validation(format!(
                    "refusing non-directory or symlink path: {}",
                    path.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
                && !parent.exists()
            {
                fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
            }
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                refuse_symlink_dir(parent)?;
            }
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    let meta =
                        fs::symlink_metadata(path).map_err(|e| CoreError::format_io(path, e))?;
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(CoreError::Validation(format!(
                            "refusing non-directory or symlink path: {}",
                            path.display()
                        )));
                    }
                }
                Err(err) => return Err(CoreError::format_io(path, err)),
            }
        }
        Err(err) => return Err(CoreError::format_io(path, err)),
    }

    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|e| CoreError::format_io(path, e))?;

    Ok(())
}

pub fn write_atomic_bytes(path: &Path, bytes: &[u8], is_writable: bool) -> CoreResult<()> {
    let unix_mode = if is_writable { 0o600 } else { 0o400 };
    write_atomic_bytes_with_mode(path, bytes, unix_mode)
}

pub fn write_atomic_executable_bytes(path: &Path, bytes: &[u8]) -> CoreResult<()> {
    write_atomic_bytes_with_mode(path, bytes, 0o755)
}

fn write_atomic_bytes_with_mode(path: &Path, bytes: &[u8], unix_mode: u32) -> CoreResult<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| CoreError::Validation(format!("invalid file name: {}", path.display())))?;

    refuse_symlink_dir(parent)?;
    refuse_symlink_target(path)?;

    let (tmp_path, mut tmp_file) = create_unique_temp_file(parent, file_name)?;
    let write_result = (|| -> io::Result<()> {
        tmp_file.write_all(bytes)?;
        tmp_file.sync_all()?;
        #[cfg(unix)]
        tmp_file.set_permissions(fs::Permissions::from_mode(unix_mode))?;
        #[cfg(not(unix))]
        let _ = unix_mode;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::format_io(&tmp_path, err));
    }
    drop(tmp_file);

    if let Err(err) = refuse_symlink_target(path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::format_io(path, err));
    }

    if let Ok(dir_handle) = File::open(parent) {
        let _ = dir_handle.sync_all();
    }

    Ok(())
}

pub fn read_regular_file(path: &Path) -> CoreResult<Vec<u8>> {
    let mut file = open_verified_regular_file(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| CoreError::format_io(path, e))?;
    Ok(bytes)
}

pub fn read_regular_file_capped(path: &Path, max_bytes: u64) -> CoreResult<Vec<u8>> {
    let file = open_verified_regular_file(path)?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| CoreError::format_io(path, e))?;
    if bytes.len() as u64 > max_bytes {
        return Err(CoreError::Validation(format!(
            "file {} exceeds {max_bytes} bytes cap",
            path.display()
        )));
    }
    Ok(bytes)
}

fn refuse_symlink_dir(dir: &Path) -> CoreResult<()> {
    let meta = fs::symlink_metadata(dir).map_err(|e| CoreError::format_io(dir, e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CoreError::Validation(format!(
            "refusing symlink or non-directory parent: {}",
            dir.display()
        )));
    }
    Ok(())
}

fn refuse_symlink_target(path: &Path) -> CoreResult<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || meta.is_dir() {
                return Err(CoreError::Validation(format!(
                    "refusing symlink or directory target: {}",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(CoreError::format_io(path, err)),
    }
}

fn create_unique_temp_file(parent: &Path, file_name: &str) -> CoreResult<(PathBuf, File)> {
    let pid = std::process::id();
    let base_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());

    for attempt in 0..MAX_TEMP_ATTEMPTS_COUNT {
        let candidate = parent.join(format!(".{file_name}.{pid}.{base_nanos}.{attempt}.tmp"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        match options.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(CoreError::format_io(&candidate, err)),
        }
    }

    Err(CoreError::Io {
        path: parent.display().to_string(),
        source: io::Error::new(
            io::ErrorKind::AlreadyExists,
            "exhausted temporary file name attempts",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tempfile::tempdir;

    #[test]
    fn writes_atomic_readonly_and_writable_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let ro_path = dir.path().join("readonly.json");
        write_atomic_bytes(&ro_path, b"{\"ok\":true}\n", false)?;
        assert_eq!(read_regular_file(&ro_path)?, b"{\"ok\":true}\n");
        #[cfg(unix)]
        {
            let mode = fs::metadata(&ro_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o400);
        }

        write_atomic_bytes(&ro_path, b"{\"ok\":false}\n", true)?;
        assert_eq!(read_regular_file(&ro_path)?, b"{\"ok\":false}\n");
        #[cfg(unix)]
        {
            let mode = fs::metadata(&ro_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let hashes = compute_file_hashes(&ro_path)?;
        assert_eq!(hashes.size_bytes, 13);
        assert_eq!(hashes.sha256_hex, compute_sha256_hex(b"{\"ok\":false}\n"));
        assert_eq!(hashes.md5_hex.len(), 32);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_target_and_symlink_parent() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let target = dir.path().join("real.txt");
        fs::write(&target, b"orig")?;
        let link = dir.path().join("link.txt");
        symlink(&target, &link)?;

        assert!(write_atomic_bytes(&link, b"hack", true).is_err());
        assert!(read_regular_file(&link).is_err());
        assert_eq!(fs::read(&target)?, b"orig");

        let real_sub = dir.path().join("real_sub");
        fs::create_dir(&real_sub)?;
        let link_sub = dir.path().join("link_sub");
        symlink(&real_sub, &link_sub)?;
        assert!(write_atomic_bytes(&link_sub.join("file.txt"), b"hack", true).is_err());
        Ok(())
    }

    #[test]
    fn writes_atomic_executable_file_with_0755_mode() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        let bin_path = dir.path().join("exactory");
        write_atomic_executable_bytes(&bin_path, b"#!/bin/sh\necho ok\n")?;
        assert_eq!(read_regular_file(&bin_path)?, b"#!/bin/sh\necho ok\n");
        #[cfg(unix)]
        {
            let mode = fs::metadata(&bin_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
        Ok(())
    }
}
