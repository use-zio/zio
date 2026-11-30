//! Directory descriptors, not a check-then-open pathname, carry authority.
use crate::HostPolicy;
use std::path::{Component, Path, PathBuf};
use zio_core::error::EvalError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EntryKind {
    File,
    Directory,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct EntryStat {
    pub kind: EntryKind,
    pub size: i64,
    pub modified_ms: Option<i64>,
}

pub(super) fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(HEX[(byte >> 4) as usize] as char);
        text.push(HEX[(byte & 15) as usize] as char);
    }
    text
}

// ── Unix capability backend (openat / fstatat / O_NOFOLLOW) ──────

#[cfg(unix)]
mod imp {
    use super::*;
    use std::ffi::{CStr, CString, OsStr};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::sync::Arc;

    fn io_error(operation: &str, error: std::io::Error) -> EvalError {
        let class = match error.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR | libc::EACCES | libc::EPERM) => "capability-denied",
            Some(libc::ENOENT) => "artifact-unavailable",
            _ => "backend-failed",
        };
        EvalError::custom(format!("{class}: {operation}: {error}"))
    }

    pub(in super::super) fn os_error(operation: &str) -> EvalError {
        io_error(operation, std::io::Error::last_os_error())
    }

    pub(in super::super) fn cstring(name: &OsStr) -> Result<CString, EvalError> {
        CString::new(name.as_bytes())
            .map_err(|_| EvalError::custom("invalid-input: path contains NUL"))
    }

    pub(in super::super) fn open_at(
        parent: &File,
        name: &CStr,
        flags: i32,
    ) -> Result<File, EvalError> {
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o600,
            )
        };
        if fd < 0 {
            Err(os_error("open authorized path"))
        } else {
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    }

    fn open_absolute_directory(path: &Path) -> Result<File, EvalError> {
        let fd = unsafe {
            libc::open(
                c"/".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(os_error("open filesystem root"));
        }
        let mut directory = unsafe { File::from_raw_fd(fd) };
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    directory = open_at(
                        &directory,
                        &cstring(name)?,
                        libc::O_RDONLY | libc::O_DIRECTORY,
                    )?
                }
                _ => {
                    return Err(EvalError::custom(
                        "invalid-input: capability root must be an absolute canonical directory",
                    ));
                }
            }
        }
        Ok(directory)
    }

    struct Root {
        path: PathBuf,
        /// The canonicalized spelling of `path` — the same directory under a
        /// name the OS may hand back instead (`/tmp` vs `/private/tmp`).
        canonical: PathBuf,
        directory: Arc<File>,
        writable: bool,
    }

    pub(in super::super) struct Authority {
        roots: Vec<Root>,
        cwd: PathBuf,
    }

    pub(in super::super) struct Entry {
        pub directory: File,
        pub name: CString,
        pub path: PathBuf,
    }

    impl Entry {
        pub fn is_root(&self) -> bool {
            self.name.to_bytes() == b"."
        }

        pub fn open(&self, flags: i32) -> Result<File, EvalError> {
            open_at(&self.directory, &self.name, flags)
        }

        pub fn unix_stat(&self) -> Result<Option<libc::stat>, EvalError> {
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(
                    self.directory.as_raw_fd(),
                    self.name.as_ptr(),
                    &mut stat,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } < 0
            {
                let error = std::io::Error::last_os_error();
                return if error.raw_os_error() == Some(libc::ENOENT) {
                    Ok(None)
                } else {
                    Err(io_error("stat authorized path", error))
                };
            }
            if stat.st_mode & libc::S_IFMT == libc::S_IFLNK {
                return Err(EvalError::custom("capability-denied: symbolic-link target"));
            }
            Ok(Some(stat))
        }

        pub fn metadata(&self) -> Result<Option<EntryStat>, EvalError> {
            let Some(stat) = self.unix_stat()? else {
                return Ok(None);
            };
            let kind = match stat.st_mode & libc::S_IFMT {
                libc::S_IFREG => EntryKind::File,
                libc::S_IFDIR => EntryKind::Directory,
                _ => EntryKind::Other,
            };
            let modified_ms = stat
                .st_mtime
                .checked_mul(1000)
                .and_then(|n| n.checked_add(stat.st_mtime_nsec / 1_000_000));
            Ok(Some(EntryStat {
                kind,
                size: stat.st_size,
                modified_ms,
            }))
        }

        pub fn remove(&self, sync: bool) -> Result<bool, EvalError> {
            let Some(stat) = self.unix_stat()? else {
                return Ok(false);
            };
            let flags = if stat.st_mode & libc::S_IFMT == libc::S_IFDIR {
                libc::AT_REMOVEDIR
            } else {
                0
            };
            if unsafe { libc::unlinkat(self.directory.as_raw_fd(), self.name.as_ptr(), flags) } < 0
            {
                return Err(os_error("remove authorized path"));
            }
            if sync {
                self.directory
                    .sync_all()
                    .map_err(|e| io_error("fsync removed entry directory", e))?;
            }
            Ok(true)
        }
    }

    impl Authority {
        pub fn capture(policy: &HostPolicy) -> Result<Self, EvalError> {
            let mut roots = Vec::new();
            for (paths, writable) in [(&policy.read_roots, false), (&policy.write_roots, true)] {
                for path in paths {
                    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                    roots.push(Root {
                        path: path.clone(),
                        canonical: canonical.clone(),
                        directory: Arc::new(open_absolute_directory(&canonical)?),
                        writable,
                    });
                }
            }
            roots.sort_by_key(|r| std::cmp::Reverse((r.path.components().count(), r.writable)));
            Ok(Self {
                roots,
                cwd: std::env::current_dir().map_err(|e| io_error("capture cwd", e))?,
            })
        }

        pub fn absolute(&self, path: &Path) -> Result<PathBuf, EvalError> {
            let joined = if path.is_absolute() {
                path.to_path_buf()
            } else {
                self.cwd.join(path)
            };
            let mut result = PathBuf::new();
            for component in joined.components() {
                match component {
                    Component::RootDir | Component::Normal(_) => result.push(component.as_os_str()),
                    Component::CurDir => {}
                    _ => {
                        return Err(EvalError::custom(
                            "capability-denied: parent traversal is not allowed",
                        ));
                    }
                }
            }
            Ok(result)
        }

        fn covering_root<'a>(&'a self, path: &Path, write: bool) -> Option<&'a Root> {
            self.roots.iter().find(|r| {
                (!write || r.writable)
                    && (path.starts_with(&r.path) || path.starts_with(&r.canonical))
            })
        }

        pub fn writable(&self, path: &Path) -> Result<bool, EvalError> {
            let path = self.absolute(path)?;
            Ok(self.covering_root(&path, true).is_some())
        }

        pub fn entry(
            &self,
            path: &Path,
            write: bool,
            create_parents: bool,
        ) -> Result<Entry, EvalError> {
            let path = self.absolute(path)?;
            let root = self.covering_root(&path, write).ok_or_else(|| {
                EvalError::custom(format!(
                    "capability-denied: {} {}",
                    if write { "write" } else { "read" },
                    path.display()
                ))
            })?;
            let relative = path
                .strip_prefix(&root.path)
                .or_else(|_| path.strip_prefix(&root.canonical))
                .map_err(|_| EvalError::custom("capability-denied: foreign root"))?;
            let mut directory = root
                .directory
                .try_clone()
                .map_err(|e| io_error("duplicate capability directory", e))?;
            let components: Vec<_> = relative.components().collect();
            if components.is_empty() {
                return Ok(Entry {
                    directory,
                    name: CString::new(".").unwrap(),
                    path,
                });
            }
            for component in &components[..components.len() - 1] {
                let Component::Normal(name) = component else {
                    return Err(EvalError::custom(
                        "capability-denied: invalid path component",
                    ));
                };
                let name = cstring(name)?;
                if create_parents {
                    if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o700) } < 0
                        && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST)
                    {
                        return Err(os_error("create authorized parent"));
                    }
                    directory
                        .sync_all()
                        .map_err(|e| io_error("fsync parent directory", e))?;
                }
                directory = open_at(&directory, &name, libc::O_RDONLY | libc::O_DIRECTORY)?;
            }
            let Component::Normal(name) = components[components.len() - 1] else {
                return Err(EvalError::custom("capability-denied: invalid filename"));
            };
            Ok(Entry {
                directory,
                name: cstring(name)?,
                path,
            })
        }

        pub fn read(&self, path: &Path) -> Result<Vec<u8>, EvalError> {
            let entry = self.entry(path, false, false)?;
            let mut file = entry.open(libc::O_RDONLY | libc::O_NONBLOCK)?;
            if !file
                .metadata()
                .map_err(|e| io_error("stat input", e))?
                .is_file()
            {
                return Err(EvalError::custom("invalid-input: expected regular file"));
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)
                .map_err(|e| io_error("read bytes", e))?;
            Ok(bytes)
        }

        pub fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<(), EvalError> {
            let entry = self.entry(path, true, true)?;
            if entry.is_root() {
                return Err(EvalError::custom(
                    "invalid-input: cannot replace capability root",
                ));
            }
            if entry.metadata()?.is_some_and(|s| s.kind != EntryKind::File) {
                return Err(EvalError::custom(
                    "invalid-input: atomic target must be a regular file",
                ));
            }
            let mut random = [0u8; 16];
            random_fill(&mut random)?;
            let name = CString::new(format!(".zio-atomic-{}", hex(&random))).unwrap();
            let result = (|| {
                let mut file = open_at(
                    &entry.directory,
                    &name,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                )?;
                file.write_all(bytes)
                    .map_err(|e| io_error("write temporary bytes", e))?;
                file.sync_all()
                    .map_err(|e| io_error("fsync temporary bytes", e))?;
                if unsafe {
                    libc::renameat(
                        entry.directory.as_raw_fd(),
                        name.as_ptr(),
                        entry.directory.as_raw_fd(),
                        entry.name.as_ptr(),
                    )
                } < 0
                {
                    return Err(os_error("commit atomic bytes"));
                }
                entry
                    .directory
                    .sync_all()
                    .map_err(|e| io_error("fsync atomic directory", e))
            })();
            if result.is_err() {
                unsafe {
                    libc::unlinkat(entry.directory.as_raw_fd(), name.as_ptr(), 0);
                }
            }
            result
        }

        pub fn mkdir(&self, path: &Path) -> Result<(), EvalError> {
            let entry = self.entry(path, true, true)?;
            if unsafe { libc::mkdirat(entry.directory.as_raw_fd(), entry.name.as_ptr(), 0o700) } < 0
                && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST)
            {
                return Err(os_error("mkdir"));
            }
            entry
                .open(libc::O_RDONLY | libc::O_DIRECTORY)?
                .sync_all()
                .map_err(|e| io_error("fsync created directory", e))?;
            entry
                .directory
                .sync_all()
                .map_err(|e| io_error("fsync mkdir parent", e))
        }

        pub fn list(&self, path: &Path) -> Result<Vec<String>, EvalError> {
            let entry = self.entry(path, false, false)?;
            let directory = entry.open(libc::O_RDONLY | libc::O_DIRECTORY)?;
            let fd = unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
            if fd < 0 {
                return Err(os_error("duplicate listing directory"));
            }
            let stream = unsafe { libc::fdopendir(fd) };
            if stream.is_null() {
                unsafe {
                    libc::close(fd);
                }
                return Err(os_error("list directory"));
            }
            let mut names = Vec::new();
            let result = loop {
                clear_errno();
                let item = unsafe { libc::readdir(stream) };
                if item.is_null() {
                    break if std::io::Error::last_os_error().raw_os_error() == Some(0) {
                        Ok(())
                    } else {
                        Err(os_error("read directory entry"))
                    };
                }
                let bytes = unsafe { CStr::from_ptr((*item).d_name.as_ptr()) }.to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                match std::str::from_utf8(bytes) {
                    Ok(name) => names.push(name.to_owned()),
                    Err(_) => {
                        break Err(EvalError::custom(
                            "invalid-input: directory entry is not UTF-8",
                        ));
                    }
                }
            };
            unsafe {
                libc::closedir(stream);
            }
            result?;
            names.sort();
            Ok(names)
        }

        pub fn rename(&self, from: &Path, to: &Path) -> Result<(), EvalError> {
            let from = self.entry(from, true, false)?;
            let to = self.entry(to, true, false)?;
            if from.is_root() || to.is_root() {
                return Err(EvalError::custom(
                    "capability-denied: cannot rename capability root",
                ));
            }
            from.metadata()?
                .ok_or_else(|| EvalError::custom("artifact-unavailable: rename source"))?;
            to.metadata()?;
            if unsafe {
                libc::renameat(
                    from.directory.as_raw_fd(),
                    from.name.as_ptr(),
                    to.directory.as_raw_fd(),
                    to.name.as_ptr(),
                )
            } < 0
            {
                return Err(os_error("rename"));
            }
            from.directory
                .sync_all()
                .map_err(|e| io_error("fsync rename source", e))?;
            to.directory
                .sync_all()
                .map_err(|e| io_error("fsync rename destination", e))
        }

        pub fn canonical(&self, path: &Path) -> Result<PathBuf, EvalError> {
            let entry = self.entry(path, false, false)?;
            #[cfg(target_os = "macos")]
            {
                std::fs::canonicalize(&entry.path).map_err(|e| io_error("canonical path", e))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let file = entry.open(libc::O_PATH)?;
                let resolved = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
                    .map_err(|e| io_error("canonical descriptor path", e))?;
                Ok(resolved)
            }
        }

        pub fn temporary(&self) -> Result<Entry, EvalError> {
            let root = self.roots.iter().find(|r| r.writable).ok_or_else(|| {
                EvalError::custom("capability-denied: no writable temporary root")
            })?;
            let mut random = [0u8; 16];
            random_fill(&mut random)?;
            self.entry(
                &root.path.join(format!(".zio-sqlite-{}", hex(&random))),
                true,
                false,
            )
        }
    }

    pub(in super::super) fn random_fill(mut bytes: &mut [u8]) -> Result<(), EvalError> {
        #[cfg(target_os = "macos")]
        {
            while !bytes.is_empty() {
                let take = bytes.len().min(256);
                if unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), take) } != 0 {
                    return Err(os_error("CSPRNG"));
                }
                bytes = &mut bytes[take..];
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            while !bytes.is_empty() {
                let count = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
                if count < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(os_error("CSPRNG"));
                }
                if count == 0 {
                    return Err(EvalError::custom(
                        "backend-failed: CSPRNG returned no bytes",
                    ));
                }
                bytes = &mut bytes[count as usize..];
            }
            Ok(())
        }
    }

    fn clear_errno() {
        #[cfg(target_os = "macos")]
        unsafe {
            *libc::__error() = 0;
        }
        #[cfg(not(target_os = "macos"))]
        unsafe {
            *libc::__errno_location() = 0;
        }
    }
}

