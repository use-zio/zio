//! ADR-091 §3.2 `NetEffect`: the native TCP substrate.
//!
//! The socket surface is deliberately narrow — connect, listen, accept,
//! read, write, close. TLS, HTTP over this socket and line framing are
//! layers above it, and none of them are here.
//!
//! Three rules shape the whole module:
//!
//! - *The launcher grants endpoints, not programs.* The allowlist
//!   ([`NetPolicy`]) lives in the host policy and is checked against the
//!   ACTUAL endpoint of every operation: the peer a connection really
//!   reached, the address a listener really bound, the peer a listener
//!   really accepted. A wildcard is in force only because the launcher
//!   wrote one down ([`NetRule::AnyAddress`], [`NetRule::Anywhere`]);
//!   nothing derives a wildcard from a hostname or from a port.
//! - *No value crosses the reactor.* The reactor thread owns the
//!   descriptors, the caller owns the handles. A request carries plain
//!   host data (an address, a byte count, a deadline) and a completion
//!   carries plain host data back. No `Value`, no GC handle and no
//!   continuation ever reaches the reactor thread.
//! - *Every wait has a deadline.* Connect, accept, read and write each
//!   carry one. A write reports how many bytes actually went out, a read
//!   distinguishes bytes from EOF and from an expired deadline.
//!
//! The reactor follows the pattern the HTTP transport already uses: one
//! thread, one current-thread Tokio runtime, non-blocking sockets driven
//! by readiness instead of blocking syscalls.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpListener as TokioListener;
use tokio::net::TcpStream;
use tokio::sync::mpsc::{Receiver, Sender, UnboundedSender, error::TrySendError};
use tokio::sync::oneshot;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use zio_core::error::EvalError;
pub use zio_core::io::TcpRead;
use zio_core::io::{AsyncNetHost, HostFailure, NetOutcome, NetRequest, TlsMode};

use super::backend;

/// The longest a TCP host name may be, in bytes: the DNS presentation
/// limit. A longer name is a program input error, refused before any
/// resolver sees it.
const MAX_HOSTNAME_BYTES: usize = 253;

// ── the launcher's endpoint allowlist ─────────────────────────────

/// One authorized endpoint rule.
///
/// A wildcard is a value the launcher wrote, never something the module
/// inferred: `AnyPort` still pins one address, `AnyAddress` still pins
/// one port, and `Anywhere` is the only fully open rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetRule {
    /// Exactly this address and exactly this port.
    Exact(SocketAddr),
    /// This address, any port.
    AnyPort(IpAddr),
    /// Any address, exactly this port.
    AnyAddress(u16),
    /// Any address, any port.
    Anywhere,
}

impl NetRule {
    /// Whether this rule covers the endpoint `ip:port`.
    pub fn matches(&self, ip: IpAddr, port: u16) -> bool {
        match self {
            NetRule::Exact(address) => address.ip() == ip && address.port() == port,
            NetRule::AnyPort(allowed) => *allowed == ip,
            NetRule::AnyAddress(allowed) => *allowed == port,
            NetRule::Anywhere => true,
        }
    }

    /// Whether this rule covers `ip` on EVERY port.
    ///
    /// A bind of port 0 asks the operating system for an ephemeral port,
    /// so the requested port names nothing an allowlist could check; the
    /// rule must grant the whole port range on that address.
    pub fn matches_any_port(&self, ip: IpAddr) -> bool {
        match self {
            NetRule::AnyPort(allowed) => *allowed == ip,
            NetRule::Anywhere => true,
            NetRule::Exact(_) | NetRule::AnyAddress(_) => false,
        }
    }

    /// Whether this rule could cover SOME address on `port`.
    ///
    /// A rule that pins one address covers that address on `port`;
    /// the address-free rules cover any address on `port`.
    pub fn covers_port(&self, port: u16) -> bool {
        match self {
            NetRule::Exact(address) => address.port() == port,
            NetRule::AnyPort(_) => true,
            NetRule::AnyAddress(allowed) => *allowed == port,
            NetRule::Anywhere => true,
        }
    }

    /// Parse a launcher-written endpoint rule: `HOST:PORT`, where either
    /// half may be the wildcard `*`.
    ///
    /// `HOST` must be an IP literal. A NAME is refused on purpose: the
    /// allowlist grants endpoints, and a name can mean a different
    /// address tomorrow than it means today.
    pub fn parse(spec: &str) -> Result<Self, EvalError> {
        let (host, port) = spec.rsplit_once(':').ok_or_else(|| {
            EvalError::custom(format!(
                "invalid-input: a network grant must be HOST:PORT, got {spec}"
            ))
        })?;
        let address = if host == "*" {
            None
        } else {
            Some(host.parse::<IpAddr>().map_err(|_| {
                EvalError::custom(format!(
                    "invalid-input: a network grant needs an IP address or *, got {host}"
                ))
            })?)
        };
        let port = if port == "*" {
            None
        } else {
            Some(port.parse::<u16>().map_err(|_| {
                EvalError::custom(format!(
                    "invalid-input: a network grant needs a port or *, got {port}"
                ))
            })?)
        };
        Ok(match (address, port) {
            (Some(address), Some(port)) => NetRule::Exact(SocketAddr::new(address, port)),
            (Some(address), None) => NetRule::AnyPort(address),
            (None, Some(port)) => NetRule::AnyAddress(port),
            (None, None) => NetRule::Anywhere,
        })
    }
}

/// Which direction a grant applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetDirection {
    /// Dialing out.
    Connect,
    /// Binding a listener.
    Listen,
    /// Accepting an inbound peer.
    Accept,
}

impl NetDirection {
    /// The launcher-facing name of this direction.
    pub fn name(self) -> &'static str {
        match self {
            NetDirection::Connect => "connect",
            NetDirection::Listen => "listen",
            NetDirection::Accept => "accept",
        }
    }
}

/// The endpoint allowlist the launcher wrote.
///
/// An empty list grants nothing in that direction: the broad `network`
/// capability opens the socket door, this list says which doors. The
/// default therefore refuses every socket operation, and a program can
/// never widen it — the policy is host state, not a request argument.
#[derive(Clone, Debug, Default)]
pub struct NetPolicy {
    /// Endpoints a program may dial.
    pub connect: Vec<NetRule>,
    /// Endpoints a program may bind.
    pub listen: Vec<NetRule>,
    /// Peers a listener may accept.
    pub accept: Vec<NetRule>,
}

impl NetPolicy {
    /// Whether an outbound connection may reach `ip:port`.
    pub fn allows_connect(&self, ip: IpAddr, port: u16) -> bool {
        self.connect.iter().any(|rule| rule.matches(ip, port))
    }
    /// Whether a listener may bind `ip:port`.
    pub fn allows_listen(&self, ip: IpAddr, port: u16) -> bool {
        self.listen.iter().any(|rule| rule.matches(ip, port))
    }
    /// Whether a listener may accept a peer at `ip:port`.
    pub fn allows_accept(&self, ip: IpAddr, port: u16) -> bool {
        self.accept.iter().any(|rule| rule.matches(ip, port))
    }
    /// Whether a listener may bind `ip` on an operating-system-chosen
    /// port. Only an any-port (or anywhere) rule grants that.
    pub fn allows_listen_ephemeral(&self, ip: IpAddr) -> bool {
        self.listen.iter().any(|rule| rule.matches_any_port(ip))
    }

