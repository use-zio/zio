//! Safe tar.gz extraction — the single defense line shared by every
//! consumer that unpacks a tar archive on this host (WP-08 pack install,
//! the P3 zioge archive provider). One rule set, one code path: an entry
//! is validated completely before any byte reaches the filesystem, so
//! the pack cache and the resource mounts cannot drift apart.
//!
//! Rules (mirrored from the original `zio pkg` unpack, now authoritative
//! here): regular files and directories only — symlinks, hardlinks and
//! every other entry type are rejected; paths may not be absolute, carry
//! `.`/`..` segments, backslashes, drive-like characters or control
//! characters, and must be NFC-normalized; every entry must also pass
//! the caller's policy (`allow`); inflated size, entry count and total
//! size are bounded while the stream is read, so a bomb is cut off
//! mid-read rather than after landing. Unix mode bits are preserved for
//! regular files.
//!
//! The gzip framing itself is enforced by the decoder: a stream that is
//! not gzip fails on the first read with a typed format rejection. The
//! caller may also probe the magic bytes up front (the archive provider
//! does, to name the expected format in the rejection).

use std::io::Read;
use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::archive::{MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES};
use crate::error::EvalError;

/// Extraction budgets. The defaults are the frozen archive budgets; the
/// archive provider narrows the total to the contract's `:max-bytes`.
#[derive(Debug, Clone, Copy)]
pub struct TarLimits {
    pub max_entries: usize,
    pub max_entry_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for TarLimits {
    fn default() -> Self {
        TarLimits {
            max_entries: MAX_ENTRIES,
            max_entry_bytes: MAX_ENTRY_BYTES,
            max_total_bytes: MAX_TOTAL_BYTES,
        }
    }
}

/// Validate one tar entry path. UTF-8 by construction of `Path`; NFC is
/// enforced, separators follow the `/` convention, dot segments and
/// escapes are named rejections.
pub fn validate_tar_path(path: &Path, what: &str) -> Result<(), EvalError> {
    let fail = |reason: String| {
        Err(EvalError::invalid_form(format!(
            "archive entry {}: {reason} ({what})",
            path.display()
        )))
    };
    let text = path.to_str().ok_or_else(|| {
        EvalError::invalid_form(format!(
            "archive entry {:?}: path is not UTF-8 ({what})",
            path.to_string_lossy()
        ))
    })?;
    if text.is_empty() {
        return fail("empty path".into());
    }
    if text.chars().nfc().ne(text.chars()) {
        return fail("path is not NFC-normalized".into());
    }
    if text.contains('\\') || text.contains('\0') || text.contains(':') {
        return fail("path separator or drive-like character outside the '/' convention".into());
    }
    if text.as_bytes().iter().any(|b| *b < 0x20) {
        return fail("control character in path".into());
    }
    if path.is_absolute() {
        return fail("absolute path".into());
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::ParentDir => return fail("parent traversal in path".into()),
            Component::CurDir => return fail("dot segment in path".into()),
            other => return fail(format!("unsupported path component {other:?}")),
        }
    }
    Ok(())
}

/// Extract a gzip-compressed tar stream into `staging`. Every entry is
/// validated and checked against `allow` before extraction. Returns the
/// extracted paths in archive order.
///
/// The caller owns the staging directory and its lifecycle (pack install
/// renames it into the cache; the archive provider mounts it and cleans
/// up when the mount is dropped).
pub fn extract_tar_gz(
    reader: impl Read,
    staging: &Path,
    allow: &dyn Fn(&Path) -> Result<(), EvalError>,
    limits: &TarLimits,
    what: &str,
) -> Result<Vec<PathBuf>, EvalError> {
    let gz = flate2::read::GzDecoder::new(reader);
    let mut archive = tar::Archive::new(gz);
    archive.set_preserve_permissions(true);
    let mut extracted = Vec::new();
    let mut total: u64 = 0;
    let mut entries: usize = 0;

    let iterator = archive
        .entries()
        .map_err(|error| EvalError::invalid_form(format!("{what}: archive unreadable: {error}")))?;
    for entry in iterator {
        let mut entry = entry.map_err(|error| {
            EvalError::invalid_form(format!("{what}: archive entry unreadable: {error}"))
        })?;
        entries += 1;
        if entries > limits.max_entries {
            return Err(EvalError::invalid_form(format!(
                "{what}: archive exceeds entry limit {}",
                limits.max_entries
            )));
        }
        let path = entry
            .path()
            .map_err(|error| {
                EvalError::invalid_form(format!("{what}: archive entry path: {error}"))
            })?
            .to_path_buf();
        validate_tar_path(&path, what)?;
        allow(&path)?;
        match entry.header().entry_type() {
            tar::EntryType::Regular => {}
            tar::EntryType::Directory => {
                let target = staging.join(&path);
                std::fs::create_dir_all(&target).map_err(|error| {
                    EvalError::custom(format!(
                        "{what}: cannot create {}: {error}",
                        target.display()
                    ))
                })?;
                continue;
            }
            tar::EntryType::Symlink | tar::EntryType::Link => {
                return Err(EvalError::invalid_form(format!(
                    "{what}: archive entry {} is a link; archives contain plain files only",
                    path.display()
                )));
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "{what}: archive entry {} has unsupported type {other:?}",
                    path.display()
                )));
            }
        }
        let size = entry.header().size().unwrap_or(0);
        if size > limits.max_entry_bytes {
            return Err(EvalError::invalid_form(format!(
                "{what}: archive entry {} inflated size {size} exceeds limit {}",
                path.display(),
                limits.max_entry_bytes
            )));
        }
        total += size;
        if total > limits.max_total_bytes {
            return Err(EvalError::invalid_form(format!(
                "{what}: archive total inflated size {total} exceeds limit {}",
                limits.max_total_bytes
            )));
        }
        let target = staging.join(&path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                EvalError::custom(format!(
                    "{what}: cannot create {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(|error| {
            EvalError::invalid_form(format!("{what}: archive entry {}: {error}", path.display()))
        })?;
        if bytes.len() as u64 > limits.max_entry_bytes {
            return Err(EvalError::invalid_form(format!(
                "{what}: archive entry {} inflated size {} exceeds limit {}",
                path.display(),
                bytes.len(),
                limits.max_entry_bytes
            )));
        }
        std::fs::write(&target, &bytes).map_err(|error| {
            EvalError::custom(format!(
                "{what}: cannot write {}: {error}",
                target.display()
            ))
        })?;
        // Preserve the archive's mode bits: a launcher entry is only a
        // launcher if it stays executable.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = entry.header().mode().unwrap_or(0o644) & 0o7777;
            let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode));
        }
        extracted.push(path);
    }
    Ok(extracted)
}

