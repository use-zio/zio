use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::hostio::{is_io_instance, live_stream, make_host_stream, read_limit, write_bytes};
use crate::io::{
    AsyncNetHost, HostStream, NetOutcome, NetRequest, StreamPos, TcpHandle, TcpRead, TlsMode,
};
use crate::value::Value;
use crate::vm::scheduler::{next_request_id, next_scheduler_id};

const STREAM_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const TCP_WRITE_CHUNK: usize = 64 * 1024;

pub(crate) fn timeout() -> EvalError {
    EvalError::custom("timeout: TCP operation deadline exceeded")
}

fn deadline(duration: Duration) -> Result<Instant, EvalError> {
    Instant::now().checked_add(duration).ok_or_else(|| {
        EvalError::custom("invalid-input: TCP timeout exceeds the platform clock range")
    })
}

fn slot(value: &Value, name: &str, engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let Value::Object(object) = value else {
        return Err(EvalError::custom(
            "invalid-input: TCP effect needs an instance",
        ));
    };
    let instance = object
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()
        .ok_or_else(|| EvalError::custom("invalid-input: TCP effect needs a ZOS instance"))?;
    crate::zos::class::ensure_migrated(instance, engine)?;
    crate::zos::class::read_instance_slot(instance, name)
}

/// Split `HOST:PORT` into its two halves.
///
/// A bracketed IPv6 literal (`[::1]:8080`) keeps its brackets off the
/// host, so the host is what a resolver or an address parser sees.
fn split_host_port(address: &str) -> Result<(String, u16), EvalError> {
    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        let (host, rest) = rest.split_once(']').ok_or_else(|| {
            EvalError::custom("invalid-input: TCP address needs a host and a port")
        })?;
        let port = rest.strip_prefix(':').ok_or_else(|| {
            EvalError::custom("invalid-input: TCP address needs a host and a port")
        })?;
        (host, port)
    } else {
        let (host, port) = address.rsplit_once(':').ok_or_else(|| {
            EvalError::custom("invalid-input: TCP address needs a host and a port")
        })?;
        (host, port)
    };
    if host.is_empty() {
        return Err(EvalError::custom(
            "invalid-input: TCP address needs a host and a port",
        ));
    }
    let port = port.parse::<u16>().map_err(|_| {
        EvalError::custom("invalid-input: TCP address needs a port between 0 and 65535")
    })?;
    Ok((host.to_string(), port))
}

fn endpoint_operation(
    engine: &dyn EvalEngine,
    backend: &Arc<dyn AsyncNetHost>,
    op: &Value,
    name: &str,
) -> Result<(NetRequest, Duration), EvalError> {
    let duration = match slot(op, "timeout-ms", engine)? {
        Value::Integer(ms) if ms >= 0 => Duration::from_millis(ms as u64),
        _ => {
            return Err(EvalError::custom(
                "invalid-input: TCP timeout must be a nonnegative integer",
            ));
        }
    };
    let request = if name == "TLSUpgrade" {
        tls_request(engine, backend, op)?
    } else if name == "TCPAccept" {
        let listener = slot(op, "listener", engine)?;
        let handle = slot(&listener, "handle", engine)?;
        let stream = live_stream(&handle, "tcp-accept", engine)?;
        match stream.tcp_handle() {
            Some((TcpHandle::Listener(listener), owner)) if Arc::ptr_eq(owner, backend) => {
                NetRequest::Accept { listener }
            }
            _ => {
                return Err(EvalError::custom(
                    "invalid-input: tcp-accept needs a live TCP listener",
                ));
            }
        }
    } else {
        let address = match slot(op, "address", engine)? {
            Value::String(address) => address,
            _ => {
                return Err(EvalError::custom(
                    "invalid-input: TCP address needs a host and a port",
                ));
            }
        };
        if name == "TCPConnect" {
            // A connect accepts a NAME: the host resolves it and
            // checks every resolved address on its own. A numeric
            // endpoint keeps the exact address it was written as.
            match address.parse::<SocketAddr>() {
                Ok(target) => NetRequest::Connect { target },
                Err(_) => {
                    let (host, port) = split_host_port(&address)?;
                    if host.parse::<IpAddr>().is_ok() {
                        // A bare IPv6 literal is ambiguous: the port
                        // separator is a colon too.
                        return Err(EvalError::custom(format!(
                            "invalid-input: an IPv6 TCP address needs brackets, got {address}"
                        )));
                    }
                    NetRequest::ConnectHost { host, port }
                }
            }
        } else {
            // A bind stays NUMERIC: a listener binds an address, not
            // a name.
            let target = address.parse::<SocketAddr>().map_err(|_| {
                EvalError::custom("invalid-input: TCP address needs a numeric IP and port")
            })?;
            NetRequest::Listen { bind: target }
        }
    };
    Ok((request, duration))
}