    /// Whether any rule could grant a connect on `port` at SOME
    /// address. A name whose port no rule mentions can be refused
    /// BEFORE the lookup, so it never reaches the resolver.
    pub fn allows_connect_port(&self, port: u16) -> bool {
        self.connect.iter().any(|rule| rule.covers_port(port))
    }

    /// Add one launcher-written grant to this direction.
    pub fn grant(&mut self, direction: NetDirection, spec: &str) -> Result<(), EvalError> {
        let rule = NetRule::parse(spec)?;
        match direction {
            NetDirection::Connect => self.connect.push(rule),
            NetDirection::Listen => self.listen.push(rule),
            NetDirection::Accept => self.accept.push(rule),
        }
        Ok(())
    }

    /// Parse a launcher-written `DIRECTION=HOST:PORT` grant.
    pub fn grant_spec(&mut self, spec: &str) -> Result<(), EvalError> {
        let (direction, endpoint) = spec.split_once('=').ok_or_else(|| {
            EvalError::custom(format!(
                "invalid-input: a network grant must be DIRECTION=HOST:PORT, got {spec}"
            ))
        })?;
        let direction = match direction {
            "connect" => NetDirection::Connect,
            "listen" => NetDirection::Listen,
            "accept" => NetDirection::Accept,
            other => {
                return Err(EvalError::custom(format!(
                    "invalid-input: unknown network direction {other} (known: connect, listen, accept)"
                )));
            }
        };
        self.grant(direction, endpoint)
    }
}

/// Bounds on the native socket state. Every one of them is a ceiling the
/// program cannot raise.
#[derive(Clone, Copy, Debug)]
pub struct NetLimits {
    /// Live sockets at once.
    pub max_sockets: usize,
    /// Live listeners at once.
    pub max_listeners: usize,
    /// Requests queued for the reactor.
    pub max_pending: usize,
    /// Bytes one read may return.
    pub max_read_bytes: usize,
    /// Bytes one write may carry.
    pub max_write_bytes: usize,
    /// The longest any single operation may wait.
    pub max_timeout: Duration,
    /// Live name lookups at once. A lookup runs on the blocking pool
    /// and cannot be cancelled, so this bounds the JOBS, not the
    /// requests: an abandoned request still holds its permit until
    /// the lookup itself returns.
    pub max_resolvers: usize,
}

impl Default for NetLimits {
    fn default() -> Self {
        Self {
            max_sockets: 64,
            max_listeners: 8,
            max_pending: 64,
            max_read_bytes: 1 << 20,
            max_write_bytes: 4 << 20,
            max_timeout: Duration::from_secs(300),
            max_resolvers: 8,
        }
    }
}

/// The reactor's per-listener state: the bound listener plus the wake
/// that makes a close end an in-flight accept at once.
struct ListenerState {
    listener: TokioListener,
    abort: tokio::sync::Notify,
}

// ── the reactor ───────────────────────────────────────────────────

/// The reactor's per-socket state. The descriptor lives here, on the
/// reactor thread; a handle carries only the id.
///
/// The read half and the write half have their OWN locks: a read waiting
/// for the peer never blocks a write on the same socket, so a request /
/// response exchange cannot deadlock on itself. Both slots are trait
/// objects, so one table holds a plain TCP socket and a TLS socket; a
/// TLS upgrade swaps the halves under the same id.
struct SocketState {
    read: tokio::sync::Mutex<Option<Box<dyn AsyncRead + Unpin + Send>>>,
    write: tokio::sync::Mutex<Option<Box<dyn AsyncWrite + Unpin + Send>>>,
    closed: AtomicBool,
    /// Set by a successful upgrade: a close then sends close_notify.
    tls: AtomicBool,
    /// The peer the socket really reached, reported by an upgrade.
    peer: SocketAddr,
    /// Wakes an operation that is blocked on the socket, so a close does
    /// not wait for the peer to say anything.
    abort: tokio::sync::Notify,
}

/// The two halves of one socket as a single duplex stream: the TLS
/// handshake drives both directions at once, over the very halves the
/// table holds.
struct Halves {
    read: Box<dyn AsyncRead + Unpin + Send>,
    write: Box<dyn AsyncWrite + Unpin + Send>,
}

impl AsyncRead for Halves {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.read).poll_read(cx, buf)
    }
}

impl AsyncWrite for Halves {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.write).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.write).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.write).poll_shutdown(cx)
    }
}

/// The typed refusal for a socket whose read or write half is in use
/// right now.
fn busy(message: impl Into<String>) -> HostFailure {
    HostFailure {
        class: "resource-busy",
        message: message.into(),
    }
}

/// Everything the reactor owns: the live descriptors, the endpoint
/// allowlist and the completion queue. Only short, await-free critical
/// sections touch it.
#[derive(Default)]
struct ReactorInner {
    sockets: HashMap<u64, Arc<SocketState>>,
    listeners: HashMap<u64, Arc<ListenerState>>,
    next_id: u64,
    /// The endpoint allowlist in force.
    policy: Arc<NetPolicy>,
    /// Bookings remain until the owner consumes or cancels them.
    pending: HashMap<(u64, u64), Pending>,
    /// Requests the caller abandoned; their late result is disposed.
    cancelled: HashSet<(u64, u64)>,
    /// Finished requests, waiting for the owner to take them.
    done: Vec<(u64, u64, NetOutcome)>,
    /// The scheduler's wake handle. The reactor calls it whenever a
    /// completion becomes visible, so a scheduler blocked on this queue
    /// wakes without polling.
    wake: Option<Arc<zio_core::io::IoWake>>,
}

impl ReactorInner {
    /// Mint an id. Ids are NEVER reused, so a stale handle can never
    /// address a descriptor that was closed and re-opened.
    fn mint(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn abandon(&mut self, key: (u64, u64)) {
        if let Some(pending) = self.pending.remove(&key) {
            self.cancelled.insert(key);
            let _ = pending.cancel.send(());
        }
    }
}

struct Pending {
    deadline: Instant,
    cancel: oneshot::Sender<()>,
}

/// One request handed to the reactor thread.
struct Command {
    owner: u64,
    request: u64,
    deadline: Instant,
    operation: NetRequest,
    cancelled: oneshot::Receiver<()>,
    /// A direct answer for the blocking path; `None` publishes the
    /// outcome on the owner's completion queue instead.
    reply: Option<std::sync::mpsc::SyncSender<NetOutcome>>,
}

/// A close that must not wait for a turn in the request queue.
struct CloseJob {
    socket: Option<Arc<SocketState>>,
}

/// The reactor: one thread, one runtime, one bounded command queue.
struct Reactor {
    sender: Mutex<Option<Sender<Command>>>,
    /// Closes ride their own UNBOUNDED channel: a saturated request
    /// queue must never delay the disposal of a descriptor.
    closer: Mutex<Option<UnboundedSender<CloseJob>>>,
    inner: Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: NetLimits,
    /// Bounds the live name lookups. A lookup runs on the blocking
    /// pool and cannot be cancelled, so the permit lives inside the
    /// job and bounds the jobs, not the requests.
    resolvers: Arc<tokio::sync::Semaphore>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    started: AtomicBool,
}

impl Reactor {
    fn new(policy: NetPolicy, limits: NetLimits) -> Self {
        let inner = ReactorInner {
            policy: Arc::new(policy),
            ..Default::default()
        };
        Self {
            sender: Mutex::new(None),
            closer: Mutex::new(None),
            inner: Arc::new((Mutex::new(inner), Condvar::new())),
            limits,
            thread: Mutex::new(None),
            resolvers: Arc::new(tokio::sync::Semaphore::new(limits.max_resolvers.max(1))),
            started: AtomicBool::new(false),
        }
    }

