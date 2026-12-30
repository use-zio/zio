//! ADR-020 / ADR-027 / TASK-31 AC #6 contract tests:
//! 1. Real locked Python 3 (`python3 -I -S -u`) `:process` worker over `ZBW-Frame` binary pipes:
//!    - real call round-trip (`add 20 22 -> 42`)
//!    - split-frame and sticky-frame delivery
//!    - `ForeignHandle` minting, method call, release, generation bump & stale/late-release rejection
//!    - worker crash boundary translation
//! 2. Pure-Zio `std/foreign`:
//!    - manifest pre-check & target profile pruning (`:browser-wasm`, `:wasi`, `:ios`, `:mcu`)
//!    - `with-foreign-session` + `ForeignOpen` + `ForeignCall` + call-time grant revocation
//!    - `map-memory` root lease revocation & physical-borrow guard (no memory reuse until access ends)

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;
use zio_zbw::DecodeLimits;
use zio_zbw::frame::{FrameKind, decode_frame, encode_frame, frame_flags};
use zio_zbw::value::{ForeignHandle, SeqPayload, ZbwValue};

/// Minimal locked Python 3 worker speaking the exact ZBW-Frame v2 binary protocol
/// (16B LE header + CRC32C Castagnoli + ZBW-Value inline codec) over stdin/stdout.
const PYTHON_ZBW_WORKER: &str = r#"
import struct, sys

# Castagnoli CRC32C (poly 0x82F63B78)
_CRC_TABLE = []
for _i in range(256):
    _c = _i
    for _ in range(8):
        _c = (_c >> 1) ^ 0x82F63B78 if (_c & 1) else (_c >> 1)
    _CRC_TABLE.append(_c)

def crc32c(data: bytes) -> int:
    c = 0xFFFFFFFF
    for b in data:
        c = _CRC_TABLE[(c ^ b) & 0xFF] ^ (c >> 8)
    return (c ^ 0xFFFFFFFF) & 0xFFFFFFFF

def read_uleb(buf: bytes, pos: int):
    val, shift = 0, 0
    while True:
        b = buf[pos]; pos += 1
        val |= (b & 0x7F) << shift
        if not (b & 0x80):
            return val, pos
        shift += 7

def write_uleb(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)

def read_sleb(buf: bytes, pos: int):
    u, pos = read_uleb(buf, pos)
    return ((u >> 1) ^ -(u & 1)), pos

def write_sleb(n: int) -> bytes:
    u = (n << 1) ^ (n >> 63) if n >= 0 else ((-n << 1) - 1)
    return write_uleb(u)

def dec_val(buf: bytes, pos: int):
    t = buf[pos]; pos += 1
    if t == 0: return None, pos
    if t == 1: return False, pos
    if t == 2: return True, pos
    if t == 3: return read_sleb(buf, pos)
    if t == 10:
        n, pos = read_uleb(buf, pos)
        return buf[pos:pos+n].decode('utf-8'), pos + n
    if t == 15:
        _mode = buf[pos]; pos += 1
        cnt, pos = read_uleb(buf, pos)
        items = []
        for _ in range(cnt):
            v, pos = dec_val(buf, pos)
            items.append(v)
        return items, pos
    if t == 21:
        sid, slot, gen, hflags, hlen = struct.unpack_from('<IIIHH', buf, pos)
        pos += 16
        hint = buf[pos:pos+hlen].decode('utf-8')
        return ('__fh__', sid, slot, gen, hflags, hint), pos + hlen
    raise ValueError(f'unsupported tag {t}')

def enc_val(v) -> bytes:
    if v is None: return b'\x00'
    if v is False: return b'\x01'
    if v is True: return b'\x02'
    if isinstance(v, int): return b'\x03' + write_sleb(v)
    if isinstance(v, str):
        raw = v.encode('utf-8')
        return b'\x0a' + write_uleb(len(raw)) + raw
    if isinstance(v, tuple) and len(v) == 6 and v[0] == '__fh__':
        _, sid, slot, gen, hflags, hint = v
        hb = hint.encode('utf-8')
        return b'\x15' + struct.pack('<IIIHH', sid, slot, gen, hflags, len(hb)) + hb
    if isinstance(v, list):
        out = bytearray(b'\x0f\x00' + write_uleb(len(v)))
        for item in v:
            out.extend(enc_val(item))
        return bytes(out)
    raise ValueError(f'cannot encode {v!r}')

