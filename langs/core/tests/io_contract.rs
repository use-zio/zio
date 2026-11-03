//! I02 byte/text IO contract: the SAME corpus runs against the Native
//! (StdIoHost over real temp files) and Memory (BufferIoHost virtual
//! table) backends, and both must agree byte for byte. Spec:
//! docs/superpowers/specs/2026-11-03-i02-byte-text-protocol.md.

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::harness::{Capability, CapabilityEnforcingIoHost, CapabilitySet};
use zio_core::io::{BufferIoHost, ByteFileHost, IoHost, StdIoHost, Utf8Accumulator};

/// The two backends under one name; every scenario runs for each. The
/// Native backend resolves names against its own temp directory so test
/// files never land in the package root, and the Memory backend uses the
/// virtual table — the corpus itself is path-spelling agnostic.
enum Backend {
    Native(StdIoHost, PathBuf),
    Memory(BufferIoHost),
}

impl Backend {
    fn host(&self) -> &dyn ByteFileHost {
        match self {
            Backend::Native(host, _) => host,
            Backend::Memory(host) => host,
        }
    }

    fn path(&self, name: &str) -> String {
        match self {
            Backend::Native(_, dir) => dir.join(name).to_string_lossy().into_owned(),
            Backend::Memory(_) => name.to_string(),
        }
    }
}

fn backends(tag: &str) -> Vec<Backend> {
    let mut dir = std::env::temp_dir();
    dir.push(format!("zio-io-contract-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    vec![
        Backend::Native(StdIoHost, dir),
        Backend::Memory(BufferIoHost::new()),
    ]
}

fn seed(backend: &Backend, name: &str, bytes: &[u8]) {
    assert_eq!(
        backend
            .host()
            .write_bytes(&backend.path(name), 0, bytes)
            .unwrap(),
        bytes.len()
    );
}

/// #1 #2: full read and a forced 3-byte-at-a-time loop reassemble the file.
/// #3: offset == len and offset > len both return 0 bytes, no error.
/// #4: an empty file reads 0 bytes and reports length 0; a 0-byte write
/// creates it.
#[test]
fn reads_reassemble_bytes_across_backends() {
    let payload: &[u8] = &[
        0x7a, 0x69, 0x6f, 0x00, 0xff, 0x10, 0x20, 0x30, 0x40, 0x50, 0x61, 0x62,
    ]; // 12 bytes, binary-safe
    for backend in backends("reads") {
        let host = backend.host();
        let file = backend.path("data.bin");
        seed(&backend, "data.bin", payload);
        // #1 full read in one call
        let mut buf = vec![0u8; 64];
        assert_eq!(host.file_length(&file).unwrap(), 12);
        let n = host.read_bytes(&file, 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], payload);
        // #2 forced short reads of 3 bytes
        let mut reassembled = Vec::new();
        let mut offset = 0u64;
        loop {
            let mut chunk = [0u8; 3];
            let n = host.read_bytes(&file, offset, &mut chunk).unwrap();
            if n == 0 {
                break;
            }
            reassembled.extend_from_slice(&chunk[..n]);
            offset += n as u64;
        }
        assert_eq!(reassembled, payload);
        // #3 EOF boundaries
        let mut one = [0u8; 1];
        assert_eq!(host.read_bytes(&file, 12, &mut one).unwrap(), 0);
        assert_eq!(host.read_bytes(&file, 99, &mut one).unwrap(), 0);
        // #4 empty file via a 0-byte write
        let empty = backend.path("empty.bin");
        assert_eq!(host.write_bytes(&empty, 0, &[]).unwrap(), 0);
        assert_eq!(host.file_length(&empty).unwrap(), 0);
        assert_eq!(host.read_bytes(&empty, 0, &mut one).unwrap(), 0);
    }
}

/// #5 #6: short writes in 2-byte chunks never lose or duplicate bytes;
/// an offset write overwrites in place and preserves the rest; writing
/// past the end extends the Memory table with pwrite-style zero fill.
#[test]
fn short_writes_and_offset_writes_across_backends() {
    let payload: Vec<u8> = (0u8..24).collect();
    for backend in backends("writes") {
        let host = backend.host();
        let file = backend.path("out.bin");
        // #5 two bytes at a time
        let mut offset = 0u64;
        for pair in payload.chunks(2) {
            assert_eq!(host.write_bytes(&file, offset, pair).unwrap(), 2);
            offset += 2;
        }
        assert_eq!(host.file_length(&file).unwrap(), 24);
        let mut buf = vec![0u8; 64];
        let n = host.read_bytes(&file, 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], &payload[..]);
        // #6 overwrite the middle, keep the rest
        assert_eq!(host.write_bytes(&file, 4, b"XY").unwrap(), 2);
        let n = host.read_bytes(&file, 0, &mut buf).unwrap();
        assert_eq!(
            &buf[..n],
            &[
                0, 1, 2, 3, b'X', b'Y', 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21,
                22, 23
            ]
        );
        // past-end write zero-fills the gap
        assert_eq!(host.write_bytes(&file, 28, b"Z").unwrap(), 1);
        assert_eq!(host.file_length(&file).unwrap(), 29);
        let n = host.read_bytes(&file, 24, &mut buf).unwrap();
        assert_eq!(&buf[..n], &[0, 0, 0, 0, b'Z']);
    }
}