/// The in-place TLS upgrade of one live TCP socket: a client mode when
/// `server-name` is set, a server mode when a certificate and a private
/// key are. Setting both (or neither) is invalid input.
fn tls_request(
    engine: &dyn EvalEngine,
    backend: &Arc<dyn AsyncNetHost>,
    op: &Value,
) -> Result<NetRequest, EvalError> {
    let socket_value = slot(op, "socket", engine)?;
    let handle = slot(&socket_value, "handle", engine)?;
    let stream = live_stream(&handle, "tls-upgrade", engine)?;
    let Some((TcpHandle::Socket(socket), owner)) = stream.tcp_handle() else {
        return Err(EvalError::custom(
            "invalid-input: tls-upgrade needs a live TCP socket",
        ));
    };
    if !Arc::ptr_eq(owner, backend) {
        return Err(EvalError::custom(
            "invalid-input: tls-upgrade needs a live TCP socket",
        ));
    }
    let server_name = slot(op, "server-name", engine)?;
    let certificate = buffer_of(&slot(op, "certificate", engine)?, "a TLS certificate")?;
    let private_key = buffer_of(&slot(op, "private-key", engine)?, "a TLS private key")?;
    let roots = buffer_of(&slot(op, "roots", engine)?, "TLS roots")?;
    let mode = match (&server_name, certificate, private_key) {
        (Value::String(name), None, None) => TlsMode::Client {
            server_name: (name.clone()).to_string(),
            roots,
        },
        (Value::Nil, Some(certificate), Some(private_key)) => TlsMode::Server {
            certificate,
            private_key,
        },
        _ => {
            return Err(EvalError::custom(
                "invalid-input: tls-upgrade needs either a server name or a certificate and private key, not both",
            ));
        }
    };
    Ok(NetRequest::TlsUpgrade { socket, mode })
}

/// A slot value that is either a Buffer (PEM bytes) or nil.
fn buffer_of(value: &Value, what: &str) -> Result<Option<Vec<u8>>, EvalError> {
    match value {
        Value::Nil => Ok(None),
        Value::Buffer(buffer) => Ok(Some(buffer.lock().clone())),
        other => Err(EvalError::custom(format!(
            "invalid-input: {what} needs a Buffer or nil, got {}",
            other.value_type()
        ))),
    }
}

/// A stream operation's own deadline. The 30s constant is the fallback
/// when the op carries no `:timeout-ms` (ADR-091 `StreamRead` /
/// `StreamWrite`).
fn stream_timeout(engine: &dyn EvalEngine, op: &Value) -> Result<Duration, EvalError> {
    match slot(op, "timeout-ms", engine) {
        Ok(Value::Integer(ms)) if ms >= 0 => Ok(Duration::from_millis(ms as u64)),
        Ok(Value::Nil) | Err(_) => Ok(STREAM_TIMEOUT),
        Ok(other) => Err(EvalError::custom(format!(
            "invalid-input: stream timeout must be a nonnegative integer, got {}",
            other.value_type()
        ))),
    }
}

