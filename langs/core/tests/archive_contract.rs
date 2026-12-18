//! zioge container contracts (P1, ADR-045): deterministic archive writes,
//! frozen path rules, per-entry budgets and fail-closed reads. Every
//! rejection names its reason; acceptance is only over validated bytes.

use zio_core::archive::{
    ArchiveBuilder, ArchiveEntry, ArchiveLimits, ArchiveReader, sha256_hex, validate_entry_name,
    write_archive,
};

fn entry(name: &str, bytes: &[u8]) -> ArchiveEntry {
    ArchiveEntry::new(name, bytes.to_vec())
}

// ── Determinism ──────────────────────────────────────────────────

#[test]
fn archives_are_byte_identical_across_runs_and_entry_orders() {
    let entries = vec![
        entry("res/b.bin", &[7u8; 300]),
        entry("res/a.txt", b"hello zio"),
    ];
    let first = write_archive(&entries, "test").unwrap();
    let second = write_archive(&entries, "test").unwrap();
    assert_eq!(first, second, "same entries must produce identical bytes");
    // Write order does not leak: the container is name-sorted.
    let reversed = vec![entries[1].clone(), entries[0].clone()];
    assert_eq!(first, write_archive(&reversed, "test").unwrap());
    // The fixed timestamp means two separate processes agree too — the
    // provenance channel is the manifest, never the packing clock.
    assert!(!first.is_empty());
}

#[test]
fn roundtrip_reads_entries_by_name_on_demand() {
    let entries = vec![
        entry("a.txt", b"alpha"),
        entry("dir/sub.bin", &[1, 2, 3, 4, 5]),
        entry("z-last.txt", b"omega"),
    ];
    let bytes = write_archive(&entries, "test").unwrap();
    let mut reader = ArchiveReader::open(bytes, "test").unwrap();
    assert_eq!(reader.read("a.txt", "test").unwrap(), b"alpha");
    assert_eq!(
        reader.read("dir/sub.bin", "test").unwrap(),
        vec![1, 2, 3, 4, 5]
    );
    assert!(reader.contains("z-last.txt"));
    assert!(!reader.contains("missing.txt"));
    assert_eq!(reader.names(), vec!["a.txt", "dir/sub.bin", "z-last.txt"]);
}

// ── Path rules ───────────────────────────────────────────────────

#[test]
fn entry_name_rules_are_frozen_and_named() {
    let cases: Vec<(&str, &str)> = vec![
        ("/abs.txt", "absolute path"),
        ("../escape.txt", "dot segment"),
        ("dir/../escape.txt", "dot segment"),
        ("a/./b", "dot segment"),
        ("a//b", "empty path segment"),
        ("trailing/", "directory placeholder"),
        ("a\\b", "path separator"),
        ("C:drive/x", "drive-like"),
        ("tab\tname", "control character"),
        ("", "empty name"),
        ("manifest.zio", "reserved name"),
        ("snapshot/graph.json", "reserved name"),
        ("hooks/01.zio", "reserved name"),
        ("snapshotX/ok", "reserved prefix"), // accepted? no — snapshotX is not a prefix hit; see below
    ];
    // The generic shapes above must all be rejected…
    for (name, reason) in &cases[..13] {
        let error = validate_entry_name(name, "test").unwrap_err();
        assert!(
            error.to_string().contains(reason),
            "{name:?}: expected {reason:?} in {error}"
        );
    }
    // …and "snapshotX/" is NOT a reserved prefix hit (prefix match is
    // on the exact segment boundary via "snapshot/").
    assert!(validate_entry_name("snapshotX/ok", "test").is_ok());
    // Case-sensitive: two names differing only by case stay distinct.
    let mut builder = ArchiveBuilder::new();
    builder.add(entry("res/Mode", b"1"), "test").unwrap();
    builder.add(entry("res/mode", b"2"), "test").unwrap();
    let bytes = builder.finish("test").unwrap();
    let mut reader = ArchiveReader::open(bytes, "test").unwrap();
    assert_eq!(reader.read("res/Mode", "test").unwrap(), b"1");
    assert_eq!(reader.read("res/mode", "test").unwrap(), b"2");
}