    /// Start the reactor thread on first use. A run that never opens a
    /// socket never pays for the thread.
    fn ensure_started(&self) -> Result<(), EvalError> {
        if self.started.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut thread = self
            .thread
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if thread.is_some() {
            return Ok(());
        }
        let (sender, receiver) = tokio::sync::mpsc::channel(self.limits.max_pending.max(1));
        let (closer, closed) = tokio::sync::mpsc::unbounded_channel();
        *self
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(sender);
        *self
            .closer
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(closer);
        let inner = Arc::clone(&self.inner);
        let limits = self.limits;
        let resolvers = Arc::clone(&self.resolvers);
        let spawned = std::thread::Builder::new()
            .name("zio-net".to_string())
            .spawn(move || run(receiver, closed, inner, limits, resolvers))
            .map_err(|error| backend(format!("cannot start the network reactor: {error}")))?;
        *thread = Some(spawned);
        self.started.store(true, Ordering::Release);
        Ok(())
    }

    /// Hand one request to the reactor thread.
    fn dispatch(
        &self,
        owner: u64,
        request: u64,
        deadline: Instant,
        operation: NetRequest,
        reply: Option<std::sync::mpsc::SyncSender<NetOutcome>>,
    ) -> Result<(), EvalError> {
        self.ensure_started()?;
        let (cancel, cancelled) = oneshot::channel();
        {
            let (lock, _) = &*self.inner;
            let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            if guard.pending.len() + guard.cancelled.len() >= self.limits.max_pending.max(1) {
                return Err(backend("the network request limit is reached"));
            }
            guard
                .pending
                .insert((owner, request), Pending { deadline, cancel });
        }
        let command = Command {
            owner,
            request,
            deadline,
            operation,
            cancelled,
            reply,
        };
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let Some(sender) = sender else {
            self.forget(command.owner, command.request);
            return Err(backend("the network reactor is not running"));
        };
        if let Err(error) = sender.try_send(command) {
            let (owner, request) = match &error {
                TrySendError::Full(command) | TrySendError::Closed(command) => {
                    (command.owner, command.request)
                }
            };
            self.forget(owner, request);
            return match error {
                TrySendError::Full(_) => Err(backend("the network command queue is full")),
                TrySendError::Closed(_) => Err(backend("the network reactor is not running")),
            };
        }
        Ok(())
    }

    /// Drop a request that never reached the reactor.
    fn forget(&self, owner: u64, request: u64) {
        let (lock, _) = &*self.inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.pending.remove(&(owner, request));
    }
}

impl Drop for Reactor {
    fn drop(&mut self) {
        // Closing the sender ends the reactor's loop; the runtime drop
        // cancels the pending tasks and closes every descriptor on the
        // reactor thread, then the thread ends and is joined.
        *self
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        *self
            .closer
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        if let Some(thread) = self
            .thread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = thread.join();
        }
    }
}

/// The reactor thread: one current-thread runtime, one loop, one task
/// per request so a slow read never stalls another socket.
fn run(
    mut receiver: Receiver<Command>,
    mut closer: tokio::sync::mpsc::UnboundedReceiver<CloseJob>,
    inner: Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: NetLimits,
    resolvers: Arc<tokio::sync::Semaphore>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return,
    };
    runtime.block_on(async move {
        loop {
            tokio::select! {
                command = receiver.recv() => {
                    let Some(command) = command else { break };
                    let inner = Arc::clone(&inner);
                    let resolvers = Arc::clone(&resolvers);
                    tokio::spawn(async move {
                        let outcome = tokio::select! {
                            biased;
                            _ = command.cancelled => NetOutcome::Failed(HostFailure {
                                class: "cancelled",
                                message: "the request was abandoned".to_string(),
                            }),
                            outcome = execute(command.operation, command.deadline, &inner, &limits, &resolvers) => outcome,
                        };
                        finish(&inner, command.owner, command.request, outcome, command.reply);
                    });
                }
                job = closer.recv() => {
                    let Some(job) = job else { continue };
                    tokio::spawn(async move {
                        if let Some(socket) = job.socket {
                            release(socket).await;
                        }
                    });
                }
            }
        }
    });
    // A name lookup runs on the blocking pool and CANNOT be cancelled,
    // so the runtime must not wait for one forever: the shutdown is
    // bounded, and a lookup still running is left to the operating
    // system. The semaphore permit it holds keeps the job count
    // bounded either way.
    runtime.shutdown_timeout(Duration::from_secs(1));
}

/// Drop both halves of a socket. The read half first, so a reader that
/// is holding it is unblocked before the writer's lock is touched. A
/// TLS socket sends close_notify before the TCP stream is dropped.
async fn release(socket: Arc<SocketState>) {
    socket.closed.store(true, Ordering::Release);
    // `notify_waiters` wakes an operation already waiting; `notify_one`
    // leaves a permit so an operation that is between its closed check
    // and its wait still returns at once instead of at its deadline.
    socket.abort.notify_waiters();
    socket.abort.notify_one();
    let read = socket.read.lock().await.take();
    drop(read);
    let mut write = socket.write.lock().await.take();
    if socket.tls.load(Ordering::Acquire) {
        if let Some(stream) = write.as_mut() {
            let _ = tokio::time::timeout(Duration::from_secs(1), stream.shutdown()).await;
        }
    }
    drop(write);
}

/// A request the caller already abandoned is disposed here: the
/// reactor opened the descriptor, so the reactor closes it. A late
/// success never leaves a socket nobody owns.
fn finish(
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    owner: u64,
    request: u64,
    outcome: NetOutcome,
    reply: Option<std::sync::mpsc::SyncSender<NetOutcome>>,
) {
    let (lock, cv) = &**inner;
    let key = (owner, request);
    let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    if guard.cancelled.remove(&key) {
        dispose(&mut guard, &outcome);
        return;
    }
    if let Some(reply) = reply {
        guard.pending.remove(&key);
        if let Err(abandoned) = reply.send(outcome) {
            dispose(&mut guard, &abandoned.0);
        }
        return;
    }
    // Keep the booking visible until the VM takes or abandons the completion.
    guard.done.push((owner, request, outcome));
    let wake = guard.wake.clone();
    drop(guard);
    cv.notify_all();
    if let Some(wake) = wake {
        wake.notify();
    }
}

/// Close whatever descriptor the outcome opened. The reactor owns the
/// descriptors, so the reactor disposes what nobody claimed.
fn dispose(inner: &mut ReactorInner, outcome: &NetOutcome) {
    match outcome {
        NetOutcome::Connected { socket, .. }
        | NetOutcome::Accepted { socket, .. }
        | NetOutcome::Upgraded { socket, .. } => {
            if let Some(state) = inner.sockets.remove(socket) {
                state.closed.store(true, Ordering::Release);
                state.abort.notify_waiters();
                state.abort.notify_one();
            }
        }
        NetOutcome::Listening { listener, .. } => {
            if let Some(state) = inner.listeners.remove(listener) {
                state.abort.notify_waiters();
            }
        }
        _ => {}
    }
}