// ── Non-Unix (Windows) capability backend ────────────────────────

#[cfg(not(unix))]
mod imp {
    use super::*;
    use std::collections::hash_map::RandomState;
    use std::fs::OpenOptions;
    use std::hash::{BuildHasher, Hasher};
    use std::io::Write;
    use std::time::UNIX_EPOCH;

    fn io_error(operation: &str, error: std::io::Error) -> EvalError {
        let class = match error.kind() {
            std::io::ErrorKind::PermissionDenied => "capability-denied",
            std::io::ErrorKind::NotFound => "artifact-unavailable",
            _ => "backend-failed",
        };
        EvalError::custom(format!("{class}: {operation}: {error}"))
    }

    struct Root {
        path: PathBuf,
        canonical: PathBuf,
        writable: bool,
    }

    pub(in super::super) struct Authority {
        roots: Vec<Root>,
        cwd: PathBuf,
    }

    pub(in super::super) struct Entry {
        pub path: PathBuf,
        root: bool,
    }

    fn check_not_symlink(path: &Path) -> Result<Option<std::fs::Metadata>, EvalError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(EvalError::custom("capability-denied: symbolic-link target"));
                }
                Ok(Some(meta))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error("stat authorized path", error)),
        }
    }

    impl Entry {
        pub fn is_root(&self) -> bool {
            self.root
        }

        pub fn metadata(&self) -> Result<Option<EntryStat>, EvalError> {
            let Some(meta) = check_not_symlink(&self.path)? else {
                return Ok(None);
            };
            let kind = if meta.is_file() {
                EntryKind::File
            } else if meta.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::Other
            };
            let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_millis()).ok());
            Ok(Some(EntryStat {
                kind,
                size,
                modified_ms,
            }))
        }

        pub fn remove(&self, _sync: bool) -> Result<bool, EvalError> {
            let Some(stat) = self.metadata()? else {
                return Ok(false);
            };
            let result = if stat.kind == EntryKind::Directory {
                std::fs::remove_dir(&self.path)
            } else {
                std::fs::remove_file(&self.path)
            };
            result
                .map(|()| true)
                .map_err(|e| io_error("remove authorized path", e))
        }
    }

    impl Authority {
        pub fn capture(policy: &HostPolicy) -> Result<Self, EvalError> {
            let mut roots = Vec::new();
            for (paths, writable) in [(&policy.read_roots, false), (&policy.write_roots, true)] {
                for path in paths {
                    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                    let meta = std::fs::symlink_metadata(&canonical)
                        .map_err(|e| io_error("open authorized path", e))?;
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(EvalError::custom(
                            "invalid-input: capability root must be an absolute canonical directory",
                        ));
                    }
                    roots.push(Root {
                        path: path.clone(),
                        canonical,
                        writable,
                    });
                }
            }
            roots.sort_by_key(|r| std::cmp::Reverse((r.path.components().count(), r.writable)));
            Ok(Self {
                roots,
                cwd: std::env::current_dir().map_err(|e| io_error("capture cwd", e))?,
            })
        }

        pub fn absolute(&self, path: &Path) -> Result<PathBuf, EvalError> {
            let joined = if path.is_absolute() {
                path.to_path_buf()
            } else {
                self.cwd.join(path)
            };
            let mut result = PathBuf::new();
            for component in joined.components() {
                match component {
                    Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                        result.push(component.as_os_str())
                    }
                    Component::CurDir => {}
                    Component::ParentDir => {
                        return Err(EvalError::custom(
                            "capability-denied: parent traversal is not allowed",
                        ));
                    }
                }
            }
            Ok(result)
        }

        fn covering_root<'a>(&'a self, path: &Path, write: bool) -> Option<&'a Root> {
            self.roots.iter().find(|r| {
                (!write || r.writable)
                    && (path.starts_with(&r.path) || path.starts_with(&r.canonical))
            })
        }

        pub fn writable(&self, path: &Path) -> Result<bool, EvalError> {
            let path = self.absolute(path)?;
            Ok(self.covering_root(&path, true).is_some())
        }

        pub fn entry(
            &self,
            path: &Path,
            write: bool,
            create_parents: bool,
        ) -> Result<Entry, EvalError> {
            let path = self.absolute(path)?;
            let root = self.covering_root(&path, write).ok_or_else(|| {
                EvalError::custom(format!(
                    "capability-denied: {} {}",
                    if write { "write" } else { "read" },
                    path.display()
                ))
            })?;
            let relative = path
                .strip_prefix(&root.path)
                .or_else(|_| path.strip_prefix(&root.canonical))
                .map_err(|_| EvalError::custom("capability-denied: foreign root"))?;
            let components: Vec<_> = relative.components().collect();
            if components.is_empty() {
                check_not_symlink(&root.canonical)?;
                return Ok(Entry {
                    path: root.canonical.clone(),
                    root: true,
                });
            }
            let mut current = root.canonical.clone();
            check_not_symlink(&current)?;
            for component in &components[..components.len() - 1] {
                let Component::Normal(name) = component else {
                    return Err(EvalError::custom(
                        "capability-denied: invalid path component",
                    ));
                };
                current.push(name);
                match check_not_symlink(&current)? {
                    Some(meta) if meta.is_dir() => {}
                    Some(_) => {
                        return Err(EvalError::custom(
                            "capability-denied: parent path is not a directory",
                        ));
                    }
                    None if create_parents => {
                        std::fs::create_dir(&current)
                            .map_err(|e| io_error("create authorized parent", e))?;
                    }
                    None => {
                        return Err(EvalError::custom(
                            "artifact-unavailable: parent directory does not exist",
                        ));
                    }
                }
            }
            let Component::Normal(name) = components[components.len() - 1] else {
                return Err(EvalError::custom("capability-denied: invalid filename"));
            };
            current.push(name);
            Ok(Entry {
                path: current,
                root: false,
            })
        }

        pub fn read(&self, path: &Path) -> Result<Vec<u8>, EvalError> {
            let entry = self.entry(path, false, false)?;
            let Some(stat) = entry.metadata()? else {
                return Err(EvalError::custom(format!(
                    "artifact-unavailable: {}",
                    entry.path.display()
                )));
            };
            if stat.kind != EntryKind::File {
                return Err(EvalError::custom("invalid-input: expected regular file"));
            }
            std::fs::read(&entry.path).map_err(|e| io_error("read bytes", e))
        }

        pub fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<(), EvalError> {
            let entry = self.entry(path, true, true)?;
            if entry.is_root() {
                return Err(EvalError::custom(
                    "invalid-input: cannot replace capability root",
                ));
            }
            if entry.metadata()?.is_some_and(|s| s.kind != EntryKind::File) {
                return Err(EvalError::custom(
                    "invalid-input: atomic target must be a regular file",
                ));
            }
            let parent = entry.path.parent().ok_or_else(|| {
                EvalError::custom("invalid-input: target path has no parent directory")
            })?;
            let mut random = [0u8; 16];
            random_fill(&mut random)?;
            let temp = parent.join(format!(".zio-atomic-{}", hex(&random)));
            let result = (|| {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temp)
                    .map_err(|e| io_error("open temporary bytes", e))?;
                file.write_all(bytes)
                    .map_err(|e| io_error("write temporary bytes", e))?;
                file.sync_all()
                    .map_err(|e| io_error("fsync temporary bytes", e))?;
                drop(file);
                std::fs::rename(&temp, &entry.path).map_err(|e| io_error("commit atomic bytes", e))
            })();
            if result.is_err() {
                let _ = std::fs::remove_file(&temp);
            }
            result
        }

        pub fn mkdir(&self, path: &Path) -> Result<(), EvalError> {
            let entry = self.entry(path, true, true)?;
            if let Some(stat) = entry.metadata()? {
                if stat.kind == EntryKind::Directory {
                    return Ok(());
                }
                return Err(EvalError::custom(
                    "capability-denied: path exists and is not a directory",
                ));
            }
            std::fs::create_dir(&entry.path).map_err(|e| io_error("mkdir", e))
        }

        pub fn list(&self, path: &Path) -> Result<Vec<String>, EvalError> {
            let entry = self.entry(path, false, false)?;
            let Some(stat) = entry.metadata()? else {
                return Err(EvalError::custom(format!(
                    "artifact-unavailable: {}",
                    entry.path.display()
                )));
            };
            if stat.kind != EntryKind::Directory {
                return Err(EvalError::custom("capability-denied: expected directory"));
            }
            let mut names = Vec::new();
            for item in std::fs::read_dir(&entry.path).map_err(|e| io_error("list directory", e))? {
                let item = item.map_err(|e| io_error("read directory entry", e))?;
                let name = item.file_name().into_string().map_err(|_| {
                    EvalError::custom("invalid-input: directory entry is not UTF-8")
                })?;
                names.push(name);
            }
            names.sort();
            Ok(names)
        }

        pub fn rename(&self, from: &Path, to: &Path) -> Result<(), EvalError> {
            let from = self.entry(from, true, false)?;
            let to = self.entry(to, true, false)?;
            if from.is_root() || to.is_root() {
                return Err(EvalError::custom(
                    "capability-denied: cannot rename capability root",
                ));
            }
            from.metadata()?
                .ok_or_else(|| EvalError::custom("artifact-unavailable: rename source"))?;
            to.metadata()?;
            std::fs::rename(&from.path, &to.path).map_err(|e| io_error("rename", e))
        }

        pub fn canonical(&self, path: &Path) -> Result<PathBuf, EvalError> {
            let entry = self.entry(path, false, false)?;
            entry.metadata()?;
            std::fs::canonicalize(&entry.path).map_err(|e| io_error("canonical path", e))
        }
    }

    pub(in super::super) fn random_fill(bytes: &mut [u8]) -> Result<(), EvalError> {
        let mut offset = 0usize;
        let mut counter = 0u64;
        while offset < bytes.len() {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(counter);
            let word = hasher.finish().to_le_bytes();
            let take = (bytes.len() - offset).min(word.len());
            bytes[offset..offset + take].copy_from_slice(&word[..take]);
            offset += take;
            counter += 1;
        }
        Ok(())
    }
}

pub(super) use imp::*;