pub(crate) fn begin(
    engine: &dyn EvalEngine,
    env: &Gc<Env>,
    op: &Value,
    owner: u64,
) -> Result<Option<u64>, EvalError> {
    let Some(backend) = engine.async_net() else {
        return Ok(None);
    };
    let (operation, duration) = if let Some(name) =
        ["TCPConnect", "TCPListen", "TCPAccept", "TLSUpgrade"]
            .into_iter()
            .find(|name| is_io_instance(op, env, name))
    {
        endpoint_operation(engine, &backend, op, name)?
    } else {
        let read = is_io_instance(op, env, "StreamRead");
        if !read && !is_io_instance(op, env, "StreamWrite") {
            return Ok(None);
        }
        let stream = slot(op, "stream", engine)?;
        let handle = slot(&stream, "handle", engine)?;
        let stream = live_stream(&handle, "TCP stream", engine)?;
        let Some((TcpHandle::Socket(socket), owner)) = stream.tcp_handle() else {
            return Ok(None);
        };
        if !Arc::ptr_eq(owner, &backend) {
            return Ok(None);
        }
        let operation = if read {
            NetRequest::Read {
                socket,
                max: read_limit(&slot(op, "max-bytes", engine)?)?,
            }
        } else {
            NetRequest::Write {
                socket,
                bytes: write_bytes(&slot(op, "bytes", engine)?, TCP_WRITE_CHUNK)?,
            }
        };
        (operation, stream_timeout(engine, op)?)
    };
    let request = next_request_id();
    backend.submit(owner, request, operation, deadline(duration)?)?;
    Ok(Some(request))
}

pub(crate) fn run_endpoint(
    engine: &dyn EvalEngine,
    op: &Value,
    name: &str,
) -> Result<Value, EvalError> {
    let backend = engine
        .async_net()
        .ok_or_else(|| EvalError::custom("capability-denied: TCP"))?;
    let (operation, duration) = endpoint_operation(engine, &backend, op, name)?;
    let outcome = execute(backend.as_ref(), operation, duration)?;
    outcome_value(engine, &backend, outcome)
}