/// Answer one request.
async fn execute(
    operation: NetRequest,
    deadline: Instant,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
    resolvers: &Arc<tokio::sync::Semaphore>,
) -> NetOutcome {
    match operation {
        NetRequest::Connect { target } => connect(target, deadline, inner, limits).await,
        NetRequest::Listen { bind } => listen(bind, inner, limits).await,
        NetRequest::Accept { listener } => accept(listener, deadline, inner, limits).await,
        NetRequest::Read { socket, max } => read(socket, max, deadline, inner, limits).await,
        NetRequest::ConnectHost { host, port } => {
            connect_named(host, port, deadline, inner, limits, resolvers).await
        }
        NetRequest::Write { socket, bytes } => write(socket, bytes, deadline, inner, limits).await,
        NetRequest::CloseSocket { socket } => close_socket(socket, inner).await,
        NetRequest::CloseListener { listener } => close_listener(listener, inner),
        NetRequest::TlsUpgrade { socket, mode } => tls_upgrade(socket, mode, deadline, inner).await,
    }
}

/// The endpoint allowlist in force right now.
fn policy_of(inner: &Arc<(Mutex<ReactorInner>, Condvar)>) -> Arc<NetPolicy> {
    let (lock, _) = &**inner;
    let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    Arc::clone(&guard.policy)
}

/// A typed refusal, in the house vocabulary.
fn denied(message: impl Into<String>) -> HostFailure {
    HostFailure {
        class: "capability-denied",
        message: message.into(),
    }
}

/// A typed refusal of program input.
fn invalid(message: impl Into<String>) -> HostFailure {
    HostFailure {
        class: "invalid-input",
        message: message.into(),
    }
}

/// A typed refusal from the operating system.
fn failed(message: impl Into<String>) -> HostFailure {
    HostFailure {
        class: "backend-failed",
        message: message.into(),
    }
}

/// A typed refusal from an expired deadline.
fn timed_out(message: impl Into<String>) -> HostFailure {
    HostFailure {
        class: "timeout",
        message: message.into(),
    }
}

/// A typed refusal from a handle that is already gone.
fn closed(message: impl Into<String>) -> HostFailure {
    HostFailure {
        class: "stream-closed",
        message: message.into(),
    }
}

/// Dial one EXACT address and register the socket.
///
/// The address is checked BEFORE the socket is opened, so a refusal
/// never touches the network; the peer the connection really reached
/// is checked afterwards, so a redirect is refused too.
async fn dial(
    target: SocketAddr,
    deadline: Instant,
    policy: &NetPolicy,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
) -> Result<(u64, SocketAddr), HostFailure> {
    let stream = match tokio::time::timeout_at(deadline.into(), TcpStream::connect(target)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => return Err(failed(format!("connect {target}: {error}"))),
        Err(_) => return Err(timed_out(format!("connect {target}"))),
    };
    let peer = stream.peer_addr().unwrap_or(target);
    if !policy.allows_connect(peer.ip(), peer.port()) {
        // The peer is not granted: drop the socket, which closes it.
        drop(stream);
        return Err(denied(format!("connect peer {peer} is not granted")));
    }
    match register_socket(inner, limits, stream, peer) {
        Some(id) => Ok((id, peer)),
        None => Err(failed(format!(
            "the host already holds {} sockets",
            limits.max_sockets
        ))),
    }
}

/// Dial one NUMERIC endpoint.
async fn connect(
    target: SocketAddr,
    deadline: Instant,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
) -> NetOutcome {
    let policy = policy_of(inner);
    if !policy.allows_connect(target.ip(), target.port()) {
        return NetOutcome::Failed(denied(format!("connect to {target} is not granted")));
    }
    match dial(target, deadline, &policy, inner, limits).await {
        Ok((socket, peer)) => NetOutcome::Connected { socket, peer },
        Err(failure) => NetOutcome::Failed(failure),
    }
}

/// Dial a NAMED endpoint.
///
/// The name is resolved ONCE, under the SAME absolute deadline the
/// dial gets, so a slow lookup eats the connect budget instead of
/// adding to it. Every resolved candidate is checked against the
/// endpoint policy ON ITS OWN: an ungranted candidate is never dialed,
/// and a name that resolves only to ungranted addresses is refused
/// before any socket is opened. The granted candidate is dialed by
/// its EXACT address, never by the name, so the connection can only
/// land on an endpoint the policy already saw.
async fn connect_named(
    host: String,
    port: u16,
    deadline: Instant,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
    resolvers: &Arc<tokio::sync::Semaphore>,
) -> NetOutcome {
    let policy = policy_of(inner);
    if host.is_empty() || host.len() > MAX_HOSTNAME_BYTES {
        return NetOutcome::Failed(invalid(format!(
            "a TCP host name must carry 1 to {MAX_HOSTNAME_BYTES} bytes, got {}",
            host.len()
        )));
    }
    if !policy.allows_connect_port(port) {
        // Fail closed BEFORE the lookup: no grant could permit this
        // port on any address, so the name never reaches the resolver.
        return NetOutcome::Failed(denied(format!("connect to {host}:{port} is not granted")));
    }
    let candidates = match resolve(host.clone(), port, deadline, resolvers).await {
        Ok(candidates) => candidates,
        Err(failure) => return NetOutcome::Failed(failure),
    };
    // A revocation that lands during a slow lookup applies to the
    // dial: re-read the allowlist now, not the pre-lookup snapshot.
    let policy = policy_of(inner);
    let mut last: Option<HostFailure> = None;
    let mut granted = 0usize;
    for candidate in &candidates {
        if !policy.allows_connect(candidate.ip(), candidate.port()) {
            // An ungranted candidate is never dialed.
            continue;
        }
        granted += 1;
        match dial(*candidate, deadline, &policy, inner, limits).await {
            Ok((socket, peer)) => return NetOutcome::Connected { socket, peer },
            Err(failure) => {
                if failure.class == "timeout" {
                    // The deadline is absolute, so no later candidate
                    // can succeed either.
                    return NetOutcome::Failed(failure);
                }
                last = Some(failure);
            }
        }
    }
    if granted == 0 {
        // The name resolved, but no resolved address is granted: the
        // refusal names the addresses the name actually reached, so
        // the caller can see the lookup really happened.
        let named = candidates
            .iter()
            .map(|candidate| candidate.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return NetOutcome::Failed(denied(format!(
            "connect to {host}:{port} resolved to {named}, which is not granted"
        )));
    }
    match last {
        Some(failure) => NetOutcome::Failed(failure),
        None => NetOutcome::Failed(failed(format!("connect {host}:{port}: no address"))),
    }
}

/// Resolve one name under the SAME absolute deadline the dial gets.
///
/// The OS lookup runs on Tokio's blocking pool and CANNOT be cancelled
/// once it started, so the request's own booking does not bound it: an
/// abandoned connect would leave its lookup running. The permit
/// therefore lives INSIDE the blocking job and is released only when
/// the lookup itself returns, so the number of live resolver jobs
/// stays bounded however many requests are abandoned.
async fn resolve(
    host: String,
    port: u16,
    deadline: Instant,
    resolvers: &Arc<tokio::sync::Semaphore>,
) -> Result<Vec<SocketAddr>, HostFailure> {
    resolve_with(host, port, deadline, resolvers, |host, port| {
        (host, port)
            .to_socket_addrs()
            .map(|addresses| addresses.collect::<Vec<_>>())
    })
    .await
}

/// The half of [`resolve`] a contract can drive with its own lookup.
///
/// The permit is acquired before the job starts and moved INTO the
/// blocking job: an OS lookup cannot be cancelled, so cancelling the
/// request must not free the ceiling. Dropping the returned future
/// detaches the job; the permit comes back only when the job returns.
async fn resolve_with<F>(
    host: String,
    port: u16,
    deadline: Instant,
    resolvers: &Arc<tokio::sync::Semaphore>,
    lookup: F,
) -> Result<Vec<SocketAddr>, HostFailure>
where
    F: FnOnce(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + 'static,
{
    let label = format!("{host}:{port}");
    let permit =
        match tokio::time::timeout_at(deadline.into(), resolvers.clone().acquire_owned()).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => return Err(failed("the name resolver is closed")),
            Err(_) => return Err(timed_out(format!("resolve {label}"))),
        };
    let job = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        lookup(&host, port)
    });
    match tokio::time::timeout_at(deadline.into(), job).await {
        Ok(Ok(Ok(candidates))) => Ok(candidates),
        Ok(Ok(Err(error))) => Err(failed(format!("resolve {label}: {error}"))),
        Ok(Err(error)) => Err(failed(format!("resolve {label}: {error}"))),
        Err(_) => Err(timed_out(format!("resolve {label}"))),
    }
}

