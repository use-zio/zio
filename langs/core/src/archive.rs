//! Deterministic ZIP container for zioge products (ADR-045). The container
//! is the boundary every consumer reads through: entry names follow the
//! frozen path rules (UTF-8, NFC, case-sensitive, `/` separators), methods
//! are stored or deflate only, timestamps are fixed so the same entries
//! produce byte-identical archives, and every read passes the per-entry
//! budgets — an entry's inflated size, its compression ratio and the
//! archive's entry count are all bounded before any byte reaches a caller.
//!
//! This is a mechanism, not a policy: nothing here decides which entries
//! belong in a product; that is the zioge manifest's job.

#[cfg(feature = "archive")]
use std::io::{Read, Write};

use unicode_normalization::UnicodeNormalization;
#[cfg(feature = "archive")]
use zip::write::SimpleFileOptions;
#[cfg(feature = "archive")]
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::error::EvalError;

/// Largest entry count an archive may carry.
pub const MAX_ENTRIES: usize = 100_000;
/// Largest inflated size of a single entry.
pub const MAX_ENTRY_BYTES: u64 = 512 << 20;
/// Largest total inflated size across all entries.
pub const MAX_TOTAL_BYTES: u64 = 1 << 30;
/// Largest accepted ratio between inflated and stored bytes. A tiny
/// compressed entry claiming gigabytes is a bomb, not a resource.
pub const MAX_COMPRESSION_RATIO: u64 = 100;

/// Entry names reserved for the zioge container layout; applications add
/// resources anywhere else (ADR-045 归档布局).
pub const RESERVED_NAMES: &[&str] = &["manifest.zio"];
pub const RESERVED_PREFIXES: &[&str] = &["snapshot/", "hooks/"];

/// Fixed timestamp for every written entry — provenance comes from the
/// manifest's explicit build inputs, never from the packing clock.
#[cfg(feature = "archive")]
const FIXED_TIME: DateTime = DateTime::DEFAULT;

#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    pub name: String,
    pub bytes: Vec<u8>,
}

impl ArchiveEntry {
    pub fn new(name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        ArchiveEntry {
            name: name.into(),
            bytes: bytes.into(),
        }
    }
}

/// Read-side budgets; `Default` mirrors the frozen limits, contracts use
/// tighter values by construction.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveLimits {
    pub max_entries: usize,
    pub max_entry_bytes: u64,
    pub max_total_bytes: u64,
    pub max_compression_ratio: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        ArchiveLimits {
            max_entries: MAX_ENTRIES,
            max_entry_bytes: MAX_ENTRY_BYTES,
            max_total_bytes: MAX_TOTAL_BYTES,
            max_compression_ratio: MAX_COMPRESSION_RATIO,
        }
    }
}

/// Validate one entry name against the frozen path rules: UTF-8 by
/// construction, NFC comparison, case-sensitive, `/` separators, no
/// absolute paths, no `..`, no empty or drive-like segments.
pub fn validate_entry_name(name: &str, what: &str) -> Result<(), EvalError> {
    let fail = |reason: String| {
        Err(EvalError::invalid_form(format!(
            "archive entry {name:?}: {reason} ({what})"
        )))
    };
    if name.is_empty() {
        return fail("empty name".into());
    }
    if name.chars().nfc().ne(name.chars()) {
        return fail("name is not NFC-normalized".into());
    }
    if name.starts_with('/') {
        return fail("absolute path".into());
    }
    if name.contains('\\') || name.contains('\0') || name.contains(':') {
        return fail("path separator or drive-like character outside the '/' convention".into());
    }
    if name.as_bytes().iter().any(|b| *b < 0x20) {
        return fail("control character in name".into());
    }
    if name.ends_with('/') {
        return fail("directory placeholder name".into());
    }
    for segment in name.split('/') {
        if segment.is_empty() {
            return fail("empty path segment".into());
        }
        if segment == "." || segment == ".." {
            return fail("dot segment in path".into());
        }
    }
    if RESERVED_NAMES.contains(&name) || RESERVED_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return fail(format!(
            "reserved name or prefix (reserved: {RESERVED_NAMES:?}, prefixes: {RESERVED_PREFIXES:?})"
        ));
    }
    Ok(())
}

/// Deterministic archive writer: entries are stored in name order with a
/// fixed timestamp and stored/deflate methods only.
#[derive(Default)]
pub struct ArchiveBuilder {
    entries: Vec<ArchiveEntry>,
    total_bytes: u64,
}

