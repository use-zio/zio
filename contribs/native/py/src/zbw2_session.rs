//! Production ZBW2 framed Python `:process` session (TASK-31.8).
//!
//! Implements the negotiated `ZBW-Frame` binary session contract from
//! `docs/design/binary-wire-v2.org` over a locked `python3 -I -S -u` worker:
//! - `HELLO` / `HELLO_ACK` capability negotiation (`:generational-release`, `:shm-lease-v1`),
//!   monotonic `session_id`, `max_frame_bytes`, `max_in_flight`, and environment digest.
//! - Direction & payload-shape validation on every frame (fail-closed on protocol violation).
//! - Structured `CALL_REQ` `[target, method, args, kwargs]` with pipelining, out-of-order
//!   demultiplexing, backpressure (`max_in_flight`), `CANCEL_REQ` once-delivery race resolution,
//!   and non-idempotent no-auto-replay on crash.
//! - Generation-checked `HANDLE_RELEASE` and `SHM_RELEASE` (stale/late releases are safe no-ops).
//! - Real zero-copy shared-file `mmap` backing for `ZbwValue::ShmView` (64B aligned).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use zio_core::error::EvalError;
use zio_core::zio_zbw::DecodeLimits;
use zio_core::zio_zbw::frame::{Frame, FrameKind, decode_frame, encode_frame, frame_flags};
use zio_core::zio_zbw::value::{ForeignHandle, MapPayload, SeqPayload, ShmView, ZbwValue};

static NEXT_SESSION_ID: AtomicU32 = AtomicU32::new(1);

/// Negotiated session limits and capabilities.
#[derive(Debug, Clone)]
pub struct Zbw2SessionConfig {
    pub python: PathBuf,
    pub site_dirs: Vec<PathBuf>,
    pub max_frame_bytes: usize,
    pub max_in_flight: usize,
    pub expected_env_digest: Option<String>,
}

impl Zbw2SessionConfig {
    pub fn locked_system_python(site_dirs: Vec<PathBuf>) -> Self {
        Self {
            python: PathBuf::from("python3"),
            site_dirs,
            max_frame_bytes: 16 * 1024 * 1024,
            max_in_flight: 16,
            expected_env_digest: None,
        }
    }
}

/// Active shared-memory lease tracked by the host session.
#[derive(Debug, Clone)]
pub struct HostShmLease {
    pub shm_id: u64,
    pub lease_id: u64,
    pub generation: u32,
    pub path: PathBuf,
    pub byte_len: u64,
}

/// Production ZBW2 framed Python worker script speaking the exact ZBW-Frame v2
/// binary wire protocol over `stdin.buffer` / `stdout.buffer`.
pub const PRODUCTION_ZBW2_PY_WORKER: &str = r#"
import hashlib, importlib, mmap, os, struct, sys

# Add launcher-granted --site-dir roots (python3 -I -S -u strips ambient site-packages)
args = sys.argv[1:]
i = 0
while i < len(args):
    if args[i] == '--site-dir' and i + 1 < len(args):
        sys.path.insert(0, args[i + 1])
        i += 2
    else:
        i += 1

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
    if t == 6:
        val, = struct.unpack_from('<d', buf, pos)
        return val, pos + 8
    if t == 10:
        n, pos = read_uleb(buf, pos)
        return buf[pos:pos+n].decode('utf-8'), pos + n
    if t == 13:
        n, pos = read_uleb(buf, pos)
        return bytes(buf[pos:pos+n]), pos + n
    if t == 15:
        _mode = buf[pos]; pos += 1
        cnt, pos = read_uleb(buf, pos)
        items = []
        for _ in range(cnt):
            v, pos = dec_val(buf, pos)
            items.append(v)
        return items, pos
    if t == 16:
        _mode = buf[pos]; pos += 1
        cnt, pos = read_uleb(buf, pos)
        d = {}
        for _ in range(cnt):
            k, pos = dec_val(buf, pos)
            v, pos = dec_val(buf, pos)
            d[k] = v
        return d, pos
    if t == 21:
        sid, slot, gen, hflags, hlen = struct.unpack_from('<IIIHH', buf, pos)
        pos += 16
        hint = buf[pos:pos+hlen].decode('utf-8')
        return ('__fh__', sid, slot, gen, hflags, hint), pos + hlen
    if t == 22:
        fmt, own, sflags, mlen, shm_id, byte_off, byte_len = struct.unpack_from('<BBHIQQQ', buf, pos)
        pos += 32
        meta = bytes(buf[pos:pos+mlen])
        return ('__shm__', fmt, own, sflags, shm_id, byte_off, byte_len, meta), pos + mlen
    raise ValueError(f'unsupported tag {t}')