/// Register one connected stream. `None` when the socket ceiling is
/// reached; the stream is dropped, which closes it.
fn register_socket(
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
    stream: TcpStream,
    peer: SocketAddr,
) -> Option<u64> {
    let (lock, _) = &**inner;
    let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    if guard.sockets.len() >= limits.max_sockets {
        return None;
    }
    let id = guard.mint();
    guard
        .sockets
        .insert(id, Arc::new(socket_state(stream, peer)));
    Some(id)
}

/// Split a live stream into the two independently locked halves.
fn socket_state(stream: TcpStream, peer: SocketAddr) -> SocketState {
    let (read, write) = stream.into_split();
    SocketState {
        read: tokio::sync::Mutex::new(Some(Box::new(read))),
        write: tokio::sync::Mutex::new(Some(Box::new(write))),
        closed: AtomicBool::new(false),
        tls: AtomicBool::new(false),
        peer,
        abort: tokio::sync::Notify::new(),
    }
}

/// Bind one endpoint.
///
/// The REQUEST is checked before the socket is opened, so a refusal
/// never binds an ungranted address; the address the listener REALLY
/// bound is checked afterwards, so an ephemeral port is authorized
/// against the port the operating system actually chose.
async fn listen(
    bind: SocketAddr,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
) -> NetOutcome {
    let policy = policy_of(inner);
    // A requested port 0 means "the system picks one": no allowlist can
    // name the port it will choose, so only an any-port rule grants it.
    let requested_granted = if bind.port() == 0 {
        policy.allows_listen_ephemeral(bind.ip())
    } else {
        policy.allows_listen(bind.ip(), bind.port())
    };
    if !requested_granted {
        return NetOutcome::Failed(denied(format!("listen on {bind} is not granted")));
    }
    let listener = match TokioListener::bind(bind).await {
        Ok(listener) => listener,
        Err(error) => {
            return NetOutcome::Failed(failed(format!("listen {bind}: {error}")));
        }
    };
    let bound = match listener.local_addr() {
        Ok(bound) => bound,
        Err(error) => {
            return NetOutcome::Failed(failed(format!("listen {bind}: {error}")));
        }
    };
    if !policy.allows_listen(bound.ip(), bound.port()) {
        // The ACTUAL endpoint is not granted: drop the listener, which
        // closes the socket, and refuse.
        drop(listener);
        return NetOutcome::Failed(denied(format!("listen on {bound} is not granted")));
    }
    let id = {
        let (lock, _) = &**inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        if guard.listeners.len() >= limits.max_listeners {
            return NetOutcome::Failed(failed(format!(
                "the host already holds {} listeners",
                limits.max_listeners
            )));
        }
        let id = guard.mint();
        guard.listeners.insert(
            id,
            Arc::new(ListenerState {
                listener,
                abort: tokio::sync::Notify::new(),
            }),
        );
        id
    };
    NetOutcome::Listening {
        listener: id,
        bound,
    }
}

/// Accept one connection.
///
/// The peer is checked after the handshake, on the address the peer
/// really came from: a peer outside the allowlist is closed at once and
/// the accept is refused.
async fn accept(
    listener: u64,
    deadline: Instant,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
) -> NetOutcome {
    let listener = {
        let (lock, _) = &**inner;
        let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.listeners.get(&listener).cloned()
    };
    let Some(listener) = listener else {
        return NetOutcome::Failed(closed("the listener is closed"));
    };
    let accepted = tokio::select! {
        biased;
        result = tokio::time::timeout_at(deadline.into(), listener.listener.accept()) => match result {
            Ok(Ok(accepted)) => accepted,
            Ok(Err(error)) => {
                return NetOutcome::Failed(failed(format!("accept: {error}")));
            }
            Err(_) => {
                return NetOutcome::Failed(timed_out("accept"));
            }
        },
        _ = listener.abort.notified() => {
            return NetOutcome::Failed(closed("the listener is closed"));
        }
    };
    let (stream, peer) = accepted;
    let policy = policy_of(inner);
    if !policy.allows_accept(peer.ip(), peer.port()) {
        drop(stream);
        return NetOutcome::Failed(denied(format!("accept from {peer} is not granted")));
    }
    let id = {
        let (lock, _) = &**inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        if guard.sockets.len() >= limits.max_sockets {
            drop(stream);
            return NetOutcome::Failed(failed(format!(
                "the host already holds {} sockets",
                limits.max_sockets
            )));
        }
        let id = guard.mint();
        guard
            .sockets
            .insert(id, Arc::new(socket_state(stream, peer)));
        id
    };
    NetOutcome::Accepted { socket: id, peer }
}

/// Read from one socket.
///
/// A stream read returns what the peer has ALREADY sent: the first
/// nonempty read wins, never "fill the buffer first". Filling would
/// block a request / response exchange whose peer is waiting for our
/// answer. `max == 0` returns an empty buffer without reading at all.
async fn read(
    socket: u64,
    max: usize,
    deadline: Instant,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
) -> NetOutcome {
    let Some(socket) = ({
        let (lock, _) = &**inner;
        let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.sockets.get(&socket).cloned()
    }) else {
        return NetOutcome::Failed(closed("the socket is closed"));
    };
    if max == 0 {
        return NetOutcome::Read(TcpRead::Bytes(Vec::new()));
    }
    let cap = max.min(limits.max_read_bytes.max(1));
    let mut storage = vec![0u8; cap];
    let mut guard = socket.read.lock().await;
    if socket.closed.load(Ordering::Acquire) {
        return NetOutcome::Failed(closed("the socket is closed"));
    }
    let Some(stream) = guard.as_mut() else {
        return NetOutcome::Failed(closed("the socket is closed"));
    };
    tokio::select! {
        biased;
        result = tokio::time::timeout_at(deadline.into(), stream.read(&mut storage)) => match result {
            Ok(Ok(0)) => NetOutcome::Read(TcpRead::Eof),
            Ok(Ok(count)) => NetOutcome::Read(TcpRead::Bytes(storage[..count].to_vec())),
            Ok(Err(error)) => NetOutcome::Failed(failed(format!("read: {error}"))),
            Err(_) => NetOutcome::Read(TcpRead::Timeout),
        },
        _ = socket.abort.notified() => NetOutcome::Failed(closed("the socket is closed")),
    }
}

