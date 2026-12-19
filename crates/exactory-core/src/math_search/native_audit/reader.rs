//! The only filesystem access used by the audit. Paths below the workspace
//! are validated before any lookup. All lookups start from the pinned fd.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Issue {
    Missing,
    Unsafe,
    Changed,
    Limit,
    Unreadable,
}

impl Issue {
    pub fn code(self) -> &'static str {
        match self {
            Self::Missing => "missing_file",
            Self::Unsafe => "unsafe_path",
            Self::Changed => "concurrent_modification",
            Self::Limit => "resource_limit",
            Self::Unreadable => "unreadable",
        }
    }
}

pub(super) type ReadResult<T> = Result<T, Issue>;

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(super) enum Kind {
    File,
    Directory,
}

pub(super) fn validate_path(path: &str) -> ReadResult<()> {
    if path.len() > 4096 || path.split('/').count() > 128 {
        return Err(Issue::Limit);
    }
    if path.contains(['\\', ':']) || path.chars().any(char::is_control) {
        return Err(Issue::Unsafe);
    }
    let lower = path.to_ascii_lowercase();
    if lower.split('/').any(|part| {
        matches!(
            part,
            "" | "."
                | ".."
                | ".exactory"
                | ".search"
                | "verifier"
                | ".verifier"
                | "verified-steps"
                | "verifier.lock"
                | "step-locks"
                | "verifier-key-v1.bin"
                | "verifier-state"
                | "verifier-keys"
                | ".sealed"
        ) || part.starts_with("verifier-key")
    }) {
        return Err(Issue::Unsafe);
    }
    // Probe seals can be recorded solely in the private store. There is no
    // authority to consult that store here, so fail closed on probe runs.
    let framed = format!("/{lower}/");
    if framed.contains("/research/sources/sealed/") || framed.contains("/research/probes/") {
        return Err(Issue::Unsafe);
    }
    Ok(())
}

#[cfg(unix)]
pub(super) use unix::ConfinedReadOnlyRoot;