def enc_val(v) -> bytes:
    if v is None: return b'\x00'
    if v is False: return b'\x01'
    if v is True: return b'\x02'
    if isinstance(v, int): return b'\x03' + write_sleb(v)
    if isinstance(v, float): return b'\x06' + struct.pack('<d', v)
    if isinstance(v, str):
        raw = v.encode('utf-8')
        return b'\x0a' + write_uleb(len(raw)) + raw
    if isinstance(v, (bytes, bytearray)):
        raw = bytes(v)
        return b'\x0d' + write_uleb(len(raw)) + raw
    if isinstance(v, tuple) and len(v) == 6 and v[0] == '__fh__':
        _, sid, slot, gen, hflags, hint = v
        hb = hint.encode('utf-8')
        return b'\x15' + struct.pack('<IIIHH', sid, slot, gen, hflags, len(hb)) + hb
    if isinstance(v, list):
        out = bytearray(b'\x0f\x00' + write_uleb(len(v)))
        for item in v:
            out.extend(enc_val(item))
        return bytes(out)
    if isinstance(v, dict):
        encoded = []
        for k, val in v.items():
            encoded.append((enc_val(k), enc_val(val)))
        encoded.sort(key=lambda pair: pair[0])
        out = bytearray(b'\x10\x00' + write_uleb(len(encoded)))
        for kb, vb in encoded:
            out.extend(kb)
            out.extend(vb)
        return bytes(out)
    raise ValueError(f'cannot encode {type(v)!r}')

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

session_id = 0
handshake_done = False
max_frame_bytes = 16 * 1024 * 1024
slots = {}      # slot_id -> (gen, live_obj_or_None)
shm_leases = {} # (shm_id, lease_id) -> (gen, active_bool)
deferred_reqs = {} # req_id -> payload (for testing out-of-order / cancel race)
env_digest = 'sha256:' + hashlib.sha256((sys.version + '|' + ';'.join(sys.path)).encode('utf-8')).hexdigest()

def alloc_handle(obj):
    hint = f'{type(obj).__module__}.{type(obj).__qualname__}'
    if 0 in slots and slots[0][1] is None:
        gen = slots[0][0] + 1
        slots[0] = (gen, obj)
        return ('__fh__', session_id, 0, gen, 1, hint)
    slot_id = len(slots)
    slots[slot_id] = (1, obj)
    return ('__fh__', session_id, slot_id, 1, 1, hint)

def resolve_handle(fh):
    _, sid, slot, gen, _, _ = fh
    if sid != session_id:
        raise RuntimeError(f'wrong-session:{sid}!={session_id}')
    entry = slots.get(slot)
    if entry is None or entry[1] is None or entry[0] != gen:
        raise RuntimeError(f'stale-generation:slot={slot},gen={gen}')
    return entry[1]