/// Write to one socket and report how many bytes actually went out.
///
/// A write that runs out of time mid-way is NOT a failure: the count
/// says how far it got, and the caller decides what to do with the rest.
async fn write(
    socket: u64,
    bytes: Vec<u8>,
    deadline: Instant,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
    limits: &NetLimits,
) -> NetOutcome {
    let Some(socket) = ({
        let (lock, _) = &**inner;
        let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.sockets.get(&socket).cloned()
    }) else {
        return NetOutcome::Failed(closed("the socket is closed"));
    };
    if bytes.len() > limits.max_write_bytes {
        return NetOutcome::Failed(failed(format!(
            "a write may carry at most {} bytes",
            limits.max_write_bytes
        )));
    }
    let mut written = 0usize;
    let mut guard = socket.write.lock().await;
    if socket.closed.load(Ordering::Acquire) {
        return NetOutcome::Failed(closed("the socket is closed"));
    }
    let Some(stream) = guard.as_mut() else {
        return NetOutcome::Failed(closed("the socket is closed"));
    };
    while written < bytes.len() {
        let outcome = tokio::select! {
            biased;
            result = tokio::time::timeout_at(deadline.into(), stream.write(&bytes[written..])) => match result {
                Ok(Ok(0)) => Some(NetOutcome::Failed(closed(
                    "the peer closed the connection while writing",
                ))),
                Ok(Ok(count)) => {
                    written += count;
                    None
                }
                Ok(Err(error)) => Some(NetOutcome::Failed(failed(format!("write: {error}")))),
                Err(_) => Some(NetOutcome::Written(written)),
            },
            _ = socket.abort.notified() => Some(NetOutcome::Failed(closed("the socket is closed"))),
        };
        if let Some(outcome) = outcome {
            return outcome;
        }
    }
    // tokio-rustls buffers: a TLS write reaches the wire only on a
    // flush. A plain socket's flush is a no-op.
    let flush = tokio::select! {
        biased;
        result = tokio::time::timeout_at(deadline.into(), stream.flush()) => match result {
            Ok(Err(error)) => Some(NetOutcome::Failed(failed(format!("write: {error}")))),
            Ok(Ok(())) | Err(_) => None,
        },
        _ = socket.abort.notified() => Some(NetOutcome::Failed(closed("the socket is closed"))),
    };
    if let Some(outcome) = flush {
        return outcome;
    }
    NetOutcome::Written(written)
}

/// Upgrade one registered socket to TLS in place (ADR-091 upgrade-tls).
///
/// Both halves are taken with `try_lock`: an upgrade never waits for a
/// read or a write already in flight, it refuses with `resource-busy`.
/// The id leaves the table before the handshake, so a refused or
/// cancelled handshake leaves it GONE — every later operation is
/// `stream-closed` — and a success re-inserts the same id with the TLS
/// halves.
async fn tls_upgrade(
    socket: u64,
    mode: TlsMode,
    deadline: Instant,
    inner: &Arc<(Mutex<ReactorInner>, Condvar)>,
) -> NetOutcome {
    let state = {
        let (lock, _) = &**inner;
        let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.sockets.get(&socket).cloned()
    };
    let Some(state) = state else {
        return NetOutcome::Failed(closed("the socket is closed"));
    };
    let mut read = match state.read.try_lock() {
        Ok(guard) => guard,
        Err(_) => return NetOutcome::Failed(busy("a read is in flight on the socket")),
    };
    let mut write = match state.write.try_lock() {
        Ok(guard) => guard,
        Err(_) => return NetOutcome::Failed(busy("a write is in flight on the socket")),
    };
    if state.closed.load(Ordering::Acquire) {
        return NetOutcome::Failed(closed("the socket is closed"));
    }
    let (Some(read_half), Some(write_half)) = (read.take(), write.take()) else {
        return NetOutcome::Failed(closed("the socket is closed"));
    };
    {
        let (lock, _) = &**inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.sockets.remove(&socket);
    }
    let halves = Halves {
        read: read_half,
        write: write_half,
    };
    let handshake = match mode {
        TlsMode::Client { server_name, roots } => {
            let config = match client_config(roots) {
                Ok(config) => config,
                Err(failure) => return NetOutcome::Failed(failure),
            };
            // DNS name or IP literal, judged exactly as written.
            let name = match rustls_pki_types::ServerName::try_from(server_name) {
                Ok(name) => name,
                Err(_) => {
                    return NetOutcome::Failed(invalid(
                        "a TLS server name must be a DNS name or an IP address",
                    ));
                }
            };
            let connector = TlsConnector::from(Arc::new(config));
            tokio::time::timeout_at(deadline.into(), connector.connect(name, halves))
                .await
                .map(|result| result.map(TlsStream::Client).map_err(handshake_failure))
        }
        TlsMode::Server {
            certificate,
            private_key,
        } => {
            let config = match server_config(certificate, private_key) {
                Ok(config) => config,
                Err(failure) => return NetOutcome::Failed(failure),
            };
            let acceptor = TlsAcceptor::from(Arc::new(config));
            tokio::time::timeout_at(deadline.into(), acceptor.accept(halves))
                .await
                .map(|result| result.map(TlsStream::Server).map_err(handshake_failure))
        }
    };
    let tls = match handshake {
        Ok(Ok(tls)) => tls,
        Ok(Err(failure)) => return NetOutcome::Failed(failure),
        Err(_) => return NetOutcome::Failed(timed_out("tls handshake")),
    };
    let (tls_read, tls_write) = tokio::io::split(tls);
    *read = Some(Box::new(tls_read));
    *write = Some(Box::new(tls_write));
    state.tls.store(true, Ordering::Release);
    {
        let (lock, _) = &**inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.sockets.insert(socket, Arc::clone(&state));
    }
    NetOutcome::Upgraded {
        socket,
        peer: state.peer,
    }
}

/// A client configuration that verifies the chain and the host name.
/// `roots` is PEM; `None` trusts the compiled-in Mozilla roots.
fn client_config(roots: Option<Vec<u8>>) -> Result<rustls::ClientConfig, HostFailure> {
    let mut store = rustls::RootCertStore::empty();
    match roots {
        None => store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
        Some(pem) => {
            for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
                let cert = cert.map_err(|error| invalid(format!("TLS roots: {error}")))?;
                store
                    .add(cert)
                    .map_err(|error| invalid(format!("TLS roots: {error}")))?;
            }
            if store.roots.is_empty() {
                return Err(invalid("TLS roots: the PEM carried no certificate"));
            }
        }
    }
    Ok(rustls::ClientConfig::builder()
        .with_root_certificates(store)
        .with_no_client_auth())
}

/// A server configuration over one PEM chain and one PEM key.
fn server_config(
    certificate: Vec<u8>,
    private_key: Vec<u8>,
) -> Result<rustls::ServerConfig, HostFailure> {
    let certs = rustls_pemfile::certs(&mut certificate.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| invalid(format!("TLS certificate: {error}")))?;
    if certs.is_empty() {
        return Err(invalid("TLS certificate: the PEM carried no certificate"));
    }
    let key = rustls_pemfile::private_key(&mut private_key.as_slice())
        .map_err(|error| invalid(format!("TLS private key: {error}")))?
        .ok_or_else(|| invalid("TLS private key: the PEM carried no key"))?;
    rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|error| invalid(format!("TLS server configuration: {error}")))
}

