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
use zio_zbw::DecodeLimits;
use zio_zbw::container::{ContainerBuilder, PayloadKind, header_flags, section_id};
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
    .expect("require std/foreign & std/zbw2");

    let eval = |src: &str| {
        bytecode::run_source(&ctx, "ac6-zio.zio", src)
            .unwrap_or_else(|e| panic!("VM eval failed:\n{src}\nerror: {e}"))
    };
    let eval_err = |src: &str| match bytecode::run_source(&ctx, "ac6-zio-err.zio", src) {
        Ok(v) => panic!("expected error, got {v:?} for:\n{src}"),
        Err(e) => format!("{e}"),
    };

    // ── TASK-31.6: Real Host Authority, Launcher Ceiling, SHA-256 & FFI_MANIFEST ──

    // 1. Launcher capability ceiling blocks minting capabilities outside ceiling
    let e_ceil = eval_err(
        r#"
        (do
          (ffi/set-host-capability-ceiling! (set :host-only))
          (let ((res (try (ffi/make-grant (set :unsafe-native))
                       (catch any e
                         (ffi/set-host-capability-ceiling! nil)
                         (error 'TestCaught (str e))))))
            (ffi/set-host-capability-ceiling! nil)
            res))
        "#,
    );
    assert!(e_ceil.contains("launcher ceiling"), "{e_ceil}");
    eval("(ffi/set-host-capability-ceiling! nil)");

    // 2. Manifest pre-check, target profile pruning, forged grant, bad digest, missing FFI_MANIFEST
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
    // Forged plain map claiming :unsafe-native MUST be rejected by Rust host!
    assert!(
        eval_err(
            r#"(ffi/validate-manifest {:module "arith" :backend :native :digest "sha256:abc" :exports {}} :desktop-native {:zbw/host-grant true :id 9999 :secret 0 :capabilities (set :unsafe-native)})"#
        )
        .contains("CapabilityDenied")
    );
    assert!(
        eval_err(
            r#"(ffi/validate-manifest {:module "arith" :backend :native :digest "sha256:abc" :exports {}} :desktop-native {:capabilities (set :unsafe-native)})"#
        )
        .contains("forged")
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

    // Real SHA-256 locked artifact verification & ZBW2 FFI_MANIFEST (0x0007) section check
    let e_bad_digest = eval_err(
        r#"
        (let ((_ (ffi/register-locked-artifact! "locked-mod" (bytes "real-binary-v1")))
              (g (ffi/make-grant (set :unsafe-native))))
          (ffi/open-host-session
            {:module "locked-mod"
             :backend :native
             :mode :static
             :digest "sha256:0000000000000000"
             :exports {:add {:module "locked-mod" :name "add" :arity 2 :abi :c :ownership :value}}}
            :desktop-native
            g))
        "#,
    );
    assert!(e_bad_digest.contains("digest mismatch"), "{e_bad_digest}");

    let to_zio_bytes = |raw: &[u8]| -> String {
        let items: Vec<String> = raw.iter().map(|b| b.to_string()).collect();
        format!("(bytes [{}])", items.join(" "))
    };
    let bad_container_raw = ContainerBuilder::new(PayloadKind::Module, 1)
        .with_flags(header_flags::HAS_CHECKSUM)
        .add_section(section_id::STRING_POOL, 0, 3, b"\x00".to_vec())
        .expect("add section")
        .finish()
        .expect("build bad container");
    let ok_container_raw = ContainerBuilder::new(PayloadKind::Module, 1)
        .with_flags(header_flags::HAS_CHECKSUM)
        .add_section(section_id::FFI_MANIFEST, 0, 3, b"ffi-manifest-v1".to_vec())
        .expect("add section")
        .finish()
        .expect("build ok container");

    let e_missing_sec = eval_err(&format!(
        r#"
        (let* ((digest (ffi/register-locked-artifact! "sec-mod" (bytes "real-binary-v2")))
               (bad-container {bad_container})
               (g (ffi/make-grant (set :unsafe-native))))
          (ffi/open-host-session
            {{:module "sec-mod"
              :backend :native
              :mode :static
              :digest digest
              :container-bytes bad-container
              :exports {{:add {{:module "sec-mod" :name "add" :arity 2 :abi :c :ownership :value}}}}}}
            :desktop-native
            g))
        "#,
        bad_container = to_zio_bytes(&bad_container_raw),
    ));
    assert!(e_missing_sec.contains("FFI_MANIFEST"), "{e_missing_sec}");

    // 3. Real Host Provider: reject unregistered export, wrong generation, and pre-call revocation
    //    with committed-calls == 0 on ALL failure paths; optional binding preserves fn name!
    let host_provider_res = eval(&format!(
        r#"
        (let* ((digest (ffi/register-locked-artifact! "arith" (bytes "arith-native-v1")))
               (ok-container {ok_container})
               (add-desc {{:module "arith" :name "add" :arity 2 :abi :c :ownership :value}})
               (unreg-desc {{:module "arith" :name "secret_unregistered" :arity 0}})
               (manifest {{:module "arith"
                           :backend :native
                           :mode :static
                           :digest digest
                           :container-bytes ok-container
                           :exports {{:add add-desc}}}})
               (grant (ffi/make-grant (set :unsafe-native)))
               (sess (ffi/open-host-session manifest :desktop-native grant))
               ;; Failure 1: unregistered export -> committed-calls stays 0
               (e-unreg (try (ffi/host-provider-call sess unreg-desc [] (fn () 999))
                          (catch any _ :rejected-unreg)))
               (c0 (get (ffi/session-stats sess) :committed-calls))
               ;; Failure 2: wrong arity -> committed-calls stays 0
               (e-arity (try (ffi/host-provider-call sess add-desc [1] (fn (a b) (+ a b)))
                          (catch any _ :rejected-arity)))
               (c1 (get (ffi/session-stats sess) :committed-calls))
               ;; Valid call via ForeignEffect + host-provider-call -> committed-calls becomes 1
               (r1 (handle
                     (ffi/foreign-call sess add-desc [20 22])
                     (ffi/ForeignCall (req)
                       (resume (ffi/host-provider-call
                                 (slot-value req :session)
                                 (slot-value req :export-desc)
                                 (slot-value req :args)
                                 (fn (a b) (+ a b)))))))
               (c2 (get (ffi/session-stats sess) :committed-calls))
               ;; Optional binding preserves function name after revocation!
               (opt-fn (ffi/make-optional-binding "arith/add" sess add-desc))
               (_ (ffi/revoke-grant! grant))
               (e-revoked (try (ffi/host-provider-call sess add-desc [1 2] (fn (a b) (+ a b)))
                            (catch any _ :revoked)))
               (c3 (get (ffi/session-stats sess) :committed-calls))
               (e-opt-name (try (call opt-fn 1 2)
                             (catch any e (str e)))))
          (ffi/foreign--close-session! sess)
          [[e-unreg c0 e-arity c1 r1 c2 e-revoked c3] e-opt-name])
        "#,
        ok_container = to_zio_bytes(&ok_container_raw),
    ));
    let rendered = format!("{host_provider_res}");
    assert!(
        rendered.starts_with("[[:rejected-unreg 0 :rejected-arity 0 42 1 :revoked 1] "),
        "unexpected host_provider_res: {rendered}"
    );
    assert!(
        rendered.contains("arith/add"),
        "optional binding error must preserve function name: {rendered}"
    );

    // ── TASK-31.7: Zero-Copy Shared Mapping, Read-Only Enforcement & Physical Lease Pinning ──

    let mem_res = eval(
        r#"
        (let* ((backing (let ((b (byte-builder--new 8))) (append! b (bytes [0 0 1 2 3 4 5 6])) b))
               (handle (ffi/make-memory-handle backing :read :cpu))
               (region (ffi/map-memory handle :offset 2 :length 4 :access :read :align 2))
               (rbytes (ffi/region-bytes region))
               (rbytes-type (type rbytes))
               (part (view rbytes :start 0 :end 2 :as :u16 :endian :little))
               (explicit-snap (copy rbytes))
               ;; Provider legally mutates backing[2] from 1 -> 99:
               ;; live shared mapping & derived view MUST see 99, while explicit copy still sees 1!
               (_ (encode! backing :u8 99 :at 2))
               (seen-live (decode rbytes :u8 0))
               (seen-derived (get part 0)) ;; 99 + (2 << 8) = 611
               (seen-copy (decode explicit-snap :u8 0))
               ;; Read-only enforcement on region-bytes AND derived alias (no Builder to bypass!)
               (ro-err-1 (try (encode! rbytes :u8 7 :at 0) (catch any _ :ro-blocked)))
               (ro-err-2 (try (encode! part :u8 7 :at 0) (catch any _ :ro-blocked)))
               ;; Cross-process reconstructible lease identity (no raw pointers)
               (ident (ffi/region-lease-identity region))
               ;; Pin an external device/process physical borrow
               (_ (ffi/begin-physical-access! handle))
               ;; Logical close immediately revokes region & derived view (double close is idempotent)
               (_ (close region))
               (_ (close region))
               (after-close-err (try (size part) (catch any _ :revoked)))
               ;; Even after logical close, active physical device borrow STILL blocks reclaim!
               (reclaim-still-blocked (try (ffi/reclaim-memory! handle) (catch any _ :dma-blocked)))
               ;; Late release for stale generation does NOT affect anything
               (_ (ffi/release-lease! (get ident :lease-id) 9999))
               ;; Device completes physical access -> reclaim now succeeds!
               (_ (ffi/end-physical-access! handle))
               (reclaim-ok (ffi/reclaim-memory! handle)))
          [rbytes-type seen-live seen-derived seen-copy ro-err-1 ro-err-2
           after-close-err reclaim-still-blocked reclaim-ok])
        "#,
    );
    assert_eq!(
        format!("{mem_res}"),
        "[:byte-view 99 611 1 :ro-blocked :ro-blocked :revoked :dma-blocked :reclaimed]"
    );

    // Out-of-bounds, unaligned, and incompatible GPU device memory rejections + explicit copy
    assert!(
        eval_err(
            r#"(let ((h (ffi/make-memory-handle (bytes [0 1 2 3 4 5 6 7]) :read :cpu)))
                 (ffi/map-memory h :offset 5 :length 4 :access :read))"#
        )
        .contains("out-of-bounds")
    );
    assert!(
        eval_err(
            r#"(let ((h (ffi/make-memory-handle (bytes [0 1 2 3 4 5 6 7]) :read :cpu)))
                 (ffi/map-memory h :offset 2 :length 4 :access :read :align 4))"#
        )
        .contains("unaligned-mapping")
    );
    assert!(
        eval_err(
            r#"(let ((h (ffi/make-memory-handle (bytes [0 1 2 3 4 5 6 7]) :read :gpu)))
                 (ffi/map-memory h :offset 0 :length 4 :access :read :device :cpu))"#
        )
        .contains("IncompatibleDeviceMemory")
    );
    let gpu_copy_ok = eval(
        r#"(let* ((h (ffi/make-memory-handle (bytes [10 20 30 40]) :read :gpu))
                  (r (ffi/map-memory h :offset 0 :length 4 :access :read :device :cpu :copy-on-incompatible true))
                  (v (decode (ffi/region-bytes r) :u8 1)))
             (close r)
             (ffi/reclaim-memory! h)
             [v (slot-value r :copied)])"#,
    );
    assert_eq!(format!("{gpu_copy_ok}"), "[20 true]");
}