def send_frame(kind: int, req_id: int, payload_val, flags: int = 1):
    body = enc_val(payload_val)
    ck = crc32c(body) if (flags & 1) else 0
    hdr = struct.pack('<IHHII', len(body), kind, flags, req_id, ck)
    sys.stdout.buffer.write(hdr + body)
    sys.stdout.buffer.flush()

def read_exact(n: int):
    chunks = bytearray()
    while len(chunks) < n:
        c = sys.stdin.buffer.read(n - len(chunks))
        if not c:
            return None
        chunks.extend(c)
    return bytes(chunks)

# Slot table with monotonic generation reuse: slot -> (gen, live_obj_or_None)
slots = {}
def alloc_handle(obj, hint: str):
    # Reuse slot 0 when free to deterministically test generation bump!
    if 0 in slots and slots[0][1] is None:
        gen = slots[0][0] + 1
        slots[0] = (gen, obj)
        return ('__fh__', 1, 0, gen, 0, hint)
    slot_id = len(slots)
    slots[slot_id] = (1, obj)
    return ('__fh__', 1, slot_id, 1, 0, hint)

while True:
    hdr = read_exact(16)
    if hdr is None:
        break
    flen, kind, flags, req_id, expected_crc = struct.unpack('<IHHII', hdr)
    body = read_exact(flen)
    if body is None:
        sys.exit(2)
    if (flags & 1) and crc32c(body) != expected_crc:
        send_frame(0x0012, req_id, 'checksum-mismatch')
        continue
    val, _ = dec_val(body, 0)
    if kind == 0x0010:  # CallReq
        op = val[0]
        if op == 'add':
            send_frame(0x0011, req_id, val[1] + val[2])
        elif op == 'make_list':
            send_frame(0x0011, req_id, alloc_handle(list(val[1]), 'py.list'))
        elif op == 'list_len':
            fh = val[1]
            _, sid, slot, gen, _, _ = fh
            entry = slots.get(slot)
            if entry is None or entry[1] is None or entry[0] != gen:
                send_frame(0x0012, req_id, 'stale-generation')
            else:
                send_frame(0x0011, req_id, len(entry[1]))
        elif op == 'crash':
            sys.exit(42)
        else:
            send_frame(0x0012, req_id, f'unknown-op:{op}')
    elif kind == 0x0020:  # HandleRelease
        _, sid, slot, gen, _, _ = val
        entry = slots.get(slot)
        # Late release for an older generation must NOT free the new object!
        if entry is not None and entry[0] == gen and entry[1] is not None:
            slots[slot] = (gen, None)
        send_frame(0x0011, req_id, None)
    elif kind == 0x00FF:  # Close
        send_frame(0x00FF, req_id, None)
        break
"#;

fn read_frame_from_pipe(reader: &mut impl Read) -> Result<Vec<u8>, String> {
    let mut hdr = [0u8; 16];
    reader
        .read_exact(&mut hdr)
        .map_err(|e| format!("worker-eof-header: {e}"))?;
    let flen = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    let mut full = Vec::with_capacity(16 + flen);
    full.extend_from_slice(&hdr);
    full.resize(16 + flen, 0);
    reader
        .read_exact(&mut full[16..])
        .map_err(|e| format!("worker-eof-payload: {e}"))?;
    Ok(full)
}