/// Classify a handshake failure: a certificate or host-name refusal is
/// `tls-verification-failed`, everything else `backend-failed`.
fn handshake_failure(error: std::io::Error) -> HostFailure {
    let verification = error
        .get_ref()
        .and_then(|source| source.downcast_ref::<rustls::Error>())
        .is_some_and(|error| matches!(error, rustls::Error::InvalidCertificate(_)));
    if verification {
        HostFailure {
            class: "tls-verification-failed",
            message: format!("tls handshake: {error}"),
        }
    } else {
        failed(format!("tls handshake: {error}"))
    }
}

/// Close one socket exactly once.
async fn close_socket(socket: u64, inner: &Arc<(Mutex<ReactorInner>, Condvar)>) -> NetOutcome {
    let removed = {
        let (lock, _) = &**inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.sockets.remove(&socket)
    };
    if let Some(socket) = removed {
        release(socket).await;
    }
    NetOutcome::Closed
}

/// Close one listener exactly once.
fn close_listener(listener: u64, inner: &Arc<(Mutex<ReactorInner>, Condvar)>) -> NetOutcome {
    let removed = {
        let (lock, _) = &**inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.listeners.remove(&listener)
    };
    if let Some(listener) = removed {
        // Wake an accept that is waiting on this listener: the close is
        // immediate, not "after the next connection arrives".
        listener.abort.notify_waiters();
        listener.abort.notify_one();
    }
    NetOutcome::Closed
}

// ── the substrate the programs use ────────────────────────────────

/// The owner id the blocking path uses. It is RESERVED, so it can
/// never collide with a VM-minted owner.
const BLOCKING_OWNER: u64 = u64::MAX;

/// The native socket substrate: the endpoint allowlist plus the
/// reactor.
pub struct TcpNet {
    reactor: Arc<Reactor>,
    /// Request identities for the blocking path.
    next_request: AtomicUsize,
}

impl TcpNet {
    /// Build the substrate. The reactor thread starts on first use.
    pub fn new(policy: NetPolicy, limits: NetLimits) -> Arc<Self> {
        Arc::new(Self {
            reactor: Arc::new(Reactor::new(policy, limits)),
            next_request: AtomicUsize::new(1),
        })
    }

    /// Replace the endpoint allowlist in force. The host calls this at
    /// call time, so a host policy flipped after install is in force at
    /// once — and a program can never widen it.
    pub fn set_policy(&self, policy: NetPolicy) {
        let (lock, _) = &*self.reactor.inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.policy = Arc::new(policy);
    }

    /// The bounds in force.
    pub fn limits(&self) -> NetLimits {
        self.reactor.limits
    }

    // ── the blocking convenience path ────────────────────────────
    //
    // The loopback contract uses this; it is the same reactor with a
    // direct answer instead of a queue.

    /// Run one request and wait for its answer.
    fn call(&self, operation: NetRequest, timeout: Duration) -> Result<NetOutcome, EvalError> {
        let deadline = Instant::now() + self.reactor.limits.max_timeout.min(timeout);
        let (reply, answers) = std::sync::mpsc::sync_channel(1);
        let request = self.next_request.fetch_add(1, Ordering::Relaxed) as u64;
        self.reactor
            .dispatch(BLOCKING_OWNER, request, deadline, operation, Some(reply))?;
        let bound = self.reactor.limits.max_timeout + Duration::from_secs(5);
        match answers.recv_timeout(bound) {
            Ok(outcome) => Ok(outcome),
            Err(_) => Err(backend("the network reactor did not answer")),
        }
    }

    /// Dial one endpoint and return the connected socket.
    pub fn connect(
        self: &Arc<Self>,
        target: SocketAddr,
        timeout: Duration,
    ) -> Result<TcpSocket, EvalError> {
        match self.call(NetRequest::Connect { target }, timeout)? {
            NetOutcome::Connected { socket, peer } => Ok(TcpSocket {
                net: Arc::clone(self),
                id: socket,
                peer,
            }),
            NetOutcome::Failed(failure) => Err(refusal(failure)),
            other => Err(unexpected(other)),
        }
    }

    /// Dial a NAMED endpoint and return the connected socket.
    ///
    /// The name is resolved by the host, every resolved candidate is
    /// checked against the endpoint allowlist on its own, and the
    /// granted candidate is dialed by its exact address.
    pub fn connect_host(
        self: &Arc<Self>,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<TcpSocket, EvalError> {
        match self.call(
            NetRequest::ConnectHost {
                host: host.to_string(),
                port,
            },
            timeout,
        )? {
            NetOutcome::Connected { socket, peer } => Ok(TcpSocket {
                net: Arc::clone(self),
                id: socket,
                peer,
            }),
            NetOutcome::Failed(failure) => Err(refusal(failure)),
            other => Err(unexpected(other)),
        }
    }

    /// Bind one endpoint and return the listener.
    pub fn listen(self: &Arc<Self>, bind: SocketAddr) -> Result<TcpListener, EvalError> {
        let timeout = self.reactor.limits.max_timeout;
        match self.call(NetRequest::Listen { bind }, timeout)? {
            NetOutcome::Listening { listener, bound } => Ok(TcpListener {
                net: Arc::clone(self),
                id: listener,
                bound,
            }),
            NetOutcome::Failed(failure) => Err(refusal(failure)),
            other => Err(unexpected(other)),
        }
    }
}

/// Rebuild a typed refusal on the calling thread. `EvalError` is not
/// `Send`, so the reactor hands back the class and the message and the
/// caller rebuilds the error where it belongs.
fn refusal(failure: HostFailure) -> EvalError {
    EvalError::custom(format!("{}: {}", failure.class, failure.message))
}

/// The reactor answered something the request did not ask for.
fn unexpected(outcome: NetOutcome) -> EvalError {
    backend(format!(
        "the network reactor answered the wrong request: {outcome:?}"
    ))
}

/// One connected socket.
///
/// The handle owns the right to use the socket; the reactor owns the
/// descriptor. After [`TcpSocket::close`] every operation is a
/// `stream-closed` refusal, and closing twice is not an error.
pub struct TcpSocket {
    net: Arc<TcpNet>,
    id: u64,
    peer: SocketAddr,
}

impl TcpSocket {
    /// The address the peer really answered on.
    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    /// The handle id the reactor knows this socket by.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Read up to `max` bytes. The first nonempty read wins.
    pub fn read(&self, max: usize, timeout: Duration) -> Result<TcpRead, EvalError> {
        match self.net.call(
            NetRequest::Read {
                socket: self.id,
                max,
            },
            timeout,
        )? {
            NetOutcome::Read(outcome) => Ok(outcome),
            NetOutcome::Failed(failure) => Err(refusal(failure)),
            other => Err(unexpected(other)),
        }
    }

    /// Write `bytes` and return how many bytes were actually written.
    pub fn write(&self, bytes: &[u8], timeout: Duration) -> Result<usize, EvalError> {
        match self.net.call(
            NetRequest::Write {
                socket: self.id,
                bytes: bytes.to_vec(),
            },
            timeout,
        )? {
            NetOutcome::Written(count) => Ok(count),
            NetOutcome::Failed(failure) => Err(refusal(failure)),
            other => Err(unexpected(other)),
        }
    }

    /// Close the socket. Idempotent.
    pub fn close(&self) -> Result<(), EvalError> {
        let timeout = self.net.reactor.limits.max_timeout;
        match self
            .net
            .call(NetRequest::CloseSocket { socket: self.id }, timeout)?
        {
            NetOutcome::Closed => Ok(()),
            NetOutcome::Failed(failure) => Err(refusal(failure)),
            other => Err(unexpected(other)),
        }
    }
}

/// One listener.
pub struct TcpListener {
    net: Arc<TcpNet>,
    id: u64,
    bound: SocketAddr,
}

impl TcpListener {
    /// The address the listener really bound.
    pub fn bound(&self) -> SocketAddr {
        self.bound
    }