#[cfg(unix)]
mod unix {
    use super::{Issue, Kind, ReadResult, validate_path};
    use rustix::fd::OwnedFd;
    use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, Stat, fstat, openat, statat};
    use rustix::io::Errno;
    use std::fs::File;
    use std::io::Read;
    use std::path::{Component, Path, PathBuf};
    use std::rc::Rc;

    const FILE_LIMIT: u64 = 32 * 1024 * 1024;
    const TOTAL_LIMIT: u64 = 256 * 1024 * 1024;
    const ENTRY_LIMIT: usize = 100_000;

    impl From<Errno> for Issue {
        fn from(error: Errno) -> Self {
            match error {
                Errno::NOENT => Self::Missing,
                Errno::LOOP | Errno::NOTDIR => Self::Unsafe,
                _ => Self::Unreadable,
            }
        }
    }

    fn directory_flags() -> OFlags {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }

    fn check_unsealed(dir: &OwnedFd) -> ReadResult<()> {
        match statat(dir, ".sealed", AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => Ok(()),
            _ => Err(Issue::Unsafe),
        }
    }

    fn open_directory(base: &OwnedFd, path: &Path) -> ReadResult<OwnedFd> {
        let mut dir = openat(base, ".", directory_flags(), Mode::empty())?;
        check_unsealed(&dir)?;
        for component in path.components() {
            let Component::Normal(name) = component else {
                return Err(Issue::Unsafe);
            };
            dir = openat(&dir, name, directory_flags(), Mode::empty())?;
            check_unsealed(&dir)?;
        }
        Ok(dir)
    }

    fn resolve_workspace(path: &Path) -> ReadResult<PathBuf> {
        if path.as_os_str().is_empty()
            || path.components().any(|c| matches!(c, Component::ParentDir))
        {
            return Err(Issue::Unsafe);
        }
        let path = if path.is_absolute() {
            path.to_owned()
        } else {
            std::env::current_dir()
                .map_err(|_| Issue::Unreadable)?
                .join(path)
        };
        let text = path.to_str().ok_or(Issue::Unsafe)?;
        if text.contains(['\0', '\\', ':']) || text.starts_with("//") {
            return Err(Issue::Unsafe);
        }
        let normalized: PathBuf = path.components().collect();
        let relative = normalized.strip_prefix("/").map_err(|_| Issue::Unsafe)?;
        if !relative.as_os_str().is_empty() {
            validate_path(relative.to_str().ok_or(Issue::Unsafe)?)?;
        }
        Ok(normalized)
    }

    fn read_stat(dir: &OwnedFd, name: &str) -> ReadResult<Stat> {
        Ok(statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?)
    }

    fn identify(stat: &Stat) -> ReadResult<Kind> {
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile if stat.st_nlink == 1 => Ok(Kind::File),
            FileType::Directory => Ok(Kind::Directory),
            _ => Err(Issue::Unsafe),
        }
    }

    fn check_snapshot(before: &Stat, after: &Stat) -> ReadResult<()> {
        if before.st_dev != after.st_dev
            || before.st_ino != after.st_ino
            || before.st_mode != after.st_mode
            || before.st_nlink != after.st_nlink
            || before.st_size != after.st_size
            || before.st_mtime != after.st_mtime
            || before.st_mtime_nsec != after.st_mtime_nsec
            || before.st_ctime != after.st_ctime
            || before.st_ctime_nsec != after.st_ctime_nsec
        {
            return Err(Issue::Changed);
        }
        Ok(())
    }

    pub(in super::super) struct ConfinedReadOnlyRoot {
        workspace: OwnedFd,
        attack_stat: Stat,
        pub attack_root: String,
        remaining: u64,
        entries: usize,
    }

    impl ConfinedReadOnlyRoot {
        pub fn open(workspace: &Path, attack: &Path) -> ReadResult<Self> {
            let root = resolve_workspace(workspace)?;
            // The workspace is the first directory subject to the seal policy.
            let mut workspace = openat(CWD, "/", directory_flags(), Mode::empty())?;
            for name in root.strip_prefix("/").map_err(|_| Issue::Unsafe)? {
                workspace = openat(&workspace, name, directory_flags(), Mode::empty())?;
            }
            let attack = if attack.is_absolute() {
                if attack.as_os_str().as_encoded_bytes().starts_with(b"//") {
                    return Err(Issue::Unsafe);
                }
                attack.strip_prefix(&root).map_err(|_| Issue::Unsafe)?
            } else {
                attack
            };
            let attack_root = attack.to_str().ok_or(Issue::Unsafe)?.to_owned();
            validate_path(&attack_root)?;
            let attack_stat = fstat(open_directory(&workspace, attack)?)?;
            Ok(Self {
                workspace,
                attack_stat,
                attack_root,
                remaining: TOTAL_LIMIT,
                entries: ENTRY_LIMIT,
            })
        }

        fn locate(&self, path: &str) -> ReadResult<(OwnedFd, Stat)> {
            let (prefix, leaf) = path.rsplit_once('/').unwrap_or(("", path));
            let dir = open_directory(&self.workspace, Path::new(prefix))?;
            let stat = read_stat(&dir, leaf)?;
            Ok((dir, stat))
        }

        pub fn kind(&self, path: &str) -> ReadResult<Kind> {
            validate_path(path)?;
            let (dir, before) = self.locate(path)?;
            let kind = identify(&before)?;
            if kind == Kind::File {
                // Even a link-only inspection checks readability and identity
                // on the descriptor. Never read or crawl the linked document.
                Self::open_file(&dir, path, &before)?;
            }
            Ok(kind)
        }

        pub fn verify_attack_root(&self) -> ReadResult<()> {
            let (_, after) = self.locate(&self.attack_root).map_err(|_| Issue::Changed)?;
            check_snapshot(&self.attack_stat, &after)
        }

        pub fn list(&mut self, path: &str) -> ReadResult<Vec<(String, ReadResult<Kind>)>> {
            validate_path(path)?;
            let dir = open_directory(&self.workspace, Path::new(path))?;
            let before = fstat(&dir)?;
            let mut iter = Dir::new(openat(&dir, ".", directory_flags(), Mode::empty())?)?;
            let mut entries = Vec::new();
            while let Some(entry) = iter.read() {
                let entry = entry?;
                let name = entry.file_name().to_str().map_err(|_| Issue::Unsafe)?;
                if matches!(name, "." | "..") {
                    continue;
                }
                self.entries = self.entries.checked_sub(1).ok_or(Issue::Limit)?;
                let kind = read_stat(&dir, name).and_then(|stat| identify(&stat));
                entries.push((name.to_string(), kind));
            }
            check_snapshot(&before, &fstat(&dir)?)?;
            check_snapshot(&before, &self.locate(path).map_err(|_| Issue::Changed)?.1)?;
            entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            Ok(entries)
        }

        pub fn read(&mut self, path: &str) -> ReadResult<Rc<[u8]>> {
            validate_path(path)?;
            self.read_file(path)
        }

        pub fn read_tree(&mut self) -> ReadResult<Rc<[u8]>> {
            self.read_file(&format!("{}/.search/tree.json", self.attack_root))
        }

        fn open_file(dir: &OwnedFd, path: &str, before: &Stat) -> ReadResult<File> {
            if identify(before)? != Kind::File {
                return Err(Issue::Unsafe);
            }
            let leaf = path.rsplit('/').next().ok_or(Issue::Unsafe)?;
            let fd = openat(
                dir,
                leaf,
                OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC
                    | OFlags::NONBLOCK
                    | OFlags::NOCTTY,
                Mode::empty(),
            )
            .map_err(|e| {
                if e == Errno::NOENT {
                    Issue::Changed
                } else {
                    e.into()
                }
            })?;
            let file = File::from(fd);
            check_snapshot(before, &fstat(&file)?)?;
            Ok(file)
        }

        fn read_file(&mut self, path: &str) -> ReadResult<Rc<[u8]>> {
            let (dir, before) = self.locate(path)?;
            let mut file = Self::open_file(&dir, path, &before)?;
            let limit = self.remaining.min(FILE_LIMIT);
            if u64::try_from(before.st_size).map_err(|_| Issue::Limit)? > limit {
                return Err(Issue::Limit);
            }
            let mut data = Vec::new();
            file.by_ref()
                .take(limit + 1)
                .read_to_end(&mut data)
                .map_err(|_| Issue::Unreadable)?;
            if data.len() as u64 > limit {
                return Err(Issue::Limit);
            }
            check_snapshot(&before, &fstat(&file)?)?;
            // An atomic replacement changes the directory entry without
            // necessarily changing the descriptor. Check both identities.
            check_snapshot(&before, &self.locate(path).map_err(|_| Issue::Changed)?.1)?;
            if before.st_size != data.len() as i64 {
                return Err(Issue::Changed);
            }
            self.remaining -= data.len() as u64;
            Ok(data.into())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::error::Error;
        use std::fs;

        #[test]
        fn reject_special_file_types_before_opening() -> Result<(), Box<dyn Error>> {
            let socket = std::os::unix::net::UnixStream::pair()?.0;
            assert_eq!(identify(&fstat(&socket)?), Err(Issue::Unsafe));
            let device = statat(CWD, "/dev/null", AtFlags::SYMLINK_NOFOLLOW)?;
            assert_eq!(identify(&device), Err(Issue::Unsafe));
            Ok(())
        }

        #[test]
        fn reject_sealed_directories_during_traversal() -> Result<(), Box<dyn Error>> {
            let ws = tempfile::tempdir()?;
            let root = fs::canonicalize(ws.path())?;
            fs::create_dir_all(root.join("attack/ordinary/subdir"))?;
            fs::write(root.join("attack/ordinary/subdir/proof"), b"abc")?;
            let mut reader =
                ConfinedReadOnlyRoot::open(&root, Path::new("attack")).map_err(|e| e.code())?;
            let path = "attack/ordinary/subdir/proof";
            assert!(reader.read(path).is_ok());
            std::os::unix::fs::symlink("missing", root.join("attack/ordinary/.sealed"))?;
            assert_eq!(reader.read(path), Err(Issue::Unsafe));
            assert!(matches!(reader.list("attack/ordinary"), Err(Issue::Unsafe)));
            fs::write(root.join(".sealed"), b"")?;
            assert_eq!(reader.read("missing"), Err(Issue::Unsafe));
            Ok(())
        }

        #[test]
        fn reject_replacement_and_exhausted_read_budget() -> Result<(), Box<dyn Error>> {
            let ws = tempfile::tempdir()?;
            let root = fs::canonicalize(ws.path())?;
            fs::create_dir(root.join("attack"))?;
            let path = root.join("evidence");
            fs::write(&path, b"abc")?;
            let mut reader =
                ConfinedReadOnlyRoot::open(&root, Path::new("attack")).map_err(|e| e.code())?;
            let (_, before) = reader.locate("evidence").map_err(|e| e.code())?;
            let pinned = File::open(&path)?;
            fs::write(root.join("new"), b"xyz")?;
            fs::rename(root.join("new"), &path)?;
            let (_, after) = reader.locate("evidence").map_err(|e| e.code())?;
            assert_eq!(check_snapshot(&before, &after), Err(Issue::Changed));
            assert_eq!(
                check_snapshot(&fstat(&pinned)?, &after),
                Err(Issue::Changed)
            );
            reader.remaining = 2;
            assert_eq!(reader.read("evidence"), Err(Issue::Limit));
            Ok(())
        }
    }
}