/// Read a gzip-compressed tar stream into an in-memory map of entry
/// path → bytes, under the SAME path validation and limits as
/// [`extract_tar_gz`] (regular files only; links and exotic types are
/// rejected by name). For callers that execute archive bytes: one
/// verified immutable snapshot goes in, and nothing re-reads the disk
/// afterward — the map is the whole package surface.
pub fn read_tar_gz_map(
    reader: impl Read,
    limits: &TarLimits,
    what: &str,
) -> Result<std::collections::BTreeMap<PathBuf, Vec<u8>>, EvalError> {
    let gz = flate2::read::GzDecoder::new(reader);
    let mut archive = tar::Archive::new(gz);
    let mut files: std::collections::BTreeMap<PathBuf, Vec<u8>> = std::collections::BTreeMap::new();
    let mut total: u64 = 0;
    let mut entries: usize = 0;
    let iterator = archive
        .entries()
        .map_err(|error| EvalError::invalid_form(format!("{what}: archive unreadable: {error}")))?;
    for entry in iterator {
        let mut entry = entry.map_err(|error| {
            EvalError::invalid_form(format!("{what}: archive entry unreadable: {error}"))
        })?;
        entries += 1;
        if entries > limits.max_entries {
            return Err(EvalError::invalid_form(format!(
                "{what}: archive exceeds entry limit {}",
                limits.max_entries
            )));
        }
        let path = entry
            .path()
            .map_err(|error| {
                EvalError::invalid_form(format!("{what}: archive entry path: {error}"))
            })?
            .to_path_buf();
        validate_tar_path(&path, what)?;
        match entry.header().entry_type() {
            tar::EntryType::Regular => {}
            tar::EntryType::Directory => continue,
            tar::EntryType::Symlink | tar::EntryType::Link => {
                return Err(EvalError::invalid_form(format!(
                    "{what}: archive entry {} is a link; archives contain plain files only",
                    path.display()
                )));
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "{what}: archive entry {} has unsupported type {other:?}",
                    path.display()
                )));
            }
        }
        let size = entry.header().size().unwrap_or(0);
        if size > limits.max_entry_bytes {
            return Err(EvalError::invalid_form(format!(
                "{what}: archive entry {} inflated size {size} exceeds limit {}",
                path.display(),
                limits.max_entry_bytes
            )));
        }
        total += size;
        if total > limits.max_total_bytes {
            return Err(EvalError::invalid_form(format!(
                "{what}: archive total inflated size {total} exceeds limit {}",
                limits.max_total_bytes
            )));
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(|error| {
            EvalError::invalid_form(format!("{what}: archive entry {}: {error}", path.display()))
        })?;
        if bytes.len() as u64 > limits.max_entry_bytes {
            return Err(EvalError::invalid_form(format!(
                "{what}: archive entry {} inflated size {} exceeds limit {}",
                path.display(),
                bytes.len(),
                limits.max_entry_bytes
            )));
        }
        files.insert(path, bytes);
    }
    Ok(files)
}

/// The gzip magic bytes, for callers that name the expected format in
/// their rejection before handing the stream to [`extract_tar_gz`].
pub const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