    /// The handle id the reactor knows this listener by.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Accept one connection.
    pub fn accept(&self, timeout: Duration) -> Result<TcpSocket, EvalError> {
        match self
            .net
            .call(NetRequest::Accept { listener: self.id }, timeout)?
        {
            NetOutcome::Accepted { socket, peer } => Ok(TcpSocket {
                net: Arc::clone(&self.net),
                id: socket,
                peer,
            }),
            NetOutcome::Failed(failure) => Err(refusal(failure)),
            other => Err(unexpected(other)),
        }
    }

    /// Close the listener. Idempotent.
    pub fn close(&self) -> Result<(), EvalError> {
        let timeout = self.net.reactor.limits.max_timeout;
        match self
            .net
            .call(NetRequest::CloseListener { listener: self.id }, timeout)?
        {
            NetOutcome::Closed => Ok(()),
            NetOutcome::Failed(failure) => Err(refusal(failure)),
            other => Err(unexpected(other)),
        }
    }
}

// ── the bridge face ──────────────────────────────────────────────

impl AsyncNetHost for TcpNet {
    fn submit(
        &self,
        owner: u64,
        request: u64,
        operation: NetRequest,
        deadline: Instant,
    ) -> Result<(), EvalError> {
        self.reactor
            .dispatch(owner, request, deadline, operation, None)
    }

    fn poll(&self, owner: u64) -> Vec<(u64, NetOutcome)> {
        let (lock, _) = &*self.reactor.inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        let mut out = Vec::new();
        let mut index = 0;
        while index < guard.done.len() {
            if guard.done[index].0 == owner {
                let (_, request, outcome) = guard.done.remove(index);
                guard.pending.remove(&(owner, request));
                out.push((request, outcome));
            } else {
                index += 1;
            }
        }
        out
    }

    fn has_pending(&self, owner: u64) -> bool {
        let (lock, _) = &*self.reactor.inner;
        let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.pending.keys().any(|(pending, _)| *pending == owner)
    }

    fn wait(&self, owner: u64, timeout: Duration) {
        let (lock, cv) = &*self.reactor.inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        let deadline = Instant::now() + timeout;
        loop {
            if guard.done.iter().any(|(done, _, _)| *done == owner) {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let (next, _) = cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|error| error.into_inner());
            guard = next;
        }
    }

    fn poll_expired(&self, owner: u64) -> Vec<u64> {
        let (lock, _) = &*self.reactor.inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        let expired: Vec<(u64, u64)> = guard
            .pending
            .iter()
            .filter(|((pending, request), booking)| {
                *pending == owner
                    && booking.deadline <= now
                    && !guard.done.iter().any(|(done_owner, done_request, _)| {
                        *done_owner == owner && done_request == request
                    })
            })
            .map(|(key, _)| *key)
            .collect();
        let mut out = Vec::new();
        for key in expired {
            guard.abandon(key);
            out.push(key.1);
        }
        out
    }

    fn reconcile(&self, owner: u64, live: &[u64]) {
        let (lock, _) = &*self.reactor.inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        let mut index = 0;
        while index < guard.done.len() {
            let (completed_owner, request, _) = &guard.done[index];
            if *completed_owner == owner && !live.contains(request) {
                let (_, request, outcome) = guard.done.remove(index);
                guard.pending.remove(&(owner, request));
                dispose(&mut guard, &outcome);
            } else {
                index += 1;
            }
        }
        let dropped: Vec<(u64, u64)> = guard
            .pending
            .keys()
            .filter(|(pending, request)| *pending == owner && !live.contains(request))
            .copied()
            .collect();
        for key in dropped {
            guard.abandon(key);
        }
    }

    /// Install the scheduler's wake handle.
    ///
    /// The reactor calls it whenever a completion becomes visible, so a
    /// scheduler blocked on this queue wakes instead of polling. The
    /// handle is the HOST's, never the program's: installing one cannot
    /// widen what the substrate may do.
    fn set_wake(&self, wake: Arc<zio_core::io::IoWake>) -> bool {
        let (lock, _) = &*self.reactor.inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        guard.wake = Some(wake);
        true
    }

    /// Dispose one socket NOW.
    ///
    /// The descriptor leaves the table immediately, so no later request
    /// can address it and the handle is dead at once. The descriptor
    /// itself is closed by the reactor, on its own channel, so a
    /// saturated request queue cannot delay the close.
    fn close_socket(&self, socket: u64) {
        let removed = {
            let (lock, _) = &*self.reactor.inner;
            let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            guard.sockets.remove(&socket)
        };
        if let Some(state) = removed {
            state.closed.store(true, Ordering::Release);
            state.abort.notify_waiters();
            state.abort.notify_one();
            let closer = self
                .reactor
                .closer
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            if let Some(closer) = closer {
                let _ = closer.send(CloseJob {
                    socket: Some(state),
                });
            }
        }
    }

    /// Dispose one listener NOW. Idempotent.
    fn close_listener(&self, listener: u64) {
        let removed = {
            let (lock, _) = &*self.reactor.inner;
            let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            guard.listeners.remove(&listener)
        };
        if let Some(listener) = removed {
            // The descriptor leaves the table at once; the wake ends an
            // accept that is already waiting on it (or leaves a permit
            // for one about to wait).
            listener.abort.notify_waiters();
            listener.abort.notify_one();
        }
    }
}

#[cfg(test)]
mod resolver_tests {
    use super::*;
    use std::sync::mpsc;

    /// A cancelled request must NOT release the resolver permit: the OS
    /// lookup cannot be cancelled, so the permit lives inside the
    /// blocking job and comes back only when the job itself returns.
    #[tokio::test(flavor = "current_thread")]
    async fn a_cancelled_lookup_holds_its_permit_until_the_job_returns() {
        let resolvers = Arc::new(tokio::sync::Semaphore::new(1));
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut first = Box::pin(resolve_with(
            "blocked.test".to_string(),
            9,
            deadline,
            &resolvers,
            move |_, _| {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                Ok(Vec::new())
            },
        ));
        tokio::select! {
            _ = &mut first => panic!("the lookup finished before it started"),
            _ = started_rx => {}
        }
        assert_eq!(
            resolvers.available_permits(),
            0,
            "the job holds the only permit"
        );
        drop(first);
        assert_eq!(
            resolvers.available_permits(),
            0,
            "cancelling the request must not free the job's permit"
        );
        let refused = resolve_with(
            "second.test".to_string(),
            9,
            Instant::now() + Duration::from_millis(50),
            &resolvers,
            |_, _| Ok(Vec::new()),
        )
        .await
        .expect_err("a second lookup cannot start while the job holds the permit");
        assert_eq!(refused.class, "timeout");
        release_tx.send(()).expect("release the blocked lookup");
        for _ in 0..100 {
            if resolvers.available_permits() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            resolvers.available_permits(),
            1,
            "the permit comes back when the job returns"
        );
        let candidates = resolve_with(
            "third.test".to_string(),
            9,
            Instant::now() + Duration::from_secs(5),
            &resolvers,
            |_, _| {
                Ok(vec![SocketAddr::new(
                    IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    9,
                )])
            },
        )
        .await
        .expect("the resolver works again");
        assert_eq!(candidates.len(), 1);
    }
}