/// #7 #8 #9: the UTF-8 adapter decodes each char exactly once across
/// chunk boundaries, refuses invalid sequences by name, and reports a
/// truncated tail at finish.
#[test]
fn utf8_adapter_handles_splits_and_refusals() {
    // "a" + U+1F600 (4 bytes) + "b" + U+00E9 (2 bytes)
    let text = "a😀b é";
    let bytes = text.as_bytes();
    // every split point produces the same text exactly once
    for split in 0..bytes.len() {
        let mut acc = Utf8Accumulator::new();
        let mut decoded = acc.feed(&bytes[..split]).unwrap();
        decoded.push_str(&acc.feed(&bytes[split..]).unwrap());
        acc.finish().unwrap();
        assert_eq!(decoded, text, "split at {split}");
    }
    // #8 invalid sequence: a lone 0xFF
    let mut acc = Utf8Accumulator::new();
    acc.feed(b"ok").unwrap();
    let error = acc.feed(&[0xFF]).unwrap_err();
    assert!(error.to_string().contains("invalid utf-8"), "{error}");
    // #9 EOF inside a multi-byte char
    let mut acc = Utf8Accumulator::new();
    let partial = "😀".as_bytes();
    let head = acc.feed(&partial[..2]).unwrap();
    assert_eq!(head, ""); // nothing decodable yet
    acc.feed(b"").unwrap();
    assert!(acc.finish().is_err());
}

/// #10 #11: capability gates use the same bits as the text API, and the
/// text view of non-UTF-8 bytes is a named error, not a replacement.
/// (`EvalError::capability_denied` renders with a space — the hyphenated
/// spelling elsewhere in messages is a hand-written variant; see I01 §2.7.)
#[test]
fn gates_and_text_view_refuse_by_name() {
    let memory = Arc::new(BufferIoHost::new());
    memory.write_bytes("f.bin", 0, &[0x00, 0xFF, 0xFE]).unwrap();

    // No capabilities: both the byte and text file paths are denied.
    let gate = Arc::new(CapabilityEnforcingIoHost::new(
        memory.clone(),
        CapabilitySet::empty(),
    ));
    let mut buf = [0u8; 4];
    assert_eq!(
        ByteFileHost::read_bytes(gate.as_ref(), "f.bin", 0, &mut buf)
            .unwrap_err()
            .to_string(),
        "capability denied: FileRead"
    );
    assert_eq!(
        gate.read_file("f.bin").unwrap_err().to_string(),
        "capability denied: FileRead"
    );

    // FileRead but no FileWrite: reads pass, writes are denied.
    let read_only = Arc::new(
        CapabilityEnforcingIoHost::new(memory.clone(), CapabilitySet::with(Capability::FileRead))
            .with_byte_host(memory.clone()),
    );
    assert_eq!(
        ByteFileHost::read_bytes(read_only.as_ref(), "f.bin", 0, &mut buf).unwrap(),
        3
    );
    assert_eq!(
        read_only.file_length("f.bin").unwrap(),
        3,
        "file_length rides the read bit"
    );
    assert_eq!(
        ByteFileHost::write_bytes(read_only.as_ref(), "f.bin", 0, &[1])
            .unwrap_err()
            .to_string(),
        "capability denied: FileWrite"
    );

    // #11 the text view of non-UTF-8 storage is a named error.
    assert!(
        read_only
            .read_file("f.bin")
            .unwrap_err()
            .to_string()
            .contains("non-UTF-8")
    );

    // A gated host without a byte substrate reports the missing backend,
    // not a silent refusal-by-omission.
    let no_byte =
        CapabilityEnforcingIoHost::new(memory.clone(), CapabilitySet::with(Capability::FileRead));
    assert!(
        ByteFileHost::read_bytes(&no_byte, "f.bin", 0, &mut buf)
            .unwrap_err()
            .to_string()
            .contains("byte-level")
    );
}

/// Language-level bindings ride the same gate and substrate: inside a
/// harness sandbox they address the virtual table, and a runtime without
/// a byte substrate refuses by name.
#[test]
fn language_bindings_route_through_the_gate() {
    use zio_core::bootstrap;

    // Harness-shaped assembly: gated host over a BufferIoHost substrate.
    let memory = Arc::new(BufferIoHost::new());
    let caps =
        CapabilitySet::with(Capability::FileRead).union(CapabilitySet::with(Capability::FileWrite));
    let gated = Arc::new(
        CapabilityEnforcingIoHost::new(memory.clone(), caps).with_byte_host(memory.clone()),
    );
    let io: Arc<dyn IoHost> = gated.clone();
    let byte_io: Arc<dyn ByteFileHost> = gated;
    let roots = bootstrap::ModuleRoots::empty();
    let ctx = bootstrap::language_context_with_io_and_bytes(roots, io, Some(byte_io)).unwrap();
    let value = bootstrap::eval_source(
        &ctx,
        "bindings.zio",
        r#"(do
             (write-bytes "vm.bin" 0 (bytes "hello"))
             (write-bytes "vm.bin" 5 (bytes " !"))
             [(file-length "vm.bin")
              (buffer->string (read-bytes "vm.bin" 0 16))])"#,
    )
    .unwrap();
    let rendered = format!("{value}");
    assert!(
        rendered.contains('7') && rendered.contains("hello !"),
        "{rendered}"
    );

    // Same program without a substrate: the bindings refuse by name and
    // nothing is written.
    let roots = bootstrap::ModuleRoots::empty();
    let bare = bootstrap::language_context_with_io(roots, Arc::new(BufferIoHost::new())).unwrap();
    let error = bootstrap::eval_source(
        &bare,
        "bindings.zio",
        r#"(write-bytes "no.bin" 0 (bytes "x"))"#,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("byte-level file access"),
        "{error}"
    );
}