impl ArchiveBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an entry after name validation. Duplicate raw names and NFC
    /// collisions are both rejected — a container that reads two ways is
    /// not a container.
    pub fn add(&mut self, entry: ArchiveEntry, what: &str) -> Result<(), EvalError> {
        validate_entry_name(&entry.name, what)?;
        if self.entries.len() >= MAX_ENTRIES {
            return Err(EvalError::invalid_form(format!(
                "archive exceeds entry limit {MAX_ENTRIES} ({what})"
            )));
        }
        if entry.bytes.len() as u64 > MAX_ENTRY_BYTES {
            return Err(EvalError::invalid_form(format!(
                "entry {:?} exceeds byte limit {} ({what})",
                entry.name, MAX_ENTRY_BYTES
            )));
        }
        let nfc: String = entry.name.nfc().collect();
        if self.entries.iter().any(|e| e.name.nfc().eq(nfc.chars())) {
            return Err(EvalError::invalid_form(format!(
                "archive entry {:?} collides with an existing entry under NFC ({what})",
                entry.name
            )));
        }
        self.total_bytes += entry.bytes.len() as u64;
        if self.total_bytes > MAX_TOTAL_BYTES {
            return Err(EvalError::invalid_form(format!(
                "archive exceeds total byte limit {MAX_TOTAL_BYTES} ({what})"
            )));
        }
        self.entries.push(entry);
        Ok(())
    }

    /// Write the container: name-sorted, fixed timestamp, deflate for
    /// compressible payloads, stored for tiny or incompressible ones.
    pub fn finish(self, what: &str) -> Result<Vec<u8>, EvalError> {
        write_archive(&self.entries, what)
    }
}

/// Write `entries` into one deterministic container. Entries must already
/// carry valid, collision-free names — the zioge layer validates them with
/// [`validate_entry_name`] before calling; `ArchiveBuilder` does it per
/// entry for application resources.
#[cfg(feature = "archive")]
pub fn write_archive(entries: &[ArchiveEntry], what: &str) -> Result<Vec<u8>, EvalError> {
    let mut entries = entries.to_vec();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = ZipWriter::new(cursor);
    for entry in &entries {
        let options = SimpleFileOptions::default()
            .last_modified_time(FIXED_TIME)
            .compression_method(compression_for(entry.bytes.len()))
            .large_file(true);
        writer
            .start_file(entry.name.as_str(), options)
            .map_err(|error| {
                EvalError::invalid_form(format!(
                    "archive write failed for {:?}: {error} ({what})",
                    entry.name
                ))
            })?;
        writer.write_all(&entry.bytes).map_err(|error| {
            EvalError::invalid_form(format!(
                "archive write failed for {:?}: {error} ({what})",
                entry.name
            ))
        })?;
    }
    writer
        .finish()
        .map_err(|error| {
            EvalError::invalid_form(format!("archive finalize failed: {error} ({what})"))
        })
        .map(|mut cursor| {
            cursor.set_position(0);
            cursor.into_inner()
        })
}

#[cfg(not(feature = "archive"))]
pub fn write_archive(_entries: &[ArchiveEntry], what: &str) -> Result<Vec<u8>, EvalError> {
    Err(EvalError::invalid_form(format!(
        "archive ZIP support requires the `archive` Cargo feature ({what})"
    )))
}

#[cfg(feature = "archive")]
fn compression_for(size: usize) -> CompressionMethod {
    if size < 32 {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    }
}

/// Validated archive reader: opens bounded, refuses unknown methods,
/// symlinks and oversized entries, then serves entries by name on demand.
#[cfg(feature = "archive")]
#[derive(Debug)]
pub struct ArchiveReader {
    archive: ZipArchive<std::io::Cursor<Vec<u8>>>,
    limits: ArchiveLimits,
}

#[cfg(feature = "archive")]
impl ArchiveReader {
    pub fn open(bytes: Vec<u8>, what: &str) -> Result<Self, EvalError> {
        Self::open_with_limits(bytes, ArchiveLimits::default(), what)
    }

    pub fn open_with_limits(
        bytes: Vec<u8>,
        limits: ArchiveLimits,
        what: &str,
    ) -> Result<Self, EvalError> {
        let cursor = std::io::Cursor::new(bytes);
        let archive = ZipArchive::new(cursor).map_err(|error| {
            EvalError::invalid_form(format!("malformed archive: {error} ({what})"))
        })?;
        if archive.len() > limits.max_entries {
            return Err(EvalError::invalid_form(format!(
                "archive exceeds entry limit {}: {} entries ({what})",
                limits.max_entries,
                archive.len()
            )));
        }
        let mut reader = ArchiveReader { archive, limits };
        reader.validate_entries(what)?;
        Ok(reader)
    }