#[test]
fn nfc_collisions_are_rejected_on_write_and_read() {
    let composed = "caf\u{e9}.txt"; // é precomposed (NFC)
    let decomposed = "cafe\u{301}.txt"; // e + combining accent (NFD)
    let error = validate_entry_name(decomposed, "test").unwrap_err();
    assert!(error.to_string().contains("NFC"), "{error}");

    // A container that reads two ways is not a container: writing both
    // forms directly bypasses the builder's per-entry checks, so the
    // reader is the second gate.
    let entries = vec![entry(composed, b"one"), entry(decomposed, b"two")];
    let bytes = write_archive(&entries, "test").unwrap();
    let error = ArchiveReader::open(bytes, "test").unwrap_err();
    assert!(error.to_string().contains("NFC"), "{error}");

    // Write side: the builder rejects the non-NFC form at the name rule.
    let mut builder = ArchiveBuilder::new();
    builder.add(entry(composed, b"one"), "test").unwrap();
    let error = builder.add(entry(decomposed, b"two"), "test").unwrap_err();
    assert!(
        error.to_string().contains("NFC") || error.to_string().contains("collides"),
        "{error}"
    );
}

#[test]
fn duplicate_names_are_rejected() {
    let mut builder = ArchiveBuilder::new();
    builder.add(entry("dup.txt", b"one"), "test").unwrap();
    let error = builder.add(entry("dup.txt", b"two"), "test").unwrap_err();
    assert!(error.to_string().contains("collides"), "{error}");
}

// ── Budgets ──────────────────────────────────────────────────────

#[test]
fn per_entry_byte_budget_is_enforced_on_write() {
    let mut builder = ArchiveBuilder::new();
    let error = builder
        .add(entry("big.bin", vec![0u8; 600 << 20].as_slice()), "test")
        .unwrap_err();
    assert!(error.to_string().contains("byte limit"), "{error}");
}

#[test]
fn entry_count_budget_is_enforced_on_read() {
    let entries: Vec<ArchiveEntry> = (0..100)
        .map(|index| entry(&format!("f/{index}.txt"), b"x"))
        .collect();
    let bytes = write_archive(&entries, "test").unwrap();
    let limits = ArchiveLimits {
        max_entries: 10,
        ..ArchiveLimits::default()
    };
    let error = ArchiveReader::open_with_limits(bytes, limits, "test").unwrap_err();
    assert!(error.to_string().contains("entry limit"), "{error}");
}

#[test]
fn compression_bombs_fail_closed() {
    // 200 KiB of zeros deflate to a few hundred bytes: over the frozen
    // ratio cap, and rejected before any byte reaches a caller.
    let entries = vec![entry("zeros.bin", vec![0u8; 200 << 10].as_slice())];
    let bytes = write_archive(&entries, "test").unwrap();
    let error = ArchiveReader::open(bytes.clone(), "test").unwrap_err();
    assert!(error.to_string().contains("compression ratio"), "{error}");
    // A caller that genuinely needs high ratios raises the cap explicitly.
    let permissive = ArchiveLimits {
        max_compression_ratio: 5000,
        ..ArchiveLimits::default()
    };
    let mut reader = ArchiveReader::open_with_limits(bytes.clone(), permissive, "test").unwrap();
    assert_eq!(reader.read("zeros.bin", "test").unwrap().len(), 200 << 10);

    let tight = ArchiveLimits {
        max_entry_bytes: 1024,
        ..ArchiveLimits::default()
    };
    let error = ArchiveReader::open_with_limits(bytes, tight, "test").unwrap_err();
    assert!(error.to_string().contains("inflated size"), "{error}");
}

#[test]
fn total_inflated_budget_is_enforced_on_read() {
    let entries: Vec<ArchiveEntry> = (0..8)
        .map(|index| entry(&format!("f/{index}.bin"), vec![7u8; 1024].as_slice()))
        .collect();
    let bytes = write_archive(&entries, "test").unwrap();
    let limits = ArchiveLimits {
        max_total_bytes: 4096,
        ..ArchiveLimits::default()
    };
    let error = ArchiveReader::open_with_limits(bytes, limits, "test").unwrap_err();
    assert!(error.to_string().contains("total inflated"), "{error}");
}

// ── Fail-closed boundaries ───────────────────────────────────────

#[test]
fn unsupported_compression_methods_are_rejected() {
    // Build a stored archive, then rewrite the central-directory method
    // field to a format outside the frozen set (12 = bzip2). The reader
    // must refuse before inflating anything.
    let entries = vec![entry("f.txt", b"payload")];
    let bytes = write_archive(&entries, "test").unwrap();
    let patched = patch_central_method(&bytes, 12);
    let error = ArchiveReader::open(patched, "test").unwrap_err();
    assert!(
        error.to_string().contains("unsupported compression method"),
        "{error}"
    );
}