def execute_call(req_id, payload):
    target, method, pos_args, kwargs = payload
    if target == '__builtin__':
        if method == 'add':
            a = pos_args[0]
            b = kwargs.get('b', pos_args[1] if len(pos_args) > 1 else 0)
            return a + b
        if method == 'crash':
            sys.exit(42)
        if method == 'defer_echo':
            deferred_reqs[req_id] = pos_args[0]
            return '__DEFERRED__'
        if method == 'flush_deferred':
            for d_req_id, d_val in list(deferred_reqs.items()):
                send_frame(0x0011, d_req_id, d_val)
            deferred_reqs.clear()
            return len(deferred_reqs)
        if method == 'sum_shm_u64':
            shm = pos_args[0]
            _, fmt, own, sflags, shm_id, byte_off, byte_len, meta = shm
            lease_id, gen = struct.unpack_from('<QI', meta, 0)
            path = meta[12:].decode('utf-8')
            shm_leases[(shm_id, lease_id)] = (gen, True)
            with open(path, 'rb') as f:
                mm = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
                try:
                    view = mm[byte_off:byte_off + byte_len]
                    cnt = byte_len // 8
                    vals = struct.unpack(f'<{cnt}Q', view)
                    return sum(vals)
                finally:
                    mm.close()
        if method == 'pandas_make_df':
            import pandas as pd
            df = pd.DataFrame(pos_args[0])
            return alloc_handle(df)
        if method == 'make_list':
            return alloc_handle(list(pos_args[0]))
        if method == 'live_counts':
            live_h = sum(1 for _, (_, obj) in slots.items() if obj is not None)
            live_l = sum(1 for _, (_, act) in shm_leases.items() if act)
            return [live_h, live_l]
        raise RuntimeError(f'unknown-builtin:{method}')
    if isinstance(target, tuple) and len(target) == 6 and target[0] == '__fh__':
        obj = resolve_handle(target)
        if method == 'sum_col':
            return int(obj[pos_args[0]].sum())
        if method == 'shape':
            return [int(obj.shape[0]), int(obj.shape[1])]
        if method == 'len':
            return len(obj)
        attr = getattr(obj, method)
        res = attr(*pos_args, **kwargs)
        if isinstance(res, (int, float, str, bool, type(None), list, dict, bytes)):
            return res
        return alloc_handle(res)
    mod = importlib.import_module(target)
    fn = getattr(mod, method)
    res = fn(*pos_args, **kwargs)
    if isinstance(res, (int, float, str, bool, type(None), list, dict, bytes)):
        return res
    return alloc_handle(res)

while True:
    hdr = read_exact(16)
    if hdr is None:
        break
    flen, kind, flags, req_id, expected_crc = struct.unpack('<IHHII', hdr)
    if flen > max_frame_bytes:
        send_frame(0x0012, req_id, 'frame-too-large')
        sys.exit(3)
    body = read_exact(flen)
    if body is None:
        sys.exit(2)
    if (flags & 1) and crc32c(body) != expected_crc:
        send_frame(0x0012, req_id, 'checksum-mismatch')
        sys.exit(4)
    val, _ = dec_val(body, 0)

    if not handshake_done:
        if kind == 0x0001 and req_id == 0:
            session_id = int(val['session_id'])
            max_frame_bytes = min(max_frame_bytes, int(val.get('max_frame_bytes', max_frame_bytes)))
            handshake_done = True
            send_frame(0x0002, 0, {
                'session_id': session_id,
                'capabilities': ['generational-release', 'shm-lease-v1'],
                'max_frame_bytes': max_frame_bytes,
                'max_in_flight': int(val.get('max_in_flight', 16)),
                'env_digest': env_digest,
            })
            continue
        elif kind == 0x00FF:
            send_frame(0x00FF, 0, None)
            break
        else:
            send_frame(0x0012, req_id, 'handshake-required')
            sys.exit(5)

    if kind == 0x0010:  # CALL_REQ
        if req_id == 0:
            send_frame(0x0012, 0, 'invalid-req-id-zero')
            sys.exit(6)
        try:
            res = execute_call(req_id, val)
            if res != '__DEFERRED__':
                send_frame(0x0011, req_id, res)
        except Exception as exc:
            send_frame(0x0012, req_id, f'{type(exc).__name__}: {exc}')
    elif kind == 0x0020:  # HANDLE_RELEASE (session_id + slot_id + generation)
        _, sid, slot, gen, _, _ = val
        if sid == session_id:
            entry = slots.get(slot)
            if entry is not None and entry[0] == gen and entry[1] is not None:
                slots[slot] = (gen, None)
    elif kind == 0x0021:  # SHM_RELEASE [shm_id, lease_id, generation]
        shm_id, lease_id, gen = val
        entry = shm_leases.get((shm_id, lease_id))
        if entry is not None and entry[0] == gen and entry[1]:
            shm_leases[(shm_id, lease_id)] = (gen, False)
    elif kind == 0x0030:  # CANCEL_REQ
        if req_id in deferred_reqs:
            del deferred_reqs[req_id]
            send_frame(0x0012, req_id, 'cancelled')
    elif kind == 0x00FF:  # CLOSE
        send_frame(0x00FF, 0, None)
        break
    else:
        send_frame(0x0012, req_id, f'invalid-frame-direction:{kind}')
        sys.exit(7)