    /// Structural pass over every entry: known compression method only,
    /// no symlink/hardlink, inflated size and ratio within budget, and
    /// no raw or NFC-colliding duplicate names. The walk is over
    /// metadata; entry bytes are inflated on demand.
    fn validate_entries(&mut self, what: &str) -> Result<(), EvalError> {
        let mut total: u64 = 0;
        let mut seen: Vec<String> = Vec::with_capacity(self.archive.len());
        for index in 0..self.archive.len() {
            let file = self.archive.by_index_raw(index).map_err(|error| {
                EvalError::invalid_form(format!("archive entry {index}: {error} ({what})"))
            })?;
            // zip 9 made the decoded name fallible: a byte name that is
            // not valid in the entry's encoding is malformed input, not
            // something to paper over with a lossy replacement.
            let name = file
                .name()
                .map_err(|error| {
                    EvalError::invalid_form(format!("archive entry {index}: {error} ({what})"))
                })?
                .into_owned();
            let path = format!("{what} entry {name:?}");
            match file.compression() {
                CompressionMethod::Stored | CompressionMethod::Deflated => {}
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "{path}: unsupported compression method {other:?} (allowed: stored, deflate)"
                    )));
                }
            }
            if let Some(mode) = file.unix_mode() {
                const S_IFMT: u32 = 0o170000;
                const S_IFLNK: u32 = 0o120000;
                if mode & S_IFMT == S_IFLNK {
                    return Err(EvalError::invalid_form(format!(
                        "{path}: symlink entries are not supported"
                    )));
                }
            }
            let nfc: String = name.nfc().collect();
            if seen.iter().any(|prior| prior.nfc().eq(nfc.chars())) {
                return Err(EvalError::invalid_form(format!(
                    "{path}: collides with an existing entry under NFC"
                )));
            }
            seen.push(name);
            let size = file.size();
            if size > self.limits.max_entry_bytes {
                return Err(EvalError::invalid_form(format!(
                    "{path}: inflated size {size} exceeds limit {}",
                    self.limits.max_entry_bytes
                )));
            }
            let compressed = file.compressed_size().max(1);
            if size / compressed > self.limits.max_compression_ratio {
                return Err(EvalError::invalid_form(format!(
                    "{path}: compression ratio {} exceeds limit {}",
                    size / compressed,
                    self.limits.max_compression_ratio
                )));
            }
            total += size;
            if total > self.limits.max_total_bytes {
                return Err(EvalError::invalid_form(format!(
                    "{what}: total inflated size {total} exceeds limit {}",
                    self.limits.max_total_bytes
                )));
            }
        }
        Ok(())
    }

    /// Entry names in container order (they were written name-sorted).
    pub fn names(&mut self) -> Vec<String> {
        let mut names = Vec::with_capacity(self.archive.len());
        for index in 0..self.archive.len() {
            if let Ok(file) = self.archive.by_index_raw(index) {
                if let Ok(name) = file.name() {
                    names.push(name.into_owned());
                }
            }
        }
        names.sort();
        names
    }

    pub fn contains(&mut self, name: &str) -> bool {
        self.archive.by_name(name).is_ok()
    }

    /// Inflate one entry by name. Validation already bounded its size and
    /// ratio at open time; the read itself is the on-demand access path.
    pub fn read(&mut self, name: &str, what: &str) -> Result<Vec<u8>, EvalError> {
        let mut file = self.archive.by_name(name).map_err(|error| {
            EvalError::invalid_form(format!("archive has no entry {name:?}: {error} ({what})"))
        })?;
        let mut bytes = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut bytes).map_err(|error| {
            EvalError::invalid_form(format!("archive entry {name:?}: {error} ({what})"))
        })?;
        Ok(bytes)
    }
}

#[cfg(not(feature = "archive"))]
#[derive(Debug)]
pub struct ArchiveReader {
    _private: (),
}

#[cfg(not(feature = "archive"))]
impl ArchiveReader {
    pub fn open(bytes: Vec<u8>, what: &str) -> Result<Self, EvalError> {
        Self::open_with_limits(bytes, ArchiveLimits::default(), what)
    }

    pub fn open_with_limits(
        _bytes: Vec<u8>,
        _limits: ArchiveLimits,
        what: &str,
    ) -> Result<Self, EvalError> {
        Err(EvalError::invalid_form(format!(
            "archive ZIP support requires the `archive` Cargo feature ({what})"
        )))
    }

    pub fn names(&mut self) -> Vec<String> {
        Vec::new()
    }

    pub fn contains(&mut self, _name: &str) -> bool {
        false
    }

    pub fn read(&mut self, _name: &str, what: &str) -> Result<Vec<u8>, EvalError> {
        Err(EvalError::invalid_form(format!(
            "archive ZIP support requires the `archive` Cargo feature ({what})"
        )))
    }
}

/// SHA-256 of `bytes`, lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// Contract hook: write a single-entry container carrying an explicit
/// Unix mode. Archive reads must refuse symlink modes regardless of how
/// they arrived, and this is how hostile containers are built in tests.
#[cfg(feature = "archive")]
#[doc(hidden)]
pub fn write_entry_with_unix_mode(name: &str, bytes: &[u8], mode: u32) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = ZipWriter::new(cursor);
    let options = SimpleFileOptions::default()
        .last_modified_time(FIXED_TIME)
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(mode);
    writer.start_file(name, options).expect("start file");
    writer.write_all(bytes).expect("write bytes");
    let mut cursor = writer.finish().expect("finish");
    cursor.set_position(0);
    cursor.into_inner()
}