#[test]
fn ac6_real_locked_python_process_zbw_frame_lifecycle() {
    let mut child = Command::new("python3")
        .args(["-I", "-S", "-u", "-c", PYTHON_ZBW_WORKER])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn locked python3 -I -S -u worker");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let limits = DecodeLimits::default();

    // 1. Real call: add(20, 22) -> 42
    let req1 = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        1,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::StringInline("add".into()),
            ZbwValue::Int64(20),
            ZbwValue::Int64(22),
        ])),
        &limits,
    )
    .unwrap();
    stdin.write_all(&req1).unwrap();
    stdin.flush().unwrap();
    let resp1 = decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits).unwrap();
    assert_eq!(resp1.header.kind, FrameKind::CallOk);
    assert_eq!(resp1.header.req_id, 1);
    assert_eq!(resp1.payload, ZbwValue::Int64(42));

    // 2. Split-frame (7B then rest) + Sticky-frame (2 CallReqs back-to-back)
    let req_split = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        2,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::StringInline("add".into()),
            ZbwValue::Int64(70),
            ZbwValue::Int64(7),
        ])),
        &limits,
    )
    .unwrap();
    stdin.write_all(&req_split[..7]).unwrap();
    stdin.flush().unwrap();
    stdin.write_all(&req_split[7..]).unwrap();
    stdin.flush().unwrap();
    let resp_split = decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits).unwrap();
    assert_eq!(resp_split.header.req_id, 2);
    assert_eq!(resp_split.payload, ZbwValue::Int64(77));

    let req_sticky_a = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        3,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::StringInline("add".into()),
            ZbwValue::Int64(1),
            ZbwValue::Int64(2),
        ])),
        &limits,
    )
    .unwrap();
    let req_sticky_b = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        4,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::StringInline("add".into()),
            ZbwValue::Int64(3),
            ZbwValue::Int64(4),
        ])),
        &limits,
    )
    .unwrap();
    let mut sticky = Vec::new();
    sticky.extend_from_slice(&req_sticky_a);
    sticky.extend_from_slice(&req_sticky_b);
    stdin.write_all(&sticky).unwrap();
    stdin.flush().unwrap();

    let resp_a = decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits).unwrap();
    let resp_b = decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits).unwrap();
    assert_eq!(
        (resp_a.header.req_id, resp_a.payload),
        (3, ZbwValue::Int64(3))
    );
    assert_eq!(
        (resp_b.header.req_id, resp_b.payload),
        (4, ZbwValue::Int64(7))
    );

    // 3. ForeignHandle lifecycle: mint gen=1, call, release, mint gen=2 on same slot 0,
    //    stale gen=1 call rejected, late release for gen=1 ignored, gen=2 still alive!
    let mk1 = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        5,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::StringInline("make_list".into()),
            ZbwValue::Vector(SeqPayload::Inline(vec![
                ZbwValue::Int64(10),
                ZbwValue::Int64(20),
            ])),
        ])),
        &limits,
    )
    .unwrap();
    stdin.write_all(&mk1).unwrap();
    stdin.flush().unwrap();
    let fh1 = match decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits)
        .unwrap()
        .payload
    {
        ZbwValue::ForeignHandle(h) => h,
        other => panic!("expected ForeignHandle, got {other:?}"),
    };
    assert_eq!(fh1.slot_id, 0);
    assert_eq!(fh1.generation, 1);
    assert_eq!(fh1.type_hint, "py.list");

    // Release gen=1
    let rel1 = encode_frame(
        FrameKind::HandleRelease,
        frame_flags::HAS_CHECKSUM,
        6,
        &ZbwValue::ForeignHandle(fh1.clone()),
        &limits,
    )
    .unwrap();
    stdin.write_all(&rel1).unwrap();
    stdin.flush().unwrap();
    let rel1_ack = decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits).unwrap();
    assert_eq!(rel1_ack.header.kind, FrameKind::CallOk);

    // Mint gen=2 on reused slot 0
    let mk2 = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        7,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::StringInline("make_list".into()),
            ZbwValue::Vector(SeqPayload::Inline(vec![
                ZbwValue::Int64(1),
                ZbwValue::Int64(2),
                ZbwValue::Int64(3),
            ])),
        ])),
        &limits,
    )
    .unwrap();
    stdin.write_all(&mk2).unwrap();
    stdin.flush().unwrap();
    let fh2 = match decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits)
        .unwrap()
        .payload
    {
        ZbwValue::ForeignHandle(h) => h,
        other => panic!("expected ForeignHandle gen=2, got {other:?}"),
    };
    assert_eq!(fh2.slot_id, 0);
    assert_eq!(fh2.generation, 2);

    // Calling with stale gen=1 must return CallErr("stale-generation")
    let stale_call = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        8,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::StringInline("list_len".into()),
            ZbwValue::ForeignHandle(ForeignHandle {
                generation: 1,
                ..fh1.clone()
            }),
        ])),
        &limits,
    )
    .unwrap();
    stdin.write_all(&stale_call).unwrap();
    stdin.flush().unwrap();
    let stale_resp = decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits).unwrap();
    assert_eq!(stale_resp.header.kind, FrameKind::CallErr);
    assert_eq!(
        stale_resp.payload,
        ZbwValue::StringInline("stale-generation".into())
    );

    // Late duplicate HandleRelease for gen=1 must NOT free gen=2
    let late_rel = encode_frame(
        FrameKind::HandleRelease,
        frame_flags::HAS_CHECKSUM,
        9,
        &ZbwValue::ForeignHandle(fh1),
        &limits,
    )
    .unwrap();
    stdin.write_all(&late_rel).unwrap();
    stdin.flush().unwrap();
    let _ = read_frame_from_pipe(&mut stdout).unwrap();

    // gen=2 is still live and returns length 3
    let live_call = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        10,
        &ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::StringInline("list_len".into()),
            ZbwValue::ForeignHandle(fh2),
        ])),
        &limits,
    )
    .unwrap();
    stdin.write_all(&live_call).unwrap();
    stdin.flush().unwrap();
    let live_resp = decode_frame(&read_frame_from_pipe(&mut stdout).unwrap(), &limits).unwrap();
    assert_eq!(live_resp.header.kind, FrameKind::CallOk);
    assert_eq!(live_resp.payload, ZbwValue::Int64(3));

    // 4. Crash boundary: worker exits mid-request with exit code 42 -> clean EOF error
    let crash_req = encode_frame(
        FrameKind::CallReq,
        frame_flags::HAS_CHECKSUM,
        11,
        &ZbwValue::Vector(SeqPayload::Inline(vec![ZbwValue::StringInline(
            "crash".into(),
        )])),
        &limits,
    )
    .unwrap();
    stdin.write_all(&crash_req).unwrap();
    stdin.flush().unwrap();
    let crash_err = read_frame_from_pipe(&mut stdout).expect_err("crash must yield EOF error");
    assert!(crash_err.contains("worker-eof"), "{crash_err}");
    let status = child.wait().expect("wait crashed worker");
    assert_eq!(status.code(), Some(42));
}