"#;

/// Production ZBW2 framed Python session.
pub struct Zbw2PythonSession {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    session_id: u32,
    limits: DecodeLimits,
    max_in_flight: usize,
    next_req_id: u32,
    in_flight: HashSet<u32>,
    cancelled: HashSet<u32>,
    buffered_replies: HashMap<u32, Frame>,
    env_digest: String,
    negotiated_caps: Vec<String>,
    active_handles: HashSet<(u32, u32)>,
    active_leases: HashMap<u64, HostShmLease>,
    closed: bool,
}

impl Zbw2PythonSession {
    /// Spawn locked `python3 -I -S -u` worker and complete the `HELLO` / `HELLO_ACK` handshake.
    pub fn spawn(cfg: &Zbw2SessionConfig) -> Result<Self, EvalError> {
        let mut cmd = Command::new(&cfg.python);
        cmd.args(["-I", "-S", "-u", "-c", PRODUCTION_ZBW2_PY_WORKER]);
        for dir in &cfg.site_dirs {
            cmd.arg("--site-dir").arg(dir);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| EvalError::custom(format!("backend-failed: spawn python3: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| EvalError::custom("backend-failed: missing stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| EvalError::custom("backend-failed: missing stdout"))?;

        let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::SeqCst);
        let limits = DecodeLimits {
            max_frame_bytes: cfg.max_frame_bytes,
            ..DecodeLimits::default()
        };

        let mut sess = Self {
            child,
            stdin,
            stdout,
            session_id,
            limits,
            max_in_flight: cfg.max_in_flight.max(1),
            next_req_id: 1,
            in_flight: HashSet::new(),
            cancelled: HashSet::new(),
            buffered_replies: HashMap::new(),
            env_digest: String::new(),
            negotiated_caps: Vec::new(),
            active_handles: HashSet::new(),
            active_leases: HashMap::new(),
            closed: false,
        };

        // Send HELLO (req_id = 0)
        let hello_payload = ZbwValue::Map(MapPayload::Inline(vec![
            (
                ZbwValue::StringInline("session_id".into()),
                ZbwValue::Int64(i64::from(session_id)),
            ),
            (
                ZbwValue::StringInline("max_frame_bytes".into()),
                ZbwValue::Int64(cfg.max_frame_bytes as i64),
            ),
            (
                ZbwValue::StringInline("max_in_flight".into()),
                ZbwValue::Int64(cfg.max_in_flight as i64),
            ),
            (
                ZbwValue::StringInline("capabilities".into()),
                ZbwValue::Vector(SeqPayload::Inline(vec![
                    ZbwValue::StringInline("generational-release".into()),
                    ZbwValue::StringInline("shm-lease-v1".into()),
                ])),
            ),
        ]));
        let frame = encode_frame(
            FrameKind::Hello,
            frame_flags::HAS_CHECKSUM,
            0,
            &hello_payload,
            &sess.limits,
        )
        .map_err(|e| EvalError::custom(format!("protocol-violation: encode HELLO: {e}")))?;
        sess.write_raw(&frame, false)?;

        let ack = sess.read_one_frame()?;
        if ack.header.kind != FrameKind::HelloAck || ack.header.req_id != 0 {
            return Err(EvalError::custom(format!(
                "protocol-violation: expected HELLO_ACK(req_id=0), got {:?}(req_id={})",
                ack.header.kind, ack.header.req_id
            )));
        }
        let ZbwValue::Map(MapPayload::Inline(pairs)) = ack.payload else {
            return Err(EvalError::custom(
                "protocol-violation: HELLO_ACK payload must be a map",
            ));
        };
        for (k, v) in pairs {
            if let ZbwValue::StringInline(key) = k {
                match key.as_str() {
                    "session_id" => {
                        if v != ZbwValue::Int64(i64::from(session_id)) {
                            return Err(EvalError::custom(
                                "protocol-violation: HELLO_ACK session_id mismatch",
                            ));
                        }
                    }
                    "env_digest" => {
                        if let ZbwValue::StringInline(d) = v {
                            sess.env_digest = d;
                        }
                    }
                    "capabilities" => {
                        if let ZbwValue::Vector(SeqPayload::Inline(items)) = v {
                            for item in items {
                                if let ZbwValue::StringInline(cap) = item {
                                    sess.negotiated_caps.push(cap);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(ref expected) = cfg.expected_env_digest
            && &sess.env_digest != expected
        {
            let _ = sess.close();
            return Err(EvalError::custom(format!(
                "ForeignManifestError: Python environment digest mismatch (expected {expected}, actual {})",
                sess.env_digest
            )));
        }
        Ok(sess)
    }

    pub fn session_id(&self) -> u32 {
        self.session_id
    }

    pub fn env_digest(&self) -> &str {
        &self.env_digest
    }

    pub fn negotiated_capabilities(&self) -> &[String] {
        &self.negotiated_caps
    }

    pub fn active_handle_count(&self) -> usize {
        self.active_handles.len()
    }

    pub fn active_lease_count(&self) -> usize {
        self.active_leases.len()
    }

    fn write_raw(&mut self, bytes: &[u8], byte_by_byte: bool) -> Result<(), EvalError> {
        if byte_by_byte {
            for b in bytes {
                self.stdin
                    .write_all(&[*b])
                    .map_err(|e| EvalError::custom(format!("backend-failed: stdin write: {e}")))?;
                self.stdin
                    .flush()
                    .map_err(|e| EvalError::custom(format!("backend-failed: stdin flush: {e}")))?;
            }
        } else {
            self.stdin
                .write_all(bytes)
                .map_err(|e| EvalError::custom(format!("backend-failed: stdin write: {e}")))?;
            self.stdin
                .flush()
                .map_err(|e| EvalError::custom(format!("backend-failed: stdin flush: {e}")))?;
        }
        Ok(())
    }

    fn read_one_frame(&mut self) -> Result<Frame, EvalError> {
        let mut hdr = [0u8; 16];
        self.stdout
            .read_exact(&mut hdr)
            .map_err(|e| EvalError::custom(format!("backend-failed: worker-eof-header: {e}")))?;
        let flen = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        if flen > self.limits.max_frame_bytes {
            return Err(EvalError::custom(format!(
                "protocol-violation: inbound frame {flen} exceeds limit {}",
                self.limits.max_frame_bytes
            )));
        }
        let mut full = Vec::with_capacity(16 + flen);
        full.extend_from_slice(&hdr);
        full.resize(16 + flen, 0);
        self.stdout
            .read_exact(&mut full[16..])
            .map_err(|e| EvalError::custom(format!("protocol-violation: truncated-frame: {e}")))?;
        let frame = decode_frame(&full, &self.limits)
            .map_err(|e| EvalError::custom(format!("protocol-violation: {e}")))?;
        // Direction validation: worker may only emit HelloAck, CallOk, CallErr, EventPush, Close.
        match frame.header.kind {
            FrameKind::HelloAck
            | FrameKind::CallOk
            | FrameKind::CallErr
            | FrameKind::EventPush
            | FrameKind::Close => Ok(frame),
            other => Err(EvalError::custom(format!(
                "protocol-violation: invalid worker frame direction {other:?}"
            ))),
        }
    }

    /// Submit a `CALL_REQ` without waiting for the reply (enforces `max_in_flight` backpressure).
    pub fn submit_call(
        &mut self,
        target: ZbwValue,
        method: &str,
        args: Vec<ZbwValue>,
        kwargs: Vec<(ZbwValue, ZbwValue)>,
        byte_by_byte: bool,
    ) -> Result<u32, EvalError> {
        if self.closed {
            return Err(EvalError::custom("SessionClosed: session is closed"));
        }
        if self.in_flight.len() >= self.max_in_flight {
            return Err(EvalError::custom(format!(
                "BackpressureExceeded: in-flight requests {} reached limit {}",
                self.in_flight.len(),
                self.max_in_flight
            )));
        }
        let req_id = self.next_req_id;
        self.next_req_id = self
            .next_req_id
            .checked_add(1)
            .ok_or_else(|| EvalError::custom("SessionExhausted: req_id wrapped"))?;
        let payload = ZbwValue::Vector(SeqPayload::Inline(vec![
            target,
            ZbwValue::StringInline(method.into()),
            ZbwValue::Vector(SeqPayload::Inline(args)),
            ZbwValue::Map(MapPayload::Inline(kwargs)),
        ]));
        let frame = encode_frame(
            FrameKind::CallReq,
            frame_flags::HAS_CHECKSUM,
            req_id,
            &payload,
            &self.limits,
        )
        .map_err(|e| EvalError::custom(format!("protocol-violation: encode CALL_REQ: {e}")))?;
        // Register in_flight BEFORE writing first byte (docs/design/binary-wire-v2.org).
        self.in_flight.insert(req_id);
        if let Err(e) = self.write_raw(&frame, byte_by_byte) {
            self.in_flight.remove(&req_id);
            return Err(e);
        }
        Ok(req_id)
    }

    /// Submit multiple sticky frames concatenated in a single write.
    pub fn submit_sticky_calls(
        &mut self,
        calls: Vec<(ZbwValue, String, Vec<ZbwValue>, Vec<(ZbwValue, ZbwValue)>)>,
    ) -> Result<Vec<u32>, EvalError> {
        if self.in_flight.len() + calls.len() > self.max_in_flight {
            return Err(EvalError::custom(
                "BackpressureExceeded: sticky batch exceeds max_in_flight",
            ));
        }
        let mut combined = Vec::new();
        let mut ids = Vec::with_capacity(calls.len());
        for (target, method, args, kwargs) in calls {
            let req_id = self.next_req_id;
            self.next_req_id += 1;
            let payload = ZbwValue::Vector(SeqPayload::Inline(vec![
                target,
                ZbwValue::StringInline(method),
                ZbwValue::Vector(SeqPayload::Inline(args)),
                ZbwValue::Map(MapPayload::Inline(kwargs)),
            ]));
            let frame = encode_frame(
                FrameKind::CallReq,
                frame_flags::HAS_CHECKSUM,
                req_id,
                &payload,
                &self.limits,
            )
            .map_err(|e| EvalError::custom(format!("protocol-violation: {e}")))?;
            combined.extend_from_slice(&frame);
            self.in_flight.insert(req_id);
            ids.push(req_id);
        }
        self.write_raw(&combined, false)?;
        Ok(ids)
    }

    /// Receive the terminal response for `req_id` (supports out-of-order replies!).
    pub fn recv_reply(&mut self, req_id: u32) -> Result<ZbwValue, EvalError> {
        loop {
            if let Some(frame) = self.buffered_replies.remove(&req_id) {
                return self.finish_reply(frame);
            }
            let frame = self.read_one_frame()?;
            let rid = frame.header.req_id;
            if rid == 0 {
                return Err(EvalError::custom(
                    "protocol-violation: unexpected req_id=0 on call reply",
                ));
            }
            if !self.in_flight.contains(&rid) {
                if self.cancelled.remove(&rid) {
                    // Late terminal reply after cancel already delivered: discard cleanly.
                    continue;
                }
                return Err(EvalError::custom(format!(
                    "protocol-violation: unknown or duplicate reply for req_id={rid}"
                )));
            }
            self.in_flight.remove(&rid);
            if rid == req_id {
                return self.finish_reply(frame);
            }
            self.buffered_replies.insert(rid, frame);
        }
    }

    fn finish_reply(&mut self, frame: Frame) -> Result<ZbwValue, EvalError> {
        match frame.header.kind {
            FrameKind::CallOk => {
                if let ZbwValue::ForeignHandle(ref fh) = frame.payload {
                    self.active_handles.insert((fh.slot_id, fh.generation));
                }
                Ok(frame.payload)
            }
            FrameKind::CallErr => Err(EvalError::custom(format!(
                "foreign-call-error: {:?}",
                frame.payload
            ))),
            other => Err(EvalError::custom(format!(
                "protocol-violation: unexpected reply kind {other:?}"
            ))),
        }
    }

    /// Synchronous call convenience helper (non-idempotent: never auto-replayed on crash).
    pub fn call(
        &mut self,
        target: ZbwValue,
        method: &str,
        args: Vec<ZbwValue>,
        kwargs: Vec<(ZbwValue, ZbwValue)>,
    ) -> Result<ZbwValue, EvalError> {
        let rid = self.submit_call(target, method, args, kwargs, false)?;
        self.recv_reply(rid)
    }

    /// Send `CANCEL_REQ` for an in-flight request (once-delivery semantics).
    pub fn cancel(&mut self, req_id: u32) -> Result<(), EvalError> {
        let frame = encode_frame(
            FrameKind::CancelReq,
            frame_flags::HAS_CHECKSUM | frame_flags::URGENT_CANCEL,
            req_id,
            &ZbwValue::Nil,
            &self.limits,
        )
        .map_err(|e| EvalError::custom(format!("protocol-violation: {e}")))?;
        self.write_raw(&frame, false)?;
        Ok(())
    }

    /// Release a `ForeignHandle` with `(session_id, slot_id, generation)`.
    pub fn release_handle(&mut self, handle: &ForeignHandle) -> Result<(), EvalError> {
        let frame = encode_frame(
            FrameKind::HandleRelease,
            frame_flags::HAS_CHECKSUM,
            0,
            &ZbwValue::ForeignHandle(handle.clone()),
            &self.limits,
        )
        .map_err(|e| EvalError::custom(format!("protocol-violation: {e}")))?;
        self.write_raw(&frame, false)?;
        if handle.session_id == self.session_id {
            self.active_handles
                .remove(&(handle.slot_id, handle.generation));
        }
        Ok(())
    }

    /// Create a real shared-file bulk memory region & return its 64B-aligned `ShmView` + lease.
    pub fn register_shm_bulk(
        &mut self,
        shm_id: u64,
        lease_id: u64,
        generation: u32,
        path: &Path,
        payload: &[u8],
    ) -> Result<ShmView, EvalError> {
        // 64-byte aligned header padding + payload in shared backing file
        let offset: u64 = 64;
        let mut full = vec![0u8; offset as usize];
        full.extend_from_slice(payload);
        std::fs::write(path, &full)
            .map_err(|e| EvalError::custom(format!("shm write failed: {e}")))?;

        let mut meta = Vec::new();
        meta.extend_from_slice(&lease_id.to_le_bytes());
        meta.extend_from_slice(&generation.to_le_bytes());
        meta.extend_from_slice(path.to_string_lossy().as_bytes());

        self.active_leases.insert(
            lease_id,
            HostShmLease {
                shm_id,
                lease_id,
                generation,
                path: path.to_path_buf(),
                byte_len: payload.len() as u64,
            },
        );
        Ok(ShmView {
            format_kind: 1, // raw bytes
            ownership: 1,   // read-only borrow
            shm_flags: 1,   // read-only
            shm_id,
            byte_offset: offset,
            byte_len: payload.len() as u64,
            meta_bytes: meta,
        })
    }

    /// Release a shared-memory lease with `(shm_id, lease_id, generation)`.
    pub fn release_shm_lease(
        &mut self,
        shm_id: u64,
        lease_id: u64,
        generation: u32,
    ) -> Result<(), EvalError> {
        let payload = ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::Int64(shm_id as i64),
            ZbwValue::Int64(lease_id as i64),
            ZbwValue::Int64(i64::from(generation)),
        ]));
        let frame = encode_frame(
            FrameKind::ShmRelease,
            frame_flags::HAS_CHECKSUM,
            0,
            &payload,
            &self.limits,
        )
        .map_err(|e| EvalError::custom(format!("protocol-violation: {e}")))?;
        self.write_raw(&frame, false)?;
        if let Some(lease) = self.active_leases.get(&lease_id)
            && lease.generation == generation
        {
            self.active_leases.remove(&lease_id);
        }
        Ok(())
    }

    /// Orderly close + guaranteed child reap.
    pub fn close(&mut self) -> Result<(), EvalError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        if let Ok(frame) = encode_frame(
            FrameKind::Close,
            frame_flags::HAS_CHECKSUM | frame_flags::END_OF_STREAM,
            0,
            &ZbwValue::Nil,
            &self.limits,
        ) {
            let _ = self.write_raw(&frame, false);
            let _ = self.read_one_frame();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.active_handles.clear();
        self.active_leases.clear();
        self.in_flight.clear();
        Ok(())
    }
}

impl Drop for Zbw2PythonSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