#[test]
fn symlink_entries_are_rejected() {
    // The zip writer sanitizes mode bits, so a hostile container carries
    // the symlink type only via a patched central directory. External
    // attributes live at offset 38 of the central header.
    let bytes = zio_core::archive::write_entry_with_unix_mode("link.txt", b"target", 0o100644);
    let patched = patch_central_external_attributes(bytes, 0o120777);
    let error = ArchiveReader::open(patched, "test").unwrap_err();
    assert!(error.to_string().contains("symlink"), "{error}");
    // A regular-file mode keeps opening.
    let regular = zio_core::archive::write_entry_with_unix_mode("f.txt", b"x", 0o100644);
    ArchiveReader::open(regular, "test").expect("regular mode opens");
}

#[test]
fn malformed_containers_are_named_rejections() {
    let error = ArchiveReader::open(vec![1, 2, 3, 4], "test").unwrap_err();
    assert!(error.to_string().contains("malformed archive"), "{error}");
    let error = ArchiveReader::open(Vec::new(), "test").unwrap_err();
    assert!(error.to_string().contains("malformed archive"), "{error}");
}

#[test]
fn digests_are_stable_hex() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(sha256_hex(b"abc").len(), 64);
}

/// Rewrite the central-directory compression-method field of the first
/// entry. Small enough to stay honest: EOCD → central directory header →
/// method at offset 10.
fn patch_central_method(bytes: &[u8], method: u16) -> Vec<u8> {
    let cd_offset = central_directory_offset(&bytes);
    let mut out = bytes.to_vec();
    out[cd_offset + 10] = method as u8;
    out[cd_offset + 11] = (method >> 8) as u8;
    out
}

/// Rewrite the central-directory external-attributes field of the first
/// entry (offset 38): the raw Unix mode << 16 a hostile container would
/// carry.
fn patch_central_external_attributes(bytes: Vec<u8>, mode: u32) -> Vec<u8> {
    let cd_offset = central_directory_offset(&bytes);
    let mut out = bytes;
    let attrs = (mode << 16) as u32;
    out[cd_offset + 38..cd_offset + 42].copy_from_slice(&attrs.to_le_bytes());
    out
}

fn central_directory_offset(bytes: &[u8]) -> usize {
    let eocd = bytes
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
        .expect("EOCD signature");
    let offset = u32::from_le_bytes([
        bytes[eocd + 16],
        bytes[eocd + 17],
        bytes[eocd + 18],
        bytes[eocd + 19],
    ]) as usize;
    assert_eq!(
        &bytes[offset..offset + 4],
        &[0x50, 0x4b, 0x01, 0x02],
        "central directory header"
    );
    offset
}

#[test]
fn zio_archive_effect_module_loads_and_dispatches() {
    use std::path::PathBuf;
    let libs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../libs");
    let roots = zio_core::bootstrap::ModuleRoots::new(vec![libs_dir]).expect("roots");
    let ctx = zio_core::bootstrap::language_context(roots).expect("context");
    let program = r#"
(require [zio/archive :refer [ArchiveEffect ZipPack Sha256Digest
                              ArchiveEntry ArchiveLimits
                              default-limits make-entry validate-entry-name
                              zip-pack sha256-hex]])

(defun check-reject (path)
  (with-handlers ((ArchiveArgument (fn (_) (invoke-restart 'reject))))
    (restart-case (validate-entry-name path)
      (reject () :rejected))))

(def ok-name (validate-entry-name "res/data.txt"))
(def bad-abs (check-reject "/etc/passwd"))
(def bad-dot (check-reject "a/../b"))
(def bad-res (check-reject "manifest.zio"))
(def bad-snap (check-reject "snapshot/a.bin"))

(def entry (make-entry "res/hello.txt" "hi"))
(def limits (default-limits))

(def packed
  (handle
    (zip-pack (list entry))
    (ZipPack (e)
      (resume (list :packed (length (slot-value e :entries)) (slot-value e :deterministic))))))

(def digest
  (handle
    (sha256-hex "abc")
    (Sha256Digest (e)
      (resume (str "sha256:" (slot-value e :bytes))))))

(list ok-name bad-abs bad-dot bad-res bad-snap
      (slot-value entry :name)
      (slot-value limits :max-compression-ratio)
      packed
      digest)
"#;
    let value = zio_core::bytecode::run_source(&ctx, "archive-effect-test", program)
        .expect("zio/archive module executes");
    assert_eq!(
        value.to_string(),
        r#"("res/data.txt" :rejected :rejected :rejected :rejected "res/hello.txt" 100 (:packed 1 true) "sha256:abc")"#
    );
}