#[test]
fn ac6_foreign_manifest_revocation_and_memory_lease_contract() {
    let libs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../libs");
    let roots = ModuleRoots::new(vec![libs_dir]).expect("libs module roots");
    let ctx = bootstrap::language_context(roots).expect("language context");
    bytecode::run_source(
        &ctx,
        "ac6-init.zio",
        "(require [std/foreign :as ffi])\n(require [std/io :refer [close]])",
    )
    .expect("require std/foreign");

    let eval = |src: &str| {
        bytecode::run_source(&ctx, "ac6-zio.zio", src)
            .unwrap_or_else(|e| panic!("VM eval failed:\n{src}\nerror: {e}"))
    };
    let eval_err = |src: &str| match bytecode::run_source(&ctx, "ac6-zio-err.zio", src) {
        Ok(v) => panic!("expected error, got {v:?} for:\n{src}"),
        Err(e) => format!("{e}"),
    };

    // 1. Manifest pre-check & target profile pruning rejections
    assert!(
        eval_err(r#"(ffi/validate-manifest "/usr/lib/libfoo.so" :desktop-native (ffi/make-grant (set :unsafe-native)))"#)
            .contains("validated descriptor map")
    );
    assert!(
        eval_err(
            r#"(ffi/validate-manifest {:module "arith" :backend :native :digest "" :exports {}} :desktop-native (ffi/make-grant (set :unsafe-native)))"#
        )
        .contains("locked :digest")
    );
    assert!(
        eval_err(
            r#"(ffi/validate-manifest {:module "arith" :backend :native :digest "sha256:abc" :exports {}} :desktop-native (ffi/make-grant (set)))"#
        )
        .contains(":unsafe-native")
    );
    assert!(
        eval_err(
            r#"(ffi/validate-manifest {:module "pd" :backend :process :digest "sha256:abc" :exports {}} :browser-wasm (ffi/make-grant (set)))"#
        )
        .contains("rejects backend :process")
    );
    assert!(
        eval_err(
            r#"(ffi/validate-manifest {:module "arith" :backend :native :mode :dynamic :digest "sha256:abc" :exports {}} :mcu (ffi/make-grant (set :unsafe-native)))"#
        )
        .contains("rejects backend :native")
    );

    // 2. with-foreign-session + ForeignOpen/ForeignCall + call-time revocation (even via captured fn!)
    let session_res = eval(
        r#"
        (let* ((add-desc {:module "arith" :name "add" :arity 2})
               (manifest {:module "arith"
                          :backend :native
                          :mode :static
                          :digest "sha256:deadbeef"
                          :exports {:add add-desc}})
               (grant (ffi/make-grant (set :unsafe-native))))
          (handle
            (ffi/with-foreign-session (sess manifest :desktop-native grant)
              (let* ((captured-add (fn (a b) (ffi/foreign-call sess add-desc [a b])))
                     (r1 (call captured-add 20 22)))
                (ffi/revoke-grant! grant)
                (let ((r2 (try (call captured-add 1 2)
                            (catch any _ :revoked))))
                  [r1 r2])))
            (ffi/ForeignOpen (req)
              (let ((m (slot-value req :manifest))
                    (t (slot-value req :target))
                    (g (slot-value req :grant)))
                (ffi/validate-manifest m t g)
                (resume (make-instance ffi/ForeignSession
                          :module-name (get m :module)
                          :backend (get m :backend)
                          :manifest m
                          :grant g
                          :grant-gen (slot-value g :generation)))))
            (ffi/ForeignCall (req)
              (let ((args (slot-value req :args)))
                (resume (+ (nth args 0) (nth args 1)))))))
        "#,
    );
    assert_eq!(
        session_res,
        Value::Vector(std::sync::Arc::new(im::vector![
            Value::Integer(42),
            Value::Keyword("revoked".into()),
        ]))
    );

    // 3. map-memory root lease, derived view revocation on close, and physical-borrow guard
    let mem_res = eval(
        r#"
        (let* ((backing (bytes [0 0 1 2 3 4 5 6]))
               (handle (ffi/make-memory-handle backing :read))
               (region (ffi/map-memory handle :offset 2 :length 4 :access :read))
               (part (view (ffi/region-bytes region) :start 0 :end 2 :as :u16 :endian :little))
               (read-ok [(size part) (count part) (get part 0)])
               (reclaim-blocked (try (ffi/reclaim-memory! handle) (catch any _ :blocked)))
               (_ (close region))
               (after-close-err (try (size part) (catch any _ :revoked)))
               (reclaim-ok (ffi/reclaim-memory! handle)))
          [read-ok reclaim-blocked after-close-err reclaim-ok])
        "#,
    );
    assert_eq!(
        format!("{mem_res}"),
        "[[2 1 513] :blocked :revoked :reclaimed]"
    );

    // Out-of-bounds map-memory rejected
    let e_map_oob = eval_err(
        r#"(let ((h (ffi/make-memory-handle (bytes [0 1 2 3 4 5 6 7]) :read)))
             (ffi/map-memory h :offset 5 :length 4 :access :read))"#,
    );
    assert!(e_map_oob.contains("out-of-bounds"), "{e_map_oob}");
}