fn execute(
    backend: &dyn AsyncNetHost,
    operation: NetRequest,
    duration: Duration,
) -> Result<NetOutcome, EvalError> {
    let owner = next_scheduler_id();
    let request = next_request_id();
    let deadline = deadline(duration)?;
    backend.submit(owner, request, operation, deadline)?;
    let result = loop {
        if let Some((_, outcome)) = backend.poll(owner).into_iter().next() {
            break Ok(outcome);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !backend.poll_expired(owner).is_empty() {
            break Err(timeout());
        }
        backend.wait(owner, remaining);
    };
    backend.reconcile(owner, &[]);
    result
}

fn close_descriptor(backend: &dyn AsyncNetHost, handle: TcpHandle) {
    match handle {
        TcpHandle::Socket(socket) => backend.close_socket(socket),
        TcpHandle::Listener(listener) => backend.close_listener(listener),
    }
}

pub(crate) fn dispose(backend: &dyn AsyncNetHost, outcome: NetOutcome) {
    match outcome {
        NetOutcome::Connected { socket, .. }
        | NetOutcome::Accepted { socket, .. }
        | NetOutcome::Upgraded { socket, .. } => {
            backend.close_socket(socket);
        }
        NetOutcome::Listening { listener, .. } => backend.close_listener(listener),
        _ => {}
    }
}

fn failure(failure: crate::io::HostFailure) -> EvalError {
    EvalError::custom(format!("{}: {}", failure.class, failure.message))
}

fn read_bytes(read: TcpRead) -> Result<Vec<u8>, EvalError> {
    match read {
        TcpRead::Bytes(bytes) => Ok(bytes),
        TcpRead::Eof => Ok(Vec::new()),
        TcpRead::Timeout => Err(timeout()),
    }
}

pub(crate) fn outcome_value(
    engine: &dyn EvalEngine,
    backend: &Arc<dyn AsyncNetHost>,
    outcome: NetOutcome,
) -> Result<Value, EvalError> {
    let (handle, class, key, address) = match outcome {
        NetOutcome::Connected { socket, peer } | NetOutcome::Accepted { socket, peer } => {
            (TcpHandle::Socket(socket), "TCPSocket", "peer", peer)
        }
        NetOutcome::Upgraded { socket, peer } => {
            (TcpHandle::Socket(socket), "TLSSocket", "peer", peer)
        }
        NetOutcome::Listening { listener, bound } => {
            (TcpHandle::Listener(listener), "TCPListener", "bound", bound)
        }
        NetOutcome::Read(read) => {
            return Ok(Value::Buffer(Arc::new(parking_lot::Mutex::new(
                read_bytes(read)?,
            ))));
        }
        NetOutcome::Written(n) => return Ok(Value::Integer(n as i64)),
        NetOutcome::Closed => return Ok(Value::Nil),
        NetOutcome::Failed(error) => return Err(failure(error)),
    };
    let stream = TcpStream {
        handle,
        backend: Arc::clone(backend),
        closed: AtomicBool::new(false),
    };
    make_host_stream(
        engine,
        Arc::new(stream),
        class,
        key,
        Value::String((address.to_string()).into()),
    )
}

struct TcpStream {
    handle: TcpHandle,
    backend: Arc<dyn AsyncNetHost>,
    closed: AtomicBool,
}

impl TcpStream {
    fn socket(&self) -> Result<u64, EvalError> {
        if self.is_closed() {
            return Err(EvalError::custom("stream-closed: TCP socket"));
        }
        match self.handle {
            TcpHandle::Socket(socket) => Ok(socket),
            TcpHandle::Listener(_) => Err(EvalError::custom(
                "invalid-input: a TCP listener has no byte stream",
            )),
        }
    }
}

impl HostStream for TcpStream {
    fn read(&self, max: usize) -> Result<Vec<u8>, EvalError> {
        self.read_within(max, None)
    }

    fn read_within(&self, max: usize, timeout: Option<Duration>) -> Result<Vec<u8>, EvalError> {
        let socket = self.socket()?;
        match execute(
            self.backend.as_ref(),
            NetRequest::Read { socket, max },
            timeout.unwrap_or(STREAM_TIMEOUT),
        )? {
            NetOutcome::Read(read) => read_bytes(read),
            NetOutcome::Failed(error) => Err(failure(error)),
            other => {
                dispose(self.backend.as_ref(), other);
                Err(EvalError::custom(
                    "backend-failed: unexpected TCP read outcome",
                ))
            }
        }
    }

    fn write(&self, bytes: &[u8]) -> Result<u64, EvalError> {
        self.write_within(bytes, None)
    }

    fn write_within(&self, bytes: &[u8], timeout: Option<Duration>) -> Result<u64, EvalError> {
        let socket = self.socket()?;
        match execute(
            self.backend.as_ref(),
            NetRequest::Write {
                socket,
                bytes: bytes.to_vec(),
            },
            timeout.unwrap_or(STREAM_TIMEOUT),
        )? {
            NetOutcome::Written(n) => Ok(n as u64),
            NetOutcome::Failed(error) => Err(failure(error)),
            other => {
                dispose(self.backend.as_ref(), other);
                Err(EvalError::custom(
                    "backend-failed: unexpected TCP write outcome",
                ))
            }
        }
    }

    fn flush(&self) -> Result<(), EvalError> {
        self.socket().map(|_| ())
    }

    fn seek(&self, _pos: StreamPos) -> Result<u64, EvalError> {
        Err(EvalError::custom("invalid-input: TCP streams cannot seek"))
    }

    fn close(&self) -> Result<(), EvalError> {
        if !self.closed.swap(true, Ordering::AcqRel) {
            close_descriptor(self.backend.as_ref(), self.handle);
        }
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn tcp_handle(&self) -> Option<(TcpHandle, &Arc<dyn AsyncNetHost>)> {
        Some((self.handle, &self.backend))
    }
}

impl Drop for TcpStream {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
