//! ZIO execution harness (ZIO-008).
//! See docs/plan/history/specs/2026-10-16-zio-execution-harness-contract.md.
//!
//! Slice 1 delivered the typed session surface: session/run identity, the
//! capability set, compile/eval envelopes, and the cancel flag. Slice 2
//! lands the real `eval` — output capture through [`BudgetedIoHost`],
//! capability gates through [`CapabilityEnforcingIoHost`], and the
//! fuel + wall-clock budgets — plus `run_image` (contract §14) and the
//! typed `CapabilityDenied`/`TimedOut` errors. Slice 3a wires the cancel
//! token into the evaluator's fuel checkpoint, so a concurrent caller can
//! stop a running eval; process-group kill isolation on non-cancellable
//! calls and observer `events[]` wiring remain. Slice 4 tracks the
//! in-flight `RunId` per session so a launcher can address `cancel` by
//! `SessionId + RunId` (contract §3/§9).

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::error::EvalError;
use crate::io::{BufferIoHost, EntryMeta, HostStream, IoHost, OpenMode};
use crate::span::Span;
use crate::value::Value;
use crate::vfs::{ExternalMount, MirrorMount, VfsHost};

/// Unique session id (process-wide counter; contract §2).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SessionId(pub u64);

impl SessionId {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Unique run id within a session (contract §3). Every compile/eval/run
/// call produces one, and the result envelope returns it unchanged.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct RunId(pub u64);

/// Capability bits the launcher grants to a session (contract §4).
///
/// The set is fixed at session construction; the harness never grants a
/// bit itself. Slice 1 declared the surface; Slice 2 enforces it through
/// [`CapabilityEnforcingIoHost`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CapabilitySet {
    bits: u64,
}

impl CapabilitySet {
    pub fn empty() -> Self {
        Self { bits: 0 }
    }
    pub fn with(bit: Capability) -> Self {
        Self {
            bits: 1 << bit as u64,
        }
    }
    /// Combine two granted sets. The union is still fixed by the caller
    /// at session construction; the harness never grants a bit itself.
    pub fn union(&self, other: &Self) -> Self {
        Self {
            bits: self.bits | other.bits,
        }
    }
    /// Build a set from several capabilities at once (the multi-argument
    /// counterpart of [`CapabilitySet::with`]).
    pub fn from_bits(bits: impl IntoIterator<Item = Capability>) -> Self {
        Self {
            bits: bits.into_iter().fold(0, |acc, bit| acc | (1 << bit as u64)),
        }
    }
    pub fn contains(&self, bit: Capability) -> bool {
        self.bits & (1 << bit as u64) != 0
    }
    pub fn is_empty(&self) -> bool {
        self.bits == 0
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Capability {
    FileRead = 0,
    FileWrite = 1,
    Network = 2,
    ProcessSpawn = 3,
    JsEngine = 4,
    /// ADR-065 decision 2 / ADR-079 §9.4: the session-level exception
    /// for the continuation barrier. The host declares that THIS
    /// SESSION may re-enter a continuation captured inside a barrier
    /// domain (a captured continuation may cross the host call
    /// boundary and be invoked after it exited), on the premise that
    /// the host promises both ends keep compatible stack
    /// representations. The bit is a SESSION capability, not an
    /// per-entry allowlist, and it lifts the gate-2 barrier refusal
    /// ONLY — gate 3 (run-token ownership) stays independent, so a
    /// cross-run invoke is still refused by ownership.
    ContinuationEscape = 5,
    /// ADR-084 decision 1: `(host/argv)` on the script surface. The bit
    /// is the SCRIPT face of the same capability set — `--grant argv`
    /// no longer has a parallel flag, and the binding is installed
    /// whether or not the bit is held. Calling it without the bit is a
    /// typed `CapabilityDenied` at the call site.
    Argv = 6,
    /// ADR-084 decision 1: `(host/exit n)` on the script surface, with
    /// the same grant-and-bind discipline as [`Capability::Argv`].
    Exit = 7,
}

impl Capability {
    /// Every bit, in declaration order. A new bit belongs here and in
    /// [`Capability::name`]; the `match` in `name` makes the omission a
    /// compile error.
    pub const ALL: [Capability; 8] = [
        Capability::FileRead,
        Capability::FileWrite,
        Capability::Network,
        Capability::ProcessSpawn,
        Capability::JsEngine,
        Capability::ContinuationEscape,
        Capability::Argv,
        Capability::Exit,
    ];

    /// The capability's literal name, the same vocabulary the launcher
    /// uses in `--grant` and error messages ("Argv", "FileRead", …).
    pub fn name(self) -> &'static str {
        match self {
            Capability::FileRead => "FileRead",
            Capability::FileWrite => "FileWrite",
            Capability::Network => "Network",
            Capability::ProcessSpawn => "ProcessSpawn",
            Capability::JsEngine => "JsEngine",
            Capability::ContinuationEscape => "ContinuationEscape",
            Capability::Argv => "Argv",
            Capability::Exit => "Exit",
        }
    }

    /// Map a script `--grant` name to its bit (ADR-084 decision 1). This
    /// is the only grant vocabulary the script launcher knows: an
    /// unknown name returns `None`, and the launcher refuses the run
    /// before the script executes (decision 4).
    ///
    /// `js` is the script face of the `JsEngine` bit: it arms the
    /// vendored foreign require runtime (ADR-087 D4.3/D6) on the same
    /// one-capability-set discipline every other grant follows.
    ///
    /// `net` is the script face of the `Network` bit: it arms the
    /// network surface itself. The endpoint allowlist stays a SEPARATE
    /// launcher-written grant (`--grant-net connect=HOST:PORT`), so the
    /// bit opens the door and the endpoint list still names the only
    /// reachable addresses.
    pub fn from_script_grant(name: &str) -> Option<Self> {
        match name {
            "argv" => Some(Capability::Argv),
            "exit" => Some(Capability::Exit),
            "js" => Some(Capability::JsEngine),
            "net" => Some(Capability::Network),
            _ => None,
        }
    }
}

/// Compile result envelope (contract §5). Compilation is a static phase:
/// no user code runs, so there is no output stream on this envelope.
#[derive(Debug)]
pub struct CompileResult {
    pub module: Option<Value>,
    pub exports: Vec<String>,
    pub dependencies: Vec<String>,
    pub warnings: Vec<Diagnostic>,
    pub errors: Vec<Diagnostic>,
    pub run_id: RunId,
}

/// Run result envelope (contract §6). `value` and `error` are mutually
/// exclusive; when both are present, `error` wins. A paused run reports
/// neither: `paused` carries the resume handle instead (WP-06 slice 3,
/// ADR-032).
#[derive(Debug)]
pub struct RunResult {
    pub value: Option<Value>,
    pub error: Option<EvalError>,
    pub output: Vec<String>,
    pub events: Vec<ObserverEvent>,
    pub fuel_spent: u64,
    pub run_id: RunId,
    pub paused: Option<PauseInfo>,
    /// The session's capability set at the run boundary (ADR-084
    /// decision 6): the run envelope carries what this run actually
    /// held, so an embedding host can introspect authority without
    /// holding the session. Always fixed at session construction.
    pub capabilities: CapabilitySet,
}

/// The pause handle a host uses to resume a paused run (WP-06 slice 3,
/// ADR-032): an opaque token plus plain-data identity for the envelope.
/// Valid on the session's own thread until it is used, expired, or the
/// session closes.
#[derive(Debug, Clone)]
pub struct PauseInfo {
    pub token: String,
    pub run_id: RunId,
    pub version: u64,
    /// Remaining validity in milliseconds at pause time. `None` = the
    /// session configured no expiry.
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub message: String,
    pub span: Option<Span>,
}

/// Harness-level event on a run envelope (contract §6/§7). Observer
/// wiring of the evaluator event stream is a Slice 3 item; Slice 2 emits
/// the `OutputTruncated` warning from the budget wrapper.
#[derive(Debug, Clone)]
pub struct ObserverEvent {
    pub kind: String,
    pub span: Option<Span>,
}

/// Budgets the launcher attaches to a session (contract §8). Every item
/// is opt-in: `None` means "use the default" or "do not check".
#[derive(Clone, Debug, Default)]
pub struct Budgets {
    /// Fuel cap in evaluator nodes. `None` = use the eval default.
    pub fuel: Option<u64>,
    /// Wall-clock cap. `None` = unbounded (do not check).
    pub max_duration: Option<Duration>,
    /// Per-stream output cap. `None` = unbounded.
    pub max_output_bytes: Option<usize>,
    /// Max nested evaluation frames. `None` = harness default
    /// ([`DEFAULT_RUN_DEPTH`]); `Some(0)` explicitly unbounded.
    pub depth: Option<u64>,
}

/// Session configuration.
#[derive(Clone, Debug)]
pub struct SessionDefaults {
    /// Fuel cap. None = use eval's step_limit default.
    pub fuel: Option<u64>,
    /// Wall-clock cap for a run. `None` = unbounded (do not check).
    pub max_duration: Option<Duration>,
    /// Per-stream output cap (contract §7). `None` = unbounded.
    pub max_output_bytes: Option<usize>,
    /// Max nested evaluation frames. `None` = [`DEFAULT_RUN_DEPTH`].
    pub depth: Option<u64>,
    /// How long a paused run stays resumable (WP-06 slice 3, ADR-032).
    /// `None` disables expiry; the default is five minutes.
    pub pause_ttl: Option<Duration>,
}

impl Default for SessionDefaults {
    fn default() -> Self {
        Self {
            fuel: None,
            max_duration: None,
            max_output_bytes: None,
            depth: None,
            pause_ttl: Some(Duration::from_secs(300)),
        }
    }
}

/// Depth ceiling a harness run arms when the launcher did not name one.
///
/// Sized above any legitimate program depth the AST evaluator reaches
/// in practice, and far below what runaway recursion would consume in
/// time or stack segments before reporting; combined with the
/// evaluator's segment grower this keeps a hostile candidate from
/// aborting the host process. `Some(0)` in `Budgets`/`SessionDefaults`
/// explicitly lifts it.
pub const DEFAULT_RUN_DEPTH: u64 = 100_000;

impl SessionDefaults {
    /// Construct with explicit budgets.
    pub fn with_budgets(budgets: Budgets) -> Self {
        Self {
            fuel: budgets.fuel,
            max_duration: budgets.max_duration,
            max_output_bytes: budgets.max_output_bytes,
            depth: budgets.depth,
            pause_ttl: Some(Duration::from_secs(300)),
        }
    }

    /// The depth ceiling this session arms on a run: the caller's, or
    /// the harness default when unspecified.
    pub fn depth_ceiling(&self) -> u64 {
        self.depth.unwrap_or(DEFAULT_RUN_DEPTH)
    }
}

/// The continuation-barrier exception publication guard (ADR-079 §9.4).
///
/// The session's `ContinuationEscape` bit is a SESSION capability: while
/// the guard is alive, a continuation captured inside a barrier domain
/// may be invoked after that domain exited (gate 2 lifted). Gate 3 — the
/// run-token ownership check — stays independent, so a cross-run invoke
/// is still refused by ownership even with the exception on. The
/// previous publication is restored when the guard drops, so a nested
/// session keeps its own grant.
struct BarrierEscapeGuard {
    previous: bool,
}

impl Drop for BarrierEscapeGuard {
    fn drop(&mut self) {
        crate::barrier::set_escape_allowed(self.previous);
    }
}

/// Publish the session's continuation-barrier exception for the duration
/// of a run.
fn barrier_escape(capabilities: &CapabilitySet) -> BarrierEscapeGuard {
    let previous =
        crate::barrier::set_escape_allowed(capabilities.contains(Capability::ContinuationEscape));
    BarrierEscapeGuard { previous }
}

/// Session state (contract §2).
///
/// Sessions hold almost no state: the immutable capability set, budget
/// defaults, the cancel flag, a poison marker, and the session-level
/// virtual file substrate — the one piece of state a run leaves behind.
/// Files written by one run are readable by the next run of the same
/// session; other sessions never see them. Each run still executes in a
/// fresh `language_context`, so no other user-visible state leaks
/// between runs.
/// A parked paused run (WP-06 slice 3, ADR-032): the capture context, the
/// resumable state, the output probe, and the token identity. Same-thread
/// by the session's ownership discipline (ADR-014); the context and the
/// snapshot keep their heap subgraph rooted until resume, expiry, or drop.
struct ParkedPause {
    run_id: RunId,
    version: u64,
    expires_at: Option<Instant>,
    ctx: crate::context::EvalContext,
    state: crate::vm::engine::PausedRunState,
    probe: BudgetedIoHost,
}

pub struct Session {
    pub id: SessionId,
    capabilities: CapabilitySet,
    defaults: SessionDefaults,
    /// Session-level virtual file substrate — the session workspace
    /// (ADR-046 会话工作区): the `BufferIoHost` file map lives for the
    /// session, not the run. A run that `spit`s a file is readable by
    /// the next run of the same session (the MCP multi-run workflow:
    /// write in one run, read back in a later run), and other sessions
    /// never see them. Still a pure in-memory FS — canonicalize keeps
    /// its virtual-paths-only semantics, nothing touches the real
    /// filesystem. Output capture and stdin stay per-run: every run
    /// forks the substrate with fresh output/input buffers, so print
    /// capture and `read_line` are exactly as per-run as before. A byte
    /// quota travels in the shared file table when the launcher supplied
    /// one (`with_workspace`).
    substrate: BufferIoHost,
    /// The session's read-only mirror mount (ADR-046 镜像挂载), if any.
    /// Shared by every run of the session; immutable, so it never widens
    /// what a run can write. When mounts are active the run's IoHost is
    /// a [`VfsHost`] composing workspace + mirror + externals.
    mirror: Option<Arc<MirrorMount>>,
    /// Explicit external mounts (ADR-046 外部挂载: 宿主绑定授予范围),
    /// P3's wiring point. Empty by default.
    externals: Vec<ExternalMount>,
    cancel_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    /// The parked paused run, if any. Monotonic version source for the
    /// token protocol: a re-park after a resume always increments.
    paused: RefCell<Option<ParkedPause>>,
    pause_version: Cell<u64>,
    /// The `RunId` of the run currently executing on this session, if
    /// any. Published before an eval/compile/run starts and cleared when
    /// it returns, so a launcher can address `cancel` by
    /// `SessionId + RunId` without touching the (non-`Send`) session
    /// (contract §3/§9). It is plain data, so only the tracker — never a
    /// `Value` — crosses threads.
    in_flight: Arc<Mutex<Option<RunId>>>,
    poisoned: bool,
    /// Module registry (Slice 1: empty; reserved for later).
    _modules: Mutex<Vec<Value>>,
}

impl Session {
    /// Create a new session. Capabilities are granted by the launcher and
    /// are immutable for the session's lifetime (contract §4).
    pub fn new(capabilities: CapabilitySet, defaults: SessionDefaults) -> Self {
        Self {
            id: SessionId::new(),
            capabilities,
            defaults,
            substrate: BufferIoHost::new(),
            mirror: None,
            externals: Vec::new(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            pause_flag: Arc::new(AtomicBool::new(false)),
            paused: RefCell::new(None),
            pause_version: Cell::new(0),
            in_flight: Arc::new(Mutex::new(None)),
            poisoned: false,
            _modules: Mutex::new(Vec::new()),
        }
    }

    /// Attach the session's mounts (ADR-046): an optional read-only
    /// mirror over a validated archive and explicit external host
    /// bindings. Mount points must be disjoint — an overlap is a
    /// configuration error, rejected here at attach time, not at run
    /// time. The mounts are shared by every run of the session and never
    /// widen its capabilities.
    pub fn with_mounts(
        mut self,
        mirror: Option<MirrorMount>,
        externals: Vec<ExternalMount>,
    ) -> Result<Self, EvalError> {
        let mirror_point = mirror.as_ref().map(|m| m.mount_point());
        let points: Vec<&str> = externals.iter().map(|m| m.mount_point.as_str()).collect();
        crate::vfs::validate_mount_points(mirror_point, &points)?;
        self.mirror = mirror.map(Arc::new);
        self.externals = externals;
        Ok(self)
    }

    /// Replace the session workspace (e.g. one carrying a byte quota,
    /// [`BufferIoHost::with_quota`]). The table stays session-level:
    /// every run forks it with shared files, so the quota is one budget
    /// for the whole session.
    pub fn with_workspace(mut self, workspace: BufferIoHost) -> Self {
        self.substrate = workspace;
        self
    }

    pub fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// The `IoHost` one run executes against: the session workspace fork
    /// (shared files, fresh streams), composed into the mounted VFS when
    /// mounts are attached (ADR-046). Mirror and external mounts are
    /// shared across runs — the mirror is immutable, the externals are
    /// host-owned bindings — while the workspace keeps its fork-per-run
    /// stream semantics.
    fn run_io(&self) -> Result<Arc<dyn IoHost>, EvalError> {
        let workspace = self.substrate.fork_with_shared_files();
        if self.mirror.is_none() && self.externals.is_empty() {
            return Ok(Arc::new(workspace));
        }
        let vfs = VfsHost::new(workspace, self.mirror.clone(), self.externals.clone())?;
        Ok(Arc::new(vfs))
    }
    /// The flag a concurrent caller can set to cancel the in-flight run.
    /// The evaluator's fuel checkpoint polls it, so the run stops at the
    /// next evaluated node instead of at the next boundary (contract §9).
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel_flag.clone()
    }

    /// The flag a concurrent caller sets to pause the in-flight run
    /// (WP-06 slice 3, ADR-032). The capture happens at the outermost
    /// loop's next dispatch checkpoint in the execution phase; nested
    /// native calls delay it exactly as they delay cancel.
    pub fn pause_flag(&self) -> Arc<AtomicBool> {
        self.pause_flag.clone()
    }

    /// Request a pause of the in-flight run (ADR-032). Frozen extents,
    /// no cleanups; the parked run resumes with `resume`.
    pub fn pause(&self) {
        self.pause_flag.store(true, Ordering::SeqCst);
    }

    /// Clone of the in-flight run tracker (contract §3/§9). A launcher
    /// reads it to match a `cancel(session_id, run_id)` against the run
    /// actually executing; only plain `RunId` data crosses threads.
    pub fn in_flight_tracker(&self) -> Arc<Mutex<Option<RunId>>> {
        self.in_flight.clone()
    }

    /// Mark `run_id` as in flight for the duration of its run. The guard
    /// clears the marker when the run returns, so an already-delivered
    /// `RunId` never matches a later `cancel` (contract §3).
    fn mark_in_flight(&self, run_id: RunId) -> InFlightGuard<'_> {
        *self.in_flight.lock() = Some(run_id);
        InFlightGuard(&self.in_flight)
    }

    /// An error envelope for this session: every boundary rejection
    /// carries the session's capability set (ADR-084 decision 6), so a
    /// host introspecting a refused run sees the same authority it
    /// would see on a successful one.
    fn err_result(&self, run_id: RunId, error: EvalError) -> RunResult {
        RunResult::err(run_id, self.capabilities.clone(), error)
    }

    /// The per-run execution face shared by `eval` and `call_export`:
    /// the session substrate fork (mounts included), the output-capture
    /// budget wrapper, the capability gate, and the budgets armed on the
    /// run context. The wall clock starts in the caller after this
    /// returns, so bootstrap never eats a launcher's deadline.
    fn run_context(&self) -> Result<(crate::context::EvalContext, BudgetedIoHost), EvalError> {
        let inner: Arc<dyn IoHost> = self.run_io()?;
        let budgeted = BudgetedIoHost::new(inner, self.defaults.max_output_bytes);
        let probe = budgeted.clone();
        let gated = CapabilityEnforcingIoHost::new(Arc::new(budgeted), self.capabilities.clone());
        let io: Arc<dyn IoHost> = Arc::new(gated);
        let mut ctx =
            crate::bootstrap::language_context_with_io(crate::bootstrap::ModuleRoots::empty(), io)?;
        // ADR-084 decision 6: the run context carries the session's
        // fixed set, so bindings and the envelope agree on authority.
        ctx.set_capabilities(self.capabilities.clone());
        if let Some(fuel) = self.defaults.fuel {
            ctx.set_step_ceiling(fuel);
        }
        ctx.set_depth_ceiling(self.defaults.depth_ceiling());
        // A cancel request that arrives after the run starts is honoured
        // at the next fuel checkpoint; the run boundary turns that abort
        // into the typed `Cancelled` result.
        ctx.observation.set_cancel_token(self.cancel_token());
        Ok((ctx, probe))
    }

    /// The shared run boundary: outcome priority (cancel, then deadline,
    /// then the program), output drain, truncation event, pause parking,
    /// and the typed envelope. Every budgeted run returns through here.
    fn finish_run(
        &self,
        run_id: RunId,
        ctx: crate::context::EvalContext,
        probe: BudgetedIoHost,
        start: Instant,
        result: Result<Value, EvalError>,
    ) -> RunResult {
        let fuel_spent = ctx.steps_spent();
        let elapsed = start.elapsed();
        // Outcome priority: a cancel that landed mid-run wins, then the
        // wall-clock budget, then the program's own result. Unlike the
        // pre-run boundary, this abort is funnelled through the envelope
        // below so already-captured output and `OutputTruncated` events
        // survive a mid-run `Cancelled`/`TimedOut` (contract §7/§8/§9).
        let result = if self.cancel_flag.swap(false, Ordering::SeqCst) {
            Err(EvalError::cancelled(fuel_spent))
        } else if matches!(self.defaults.max_duration, Some(limit) if elapsed > limit) {
            Err(EvalError::timed_out(elapsed, fuel_spent))
        } else {
            result
        };
        let output = probe.into_output_lines();
        let mut events = Vec::new();
        if probe.truncated() {
            events.push(ObserverEvent {
                kind: "OutputTruncated".into(),
                span: None,
            });
        }
        match result {
            Ok(value) => RunResult {
                value: Some(value),
                error: None,
                output,
                events,
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.capabilities.clone(),
            },
            Err(EvalError::Paused { state, .. }) => {
                // Park the run: context, snapshot, and output probe stay
                // on the session until resume, expiry, or drop. A pause
                // racing a cancel was already folded into the priority
                // ladder above, so reaching here means the pause won.
                let info = self.park_pause(run_id, *state, ctx, probe);
                RunResult {
                    value: None,
                    error: None,
                    output,
                    events,
                    fuel_spent,
                    run_id,
                    paused: Some(info),
                    capabilities: self.capabilities.clone(),
                }
            }
            Err(error) => RunResult {
                value: None,
                error: Some(error),
                output,
                events,
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.capabilities.clone(),
            },
        }
    }

    /// Compile source without executing it (contract §5).
    pub fn compile(&self, name: &str, source: &str) -> CompileResult {
        let run_id = RunId::new();
        let _in_flight = self.mark_in_flight(run_id);
        let ctx = match crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty()) {
            Ok(c) => c,
            Err(e) => return CompileResult::err(run_id, vec![diag_from(e, None)]),
        };
        match crate::bytecode::compile_source(&ctx, name, source) {
            Ok(value) => CompileResult {
                module: Some(value),
                // The compiler emits no export/dependency tables yet;
                // module metadata wiring lands with the module registry.
                exports: Vec::new(),
                dependencies: Vec::new(),
                warnings: Vec::new(),
                errors: Vec::new(),
                run_id,
            },
            Err(e) => CompileResult::err(run_id, vec![diag_from(e, None)]),
        }
    }

    /// Evaluate source in a fresh `language_context`, returning the last
    /// value (contract §6). `print`/`println` are captured into
    /// `RunResult::output` and capped at `max_output_bytes` (contract
    /// §7); exceeding the cap surfaces an `OutputTruncated` event, never
    /// a run failure. The fuel ceiling is armed on the run's context,
    /// and a `max_duration` is armed as a mid-run deadline on the same
    /// fuel checkpoint — a non-terminating program is interrupted while
    /// it runs instead of after `eval_source` returns, and the run
    /// boundary converts the abort into the typed `TimedOut` error
    /// (contract §8). A concurrent `cancel` is polled at the same
    /// checkpoint and surfaces as typed `Cancelled` (contract §9). Both
    /// clocks ignore context bootstrap. A native call that never
    /// re-enters the evaluator cannot be preempted; process-group
    /// isolation for those is a later slice.
    pub fn eval(&self, name: &str, source: &str) -> RunResult {
        let run_id = RunId::new();
        let _in_flight = self.mark_in_flight(run_id);
        // Consume a pending cancel at the boundary: a run that has not
        // started is cancelled cleanly (contract §9, matrix row 1).
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return self.err_result(run_id, EvalError::cancelled(0));
        }
        let (mut ctx, probe) = match self.run_context() {
            Ok(run) => run,
            Err(e) => return self.err_result(run_id, e),
        };
        // Pause support (WP-06 slice 3, ADR-032): a fresh request per run
        // reading the session's shared flag; a stale request from an
        // earlier run is consumed here. `call_export` deliberately does
        // not arm pause: a parked run resumes only the module
        // initializer, not the export call the host asked for.
        self.pause_flag.store(false, Ordering::SeqCst);
        ctx.observation
            .set_pause_request(Arc::new(crate::observer::PauseRequest::new(Arc::clone(
                &self.pause_flag,
            ))));
        // The wall-clock clock starts at the run, not at setup: the
        // context bootstrap above runs trusted builtin code only, and a
        // budget that is eaten by setup would flake on slow machines.
        let start = Instant::now();
        if let Some(limit) = self.defaults.max_duration {
            // Arm the deadline on the fuel checkpoint right after the
            // clock starts, so `deadline.0 >= start`: when the
            // checkpoint refuses work the boundary check below is
            // guaranteed fired too.
            ctx.observation.set_deadline(limit);
        }

        // ADR-065 decision 2 / ADR-079 §9.4: publish the session's
        // continuation-barrier exception for the duration of the run.
        // The bit is a SESSION capability: the host promised that both
        // ends keep compatible stack representations. It lifts the
        // gate-2 barrier refusal only — gate 3 (run-token ownership)
        // stays independent.
        let _escape = barrier_escape(&self.capabilities);
        let result = crate::bytecode::run_source(&ctx, name, source);
        self.finish_run(run_id, ctx, probe, start, result)
    }

    /// Run a serialized portable `.zioc` artifact in a fresh run context
    /// and call one declared module export with typed arguments.
    ///
    /// The caller supplies the artifact explicitly — wire JSON bytes or
    /// text — and the harness never reaches for a file. The artifact's
    /// entry executes through the production
    /// [`crate::bytecode::execute_module`], registering whatever module
    /// it declares; the export then resolves through that module table
    /// under the module's own declared export list. The call itself is
    /// the ordinary [`crate::bytecode::call_value`] VM bridge. Grants,
    /// fuel, depth, deadline, output capture and cancellation are the
    /// same run path `eval` uses, and every call starts from a fresh
    /// context.
    pub fn call_export(
        &self,
        artifact: impl AsRef<[u8]>,
        module: &str,
        export: &str,
        args: Vec<Value>,
    ) -> RunResult {
        let run_id = RunId::new();
        let _in_flight = self.mark_in_flight(run_id);
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return self.err_result(run_id, EvalError::cancelled(0));
        }
        let raw = artifact.as_ref();
        if !crate::vm::wire_zbw2::is_zbw2(raw)
            && !crate::vm::wire_bin::is_zbw1(raw)
            && std::str::from_utf8(raw).is_err()
        {
            return self.err_result(
                run_id,
                EvalError::custom("artifact is neither ZBW1 binary nor UTF-8 .zioc text"),
            );
        }
        let artifact = match crate::bytecode::deserialize_module_bytes(raw) {
            Ok(value) => value,
            Err(e) => return self.err_result(run_id, e),
        };
        let (ctx, probe) = match self.run_context() {
            Ok(run) => run,
            Err(e) => return self.err_result(run_id, e),
        };
        // A fresh context already carries the bootstrap `zio/core`
        // module. Capture its env before initialization so the lookup
        // below can refuse to present a prelude binding as an artifact
        // export of an artifact that declared no module at all.
        let wanted = crate::module::module_path_segments(module);
        let preexisting = ctx.modules.borrow().find(&wanted).map(|m| m.env.clone());
        let start = Instant::now();
        if let Some(limit) = self.defaults.max_duration {
            ctx.observation.set_deadline(limit);
        }
        let _escape = barrier_escape(&self.capabilities);
        let result = (|| {
            crate::bytecode::execute_module(&ctx, &artifact)?;
            let function = declared_export(&ctx, &wanted, export, preexisting)?;
            let _domain = crate::barrier::enter(crate::barrier::Boundary::HostCallback);
            crate::bytecode::call_value(function, args, &ctx)
        })();
        self.finish_run(run_id, ctx, probe, start, result)
    }

    /// Park a paused run (WP-06 slice 3, ADR-032): mint the token from
    /// the pausing run's id and the session's monotonic version, arm the
    /// expiry, and keep the context alive for the resume.
    fn park_pause(
        &self,
        run_id: RunId,
        state: crate::vm::engine::PausedRunState,
        ctx: crate::context::EvalContext,
        probe: BudgetedIoHost,
    ) -> PauseInfo {
        let version = self.pause_version.get() + 1;
        self.pause_version.set(version);
        let expires_at = self.defaults.pause_ttl.map(|ttl| Instant::now() + ttl);
        let info = PauseInfo {
            token: format!("{}/v{version}", run_id.0),
            run_id,
            version,
            ttl_ms: expires_at.map(|at| at.duration_since(Instant::now()).as_millis() as u64),
        };
        *self.paused.borrow_mut() = Some(ParkedPause {
            run_id,
            version,
            expires_at,
            ctx,
            state,
            probe,
        });
        info
    }

    /// Resume a parked paused run (WP-06 slice 3, ADR-032). Single use:
    /// the state is consumed before execution; a re-park during the
    /// resumed run mints a fresh token with a new version. Rejections are
    /// typed: no parked run, unknown token, expired token, poisoned
    /// session. Fuel and depth continue on the parked context (no budget
    /// is refunded by a pause); the deadline window and the cancel token
    /// re-arm for the resumed run.
    pub fn resume(&self, token: &str) -> RunResult {
        let run_id = RunId::new();
        if self.poisoned {
            return self.err_result(
                run_id,
                EvalError::custom("session is poisoned; cannot resume"),
            );
        }
        let parked = match self.paused.borrow_mut().take() {
            Some(p) => p,
            None => {
                return self.err_result(
                    run_id,
                    EvalError::custom("no paused run to resume on this session"),
                );
            }
        };
        let expected = format!("{}/v{}", parked.run_id.0, parked.version);
        if token != expected {
            // A wrong token does not consume the parked run: it stays
            // resumable by its real token.
            *self.paused.borrow_mut() = Some(parked);
            return self.err_result(
                run_id,
                EvalError::custom(format!("unknown pause token: {token}")),
            );
        }
        if let Some(at) = parked.expires_at {
            if Instant::now() > at {
                // Expired: the state is consumed and dropped here, so the
                // heap subgraph goes with it.
                return self.err_result(
                    run_id,
                    EvalError::custom(format!("pause token expired: {token}")),
                );
            }
        }
        let _in_flight = self.mark_in_flight(run_id);
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return self.err_result(run_id, EvalError::cancelled(0));
        }
        let ParkedPause {
            ctx, state, probe, ..
        } = parked;
        let mut ctx = ctx;
        ctx.set_capabilities(self.capabilities.clone());
        ctx.observation.set_cancel_token(self.cancel_token());
        if let Some(limit) = self.defaults.max_duration {
            ctx.observation.set_deadline(limit);
        }
        self.pause_flag.store(false, Ordering::SeqCst);
        ctx.observation
            .set_pause_request(Arc::new(crate::observer::PauseRequest::new(Arc::clone(
                &self.pause_flag,
            ))));
        let start = Instant::now();
        // ADR-079 §9.4: the session's barrier exception covers the
        // resumed run too.
        let _escape = barrier_escape(&self.capabilities);
        let result = crate::bytecode::resume_source(&ctx, state);
        let fuel_spent = ctx.steps_spent();
        let elapsed = start.elapsed();
        let result = if self.cancel_flag.swap(false, Ordering::SeqCst) {
            Err(EvalError::cancelled(fuel_spent))
        } else if matches!(self.defaults.max_duration, Some(limit) if elapsed > limit) {
            Err(EvalError::timed_out(elapsed, fuel_spent))
        } else {
            result
        };
        let output = probe.into_output_lines();
        let mut events = Vec::new();
        if probe.truncated() {
            events.push(ObserverEvent {
                kind: "OutputTruncated".into(),
                span: None,
            });
        }
        match result {
            Ok(value) => RunResult {
                value: Some(value),
                error: None,
                output,
                events,
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.capabilities.clone(),
            },
            Err(EvalError::Paused { state, .. }) => {
                let info = self.park_pause(run_id, *state, ctx, probe);
                RunResult {
                    value: None,
                    error: None,
                    output,
                    events,
                    fuel_spent,
                    run_id,
                    paused: Some(info),
                    capabilities: self.capabilities.clone(),
                }
            }
            Err(error) => RunResult {
                value: None,
                error: Some(error),
                output,
                events,
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.capabilities.clone(),
            },
        }
    }

    /// Run a still image (contract §14): a `.zioge` container opens
    /// through the zioge chain, a legacy `zio-image` v1 text is refused
    /// with the conversion pointer (ADR-045 决定 7 — the old name keeps
    /// only history and the conversion boundary). The image restores
    /// into a fresh context whose only authority is the session's
    /// granted capabilities, binds each root by name, and evals the
    /// first root as the entry point.
    #[cfg(not(feature = "json"))]
    pub fn run_image(&self, _image_path: &Path) -> RunResult {
        let run_id = RunId::new();
        let _in_flight = self.mark_in_flight(run_id);
        self.err_result(
            run_id,
            EvalError::custom("run_image requires zio-core 'json' and 'archive' features"),
        )
    }

    #[cfg(feature = "json")]
    pub fn run_image(&self, image_path: &Path) -> RunResult {
        let run_id = RunId::new();
        let _in_flight = self.mark_in_flight(run_id);
        // Consume cancellation before file I/O, matching the eval boundary.
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return self.err_result(run_id, EvalError::cancelled(0));
        }
        let bytes = match std::fs::read(image_path) {
            Ok(b) => b,
            Err(e) => {
                return self.err_result(
                    run_id,
                    EvalError::io_failure(format!("cannot read {}: {e}", image_path.display())),
                );
            }
        };
        let image = if bytes.starts_with(b"PK\x03\x04") {
            match crate::image::runtime_zioge::open_zioge_graph(
                bytes,
                &crate::image::ImageLimits::default(),
                "image run",
            ) {
                Ok(graph) => graph,
                Err(e) => return self.err_result(run_id, EvalError::load_error(e.to_string())),
            }
        } else {
            return self.err_result(
                run_id,
                EvalError::invalid_form(
                    "legacy zio-image images are no longer run; convert once with \
                     `zio image convert OLD -o NEW.zioge` and run the zioge container",
                ),
            );
        };

        // Restore does not inherit authority: the fresh context gets the
        // session's grants and nothing else (contract §4/§14). The file
        // substrate is still the session's — an image run and an eval
        // run of one session see the same virtual files, through the
        // same mounts when the session carries any.
        let inner: Arc<dyn IoHost> = match self.run_io() {
            Ok(io) => io,
            Err(e) => return self.err_result(run_id, e),
        };
        let gated = CapabilityEnforcingIoHost::new(inner, self.capabilities.clone());
        let io: Arc<dyn IoHost> = Arc::new(gated);
        let mut ctx = match crate::bootstrap::language_context_with_io(
            crate::bootstrap::ModuleRoots::empty(),
            io,
        ) {
            Ok(c) => c,
            Err(e) => return self.err_result(run_id, e),
        };
        // ADR-084 decision 6: the run context carries the session's
        // fixed set, so bindings and the envelope agree on authority.
        ctx.set_capabilities(self.capabilities.clone());
        if let Some(fuel) = self.defaults.fuel {
            ctx.set_step_ceiling(fuel);
        }
        ctx.set_depth_ceiling(self.defaults.depth_ceiling());
        ctx.observation.set_cancel_token(self.cancel_token());

        let roots = match crate::image::restore::restore_image(
            &ctx,
            &image,
            &crate::image::ImageLimits::default(),
        ) {
            Ok(r) => r,
            Err(e) => return self.err_result(run_id, EvalError::load_error(e.to_string())),
        };

        // Bind each root by name; eval the first root as the entry
        // (root-names contract, same as the CLI image runner).
        for (i, value) in roots.iter().enumerate() {
            let name = image
                .root_names
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("root-{i}"));
            ctx.env.set(name, value.clone());
        }
        let entry = image
            .root_names
            .first()
            .cloned()
            .unwrap_or_else(|| "root-0".into());
        // ADR-079 §9.4: the session's barrier exception covers the
        // image run too.
        let _escape = barrier_escape(&self.capabilities);
        let result =
            crate::bytecode::run_source(&ctx, image_path.to_string_lossy().as_ref(), &entry);
        let fuel_spent = ctx.steps_spent();
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return self.err_result(run_id, EvalError::cancelled(fuel_spent));
        }
        match result {
            Ok(value) => RunResult {
                value: Some(value),
                error: None,
                output: Vec::new(),
                events: Vec::new(),
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.capabilities.clone(),
            },
            Err(error) => RunResult {
                value: None,
                error: Some(error),
                output: Vec::new(),
                events: Vec::new(),
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.capabilities.clone(),
            },
        }
    }

    /// Cancel a pending run. Consumed by the next `eval` boundary.
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    /// Close the session, releasing resources.
    pub fn close(self) {
        // Slice 1 holds no resources beyond self-drop.
        drop(self);
    }
}

/// A persistent host session over `.zioc` artifacts (ADR-094 §1 Rust
/// face; the C ABI stays a proposal, so nothing here is exported to C).
///
/// Unlike [`Session`], which runs every operation in a fresh context,
/// this session keeps ONE context alive: a loaded module's state — its
/// env, its cells, its `defvar` bindings — survives across calls, and
/// each call runs under its own fuel/deadline/cancel budget on the
/// production VM. It is thread-affine (`!Send`), like the context it
/// holds.
///
/// Grants are the launcher's: the harness never adds a bit. The default
/// session is [`CapabilitySet::empty`], so every gated I/O call is denied
/// until the launcher grants it.
pub struct ModuleSession {
    pub id: SessionId,
    capabilities: CapabilitySet,
    defaults: SessionDefaults,
    cancel_flag: Arc<AtomicBool>,
    /// The retained context, dropped by [`ModuleSession::close`].
    live: RefCell<Option<Retained>>,
    /// Set while an operation runs: a host callback that re-enters the
    /// session is refused instead of resetting the in-flight budget.
    busy: Cell<bool>,
}

struct Retained {
    ctx: crate::context::EvalContext,
    probe: BudgetedIoHost,
    /// Modules this session committed, in load order. A call resolves
    /// only these — never the bootstrap prelude or a rolled-back load.
    loaded: Vec<Vec<String>>,
}

/// The committed result of [`ModuleSession::load`].
#[derive(Debug)]
pub struct LoadResult {
    /// The committed module's dotted name; `None` when the load failed.
    pub module: Option<String>,
    /// The committed module's declared export names.
    pub exports: Vec<String>,
    pub error: Option<EvalError>,
    pub output: Vec<String>,
    pub events: Vec<ObserverEvent>,
    pub fuel_spent: u64,
    pub run_id: RunId,
    pub capabilities: CapabilitySet,
}

impl LoadResult {
    fn err(run_id: RunId, capabilities: CapabilitySet, error: EvalError) -> Self {
        LoadResult {
            module: None,
            exports: Vec::new(),
            error: Some(error),
            output: Vec::new(),
            events: Vec::new(),
            fuel_spent: 0,
            run_id,
            capabilities,
        }
    }
}

/// Clears the reentrancy marker when an operation returns.
struct BusyGuard<'a>(&'a Cell<bool>);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

fn closed_error(op: &str) -> EvalError {
    EvalError::custom(format!(
        "module-session-closed: {op} has no retained context; the session was closed"
    ))
}

impl ModuleSession {
    /// Build a session over a fresh language context. `capabilities` is
    /// exactly what the launcher grants — pass [`CapabilitySet::empty`]
    /// for the default zero-grant session. `defaults` sets the
    /// per-operation budgets (`fuel`, `depth`, `max_duration`) and the
    /// output cap; the same allowance applies to every operation.
    pub fn new(capabilities: CapabilitySet, defaults: SessionDefaults) -> Result<Self, EvalError> {
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let budgeted =
            BudgetedIoHost::new(Arc::new(BufferIoHost::new()), defaults.max_output_bytes);
        let probe = budgeted.clone();
        let gated = CapabilityEnforcingIoHost::new(Arc::new(budgeted), capabilities.clone());
        let io: Arc<dyn IoHost> = Arc::new(gated);
        let mut ctx =
            crate::bootstrap::language_context_with_io(crate::bootstrap::ModuleRoots::empty(), io)?;
        ctx.set_capabilities(capabilities.clone());
        ctx.observation.set_cancel_token(cancel_flag.clone());
        Ok(ModuleSession {
            id: SessionId::new(),
            capabilities,
            defaults,
            cancel_flag,
            live: RefCell::new(Some(Retained {
                ctx,
                probe,
                loaded: Vec::new(),
            })),
            busy: Cell::new(false),
        })
    }

    /// Load one `.zioc` artifact: run its module entry in the retained
    /// context and commit the declared module. On failure the module
    /// registry is restored, so a previously loaded module stays callable.
    pub fn load(&self, artifact: impl AsRef<[u8]>, module: &str) -> LoadResult {
        let run_id = RunId::new();
        let _op = match self.enter("load") {
            Ok(guard) => guard,
            Err(e) => return LoadResult::err(run_id, self.capabilities.clone(), e),
        };
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return LoadResult::err(run_id, self.capabilities.clone(), EvalError::cancelled(0));
        }
        let raw = artifact.as_ref();
        if !crate::vm::wire_zbw2::is_zbw2(raw)
            && !crate::vm::wire_bin::is_zbw1(raw)
            && std::str::from_utf8(raw).is_err()
        {
            return LoadResult::err(
                run_id,
                self.capabilities.clone(),
                EvalError::custom("artifact is neither ZBW1 binary nor UTF-8 .zioc text"),
            );
        }
        let artifact = match crate::bytecode::deserialize_module_bytes(raw) {
            Ok(artifact) => artifact,
            Err(e) => return LoadResult::err(run_id, self.capabilities.clone(), e),
        };
        let mut guard = self.live.borrow_mut();
        let Some(live) = guard.as_mut() else {
            return LoadResult::err(run_id, self.capabilities.clone(), closed_error("load"));
        };
        let wanted = crate::module::module_path_segments(module);
        let preexisting = live
            .ctx
            .modules
            .borrow()
            .find(&wanted)
            .map(|m| m.env.clone());
        // The rollback snapshot: a load that fails after its module form
        // ran must not leave that registration behind.
        let (modules_before, identities_before) = {
            let table = live.ctx.modules.borrow();
            (table.modules.clone(), table.identities.clone())
        };
        self.arm(&mut live.ctx);
        live.probe.reset_capture();
        let started = Instant::now();
        let _escape = barrier_escape(&self.capabilities);
        let result = (|| {
            crate::bytecode::execute_module(&live.ctx, &artifact)?;
            let table = live.ctx.modules.borrow();
            let record = table.find(&wanted).ok_or_else(|| {
                EvalError::custom(format!("artifact declares no module {}", wanted.join(".")))
            })?;
            if preexisting
                .as_ref()
                .is_some_and(|env| crate::gc::ptr_eq(env, &record.env))
            {
                return Err(EvalError::custom(format!(
                    "artifact declares no module {}",
                    record.display_name()
                )));
            }
            Ok(record.exports.clone())
        })();
        let (result, output, events, fuel_spent) = self.finish(live, started, result);
        if result.is_err() {
            let mut table = live.ctx.modules.borrow_mut();
            table.modules = modules_before;
            table.identities = identities_before;
        }
        match result {
            Ok(exports) => {
                live.loaded.push(wanted.clone());
                LoadResult {
                    module: Some(wanted.join(".")),
                    exports,
                    error: None,
                    output,
                    events,
                    fuel_spent,
                    run_id,
                    capabilities: self.capabilities.clone(),
                }
            }
            Err(error) => LoadResult {
                module: None,
                exports: Vec::new(),
                error: Some(error),
                output,
                events,
                fuel_spent,
                run_id,
                capabilities: self.capabilities.clone(),
            },
        }
    }

    /// Call a declared export of a module this session loaded. The
    /// function value resolves from the retained module table and is
    /// invoked through the production [`crate::bytecode::call_value`] VM
    /// bridge, under this operation's own fuel/deadline/cancel budget.
    pub fn call(&self, module: &str, export: &str, args: Vec<Value>) -> RunResult {
        let run_id = RunId::new();
        let _op = match self.enter("call") {
            Ok(guard) => guard,
            Err(e) => return self.err_result(run_id, e),
        };
        if self.cancel_flag.swap(false, Ordering::SeqCst) {
            return self.err_result(run_id, EvalError::cancelled(0));
        }
        let mut guard = self.live.borrow_mut();
        let Some(live) = guard.as_mut() else {
            return self.err_result(run_id, closed_error("call"));
        };
        let wanted = crate::module::module_path_segments(module);
        if !live.loaded.contains(&wanted) {
            return self.err_result(
                run_id,
                EvalError::custom(format!(
                    "module-session-unloaded: {module} is not loaded in this session"
                )),
            );
        }
        self.arm(&mut live.ctx);
        live.probe.reset_capture();
        let started = Instant::now();
        let _escape = barrier_escape(&self.capabilities);
        let result = (|| {
            let function = declared_export(&live.ctx, &wanted, export, None)?;
            let _domain = crate::barrier::enter(crate::barrier::Boundary::HostCallback);
            crate::bytecode::call_value(function, args, &live.ctx)
        })();
        let (result, output, events, fuel_spent) = self.finish(live, started, result);
        match result {
            Ok(value) => RunResult {
                value: Some(value),
                error: None,
                output,
                events,
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.capabilities.clone(),
            },
            Err(error) => RunResult {
                value: None,
                error: Some(error),
                output,
                events,
                fuel_spent,
                run_id,
                paused: None,
                capabilities: self.capabilities.clone(),
            },
        }
    }

    /// The launcher's grants, exactly as configured.
    pub fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }

    /// Cancel the current or next operation. Consumed at the next
    /// operation boundary, as [`Session::cancel`] is.
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    /// The shared cancel token, for a launcher that cancels from another
    /// thread while this session runs.
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel_flag.clone()
    }

    /// Modules this session committed, in load order.
    pub fn loaded_modules(&self) -> Vec<String> {
        match self.live.try_borrow() {
            Ok(live) => live
                .as_ref()
                .map(|retained| retained.loaded.iter().map(|name| name.join(".")).collect())
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// Close the session: drop the retained context — the module table,
    /// every loaded module's env and the cells they root. A value already
    /// handed to the host stays valid, because its `Gc` handle keeps its
    /// own heap alive after the context that created it is gone. Returns
    /// `false` when an operation is still running on this thread; close
    /// again after it returns.
    pub fn close(&self) -> bool {
        match self.live.try_borrow_mut() {
            Ok(mut live) => {
                live.take();
                true
            }
            Err(_) => false,
        }
    }

    /// Whether the retained context has been dropped.
    pub fn is_closed(&self) -> bool {
        self.live
            .try_borrow()
            .map(|live| live.is_none())
            .unwrap_or(false)
    }

    /// Mark an operation in flight. A host callback that re-enters the
    /// session while an operation runs is refused here, before any
    /// borrow: its budget is never reset by the re-entry.
    fn enter(&self, op: &str) -> Result<BusyGuard<'_>, EvalError> {
        if self.busy.get() {
            return Err(EvalError::custom(format!(
                "module-session-busy: {op} cannot re-enter the session while an operation runs"
            )));
        }
        self.busy.set(true);
        Ok(BusyGuard(&self.busy))
    }

    /// An error envelope for this session: every boundary rejection
    /// carries the session's capability set, as `Session` does.
    fn err_result(&self, run_id: RunId, error: EvalError) -> RunResult {
        RunResult::err(run_id, self.capabilities.clone(), error)
    }

    /// Re-arm every operation's budget from the same allowance. A
    /// retained context keeps its counters, so this is what keeps a run
    /// that exhausted its fuel from making the next run cheaper: fuel and
    /// depth restart at zero under the same ceiling, the wall clock
    /// restarts, and a cancel is consumed per operation.
    fn arm(&self, ctx: &mut crate::context::EvalContext) {
        ctx.set_step_ceiling(self.defaults.fuel.unwrap_or(0));
        ctx.set_depth_ceiling(self.defaults.depth_ceiling());
        if let Some(limit) = self.defaults.max_duration {
            ctx.observation.set_deadline(limit);
        }
    }

    /// Close out one operation: the cancel token and the wall clock win
    /// over the operation's own result, and the output capture is drained
    /// for this operation alone.
    fn finish<T>(
        &self,
        live: &Retained,
        start: Instant,
        result: Result<T, EvalError>,
    ) -> (Result<T, EvalError>, Vec<String>, Vec<ObserverEvent>, u64) {
        let fuel_spent = live.ctx.steps_spent();
        let elapsed = start.elapsed();
        let result = if self.cancel_flag.swap(false, Ordering::SeqCst) {
            Err(EvalError::cancelled(fuel_spent))
        } else if matches!(self.defaults.max_duration, Some(limit) if elapsed > limit) {
            Err(EvalError::timed_out(elapsed, fuel_spent))
        } else {
            result
        };
        let output = live.probe.into_output_lines();
        let mut events = Vec::new();
        if live.probe.truncated() {
            events.push(ObserverEvent {
                kind: "OutputTruncated".into(),
                span: None,
            });
        }
        (result, output, events, fuel_spent)
    }
}

/// The module table lookup the harness call faces use: the named module
/// must be registered and list `export` in its declared export table. A
/// private binding the module owns, or a binding the context already
/// carried before initialization, is never reachable here.
fn declared_export(
    ctx: &crate::context::EvalContext,
    wanted: &[String],
    export: &str,
    preexisting: Option<crate::gc::Gc<crate::env::Env>>,
) -> Result<Value, EvalError> {
    let table = ctx.modules.borrow();
    let module = table.find(wanted).ok_or_else(|| {
        EvalError::custom(format!("artifact declares no module {}", wanted.join(".")))
    })?;
    if preexisting
        .as_ref()
        .is_some_and(|env| crate::gc::ptr_eq(env, &module.env))
    {
        return Err(EvalError::custom(format!(
            "artifact declares no module {}",
            module.display_name()
        )));
    }
    module.exported(export).ok_or_else(|| {
        EvalError::custom(format!(
            "module {} does not declare {export} as an export",
            module.display_name()
        ))
    })
}

impl RunId {
    /// Mint a fresh run id. Crate-visible so the experiment session
    /// (P6-b) issues run ids from the same counter — behavior unchanged,
    /// one id space per process.
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl CompileResult {
    fn err(run_id: RunId, errors: Vec<Diagnostic>) -> Self {
        CompileResult {
            module: None,
            exports: Vec::new(),
            dependencies: Vec::new(),
            warnings: Vec::new(),
            errors,
            run_id,
        }
    }
}

impl RunResult {
    fn err(run_id: RunId, capabilities: CapabilitySet, error: EvalError) -> Self {
        RunResult {
            value: None,
            error: Some(error),
            output: Vec::new(),
            events: Vec::new(),
            fuel_spent: 0,
            run_id,
            paused: None,
            capabilities,
        }
    }
}

/// Clears the session's in-flight marker when the run that set it
/// returns (contract §3: a `RunId` is invalid once its result is
/// delivered, so a later `cancel` for it must not match).
struct InFlightGuard<'a>(&'a Arc<Mutex<Option<RunId>>>);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        *self.0.lock() = None;
    }
}

/// IoHost that captures `print`/`println` output into an in-memory
/// buffer with an optional byte cap (contract §7). Truncation is reported
/// as the `OutputTruncated` event at the run boundary — not as a run
/// failure; other methods delegate to the substrate host. Holding the
/// buffer behind an `Arc` lets the caller drain it after this host has
/// been moved into the wrapper stack.
#[derive(Clone)]
pub struct BudgetedIoHost {
    inner: Arc<dyn IoHost>,
    cap: Option<usize>,
    capture: Arc<Mutex<Capture>>,
}

#[derive(Default)]
struct Capture {
    bytes: usize,
    truncated: bool,
    lines: Vec<String>,
    pending: String,
}

impl BudgetedIoHost {
    pub fn new(inner: Arc<dyn IoHost>, cap: Option<usize>) -> Self {
        BudgetedIoHost {
            inner,
            cap,
            capture: Arc::new(Mutex::new(Capture::default())),
        }
    }

    /// Drain the captured output lines into the result envelope. A final
    /// `print` without a newline is flushed as its own line.
    pub fn into_output_lines(&self) -> Vec<String> {
        let mut capture = self.capture.lock();
        let pending = std::mem::take(&mut capture.pending);
        if !pending.is_empty() {
            capture.lines.push(pending);
        }
        std::mem::take(&mut capture.lines)
    }

    /// The byte cap was reached: output after the truncation point was
    /// dropped. Distinct from a budget-exhaustion failure (contract §7).
    pub fn truncated(&self) -> bool {
        self.capture.lock().truncated
    }

    /// Clear the capture window so a persistent session can meter each
    /// operation's output independently.
    pub fn reset_capture(&self) {
        *self.capture.lock() = Capture::default();
    }

    /// Record one message, keeping at most the cap's worth of bytes.
    /// Truncation is at message granularity: the message that would
    /// cross the cap is dropped whole and the stream is marked
    /// truncated, so the retained bytes never exceed the cap and no
    /// mid-UTF-8 splitting is needed.
    fn record(&self, msg: &str) {
        let mut capture = self.capture.lock();
        if capture.truncated {
            return;
        }
        let Some(budget) = self.cap else {
            capture.bytes += msg.len();
            capture.pending.push_str(msg);
            return;
        };
        if capture.bytes + msg.len() > budget {
            capture.truncated = true;
            return;
        }
        capture.bytes += msg.len();
        capture.pending.push_str(msg);
    }
}

impl IoHost for BudgetedIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.record(msg);
        Ok(())
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.record(msg);
        let mut capture = self.capture.lock();
        let pending = std::mem::take(&mut capture.pending);
        capture.lines.push(pending);
        Ok(())
    }

    fn read_line(&self) -> Result<String, EvalError> {
        self.inner.read_line()
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        self.inner.current_dir()
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        self.inner.read_file(path)
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.inner.write_file(path, data)
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        self.inner.file_exists(path)
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        self.inner.canonicalize_path(path)
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        self.inner.is_directory(path)
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        self.inner.read_file_bytes(path)
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        self.inner.write_file_bytes(path, data)
    }

    fn read_resource(&self, name: &str) -> Result<Vec<u8>, EvalError> {
        self.inner.read_resource(name)
    }

    fn list_resources(&self) -> Result<Vec<String>, EvalError> {
        self.inner.list_resources()
    }
}

/// IoHost that gates file operations on the session's `CapabilitySet`
/// (contract §12). A call to a gated method without the bit returns a
/// typed `EvalError::CapabilityDenied` and never touches the inner host.
///
/// The substrate enforces what the `IoHost` surface can express. The
/// remaining bits (`Network`, `ProcessSpawn`, `JsEngine`) gate calls
/// that are not `IoHost` methods — loom/JS engines check the same bit at
/// their own registration boundary — so for those the gate is honored at
/// the type level: a capability the launcher did not grant is never
/// wired into the context these hosts feed.
pub struct CapabilityEnforcingIoHost {
    inner: Arc<dyn IoHost>,
    capabilities: CapabilitySet,
}

impl CapabilityEnforcingIoHost {
    pub fn new(inner: Arc<dyn IoHost>, capabilities: CapabilitySet) -> Self {
        CapabilityEnforcingIoHost {
            inner,
            capabilities,
        }
    }
}

impl IoHost for CapabilityEnforcingIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.inner.print(msg)
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.inner.println(msg)
    }

    fn read_line(&self) -> Result<String, EvalError> {
        self.inner.read_line()
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        self.inner.current_dir()
    }

    /// Gated by `Capability::FileRead` (contract §12).
    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        if !self.capabilities.contains(Capability::FileRead) {
            return Err(EvalError::capability_denied("FileRead"));
        }
        self.inner.read_file(path)
    }

    /// Gated by `Capability::FileWrite` (contract §12).
    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        if !self.capabilities.contains(Capability::FileWrite) {
            return Err(EvalError::capability_denied("FileWrite"));
        }
        self.inner.write_file(path, data)
    }

    /// Gated by `Capability::FileRead` (contract §12, same grant as the
    /// text read — the byte face is the same authority).
    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        if !self.capabilities.contains(Capability::FileRead) {
            return Err(EvalError::capability_denied("FileRead"));
        }
        self.inner.read_file_bytes(path)
    }

    /// Gated by `Capability::FileWrite`.
    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        if !self.capabilities.contains(Capability::FileWrite) {
            return Err(EvalError::capability_denied("FileWrite"));
        }
        self.inner.write_file_bytes(path, data)
    }

    // Mirror data access passes through ungated (ADR-046 镜像挂载):
    // reading the mounted archive is not a filesystem grant. The
    // substrate decides whether a mirror exists at all.

    /// Not gated: mirror data access, not a filesystem grant.
    fn read_resource(&self, name: &str) -> Result<Vec<u8>, EvalError> {
        self.inner.read_resource(name)
    }

    /// Not gated: mirror data access, not a filesystem grant.
    fn list_resources(&self) -> Result<Vec<String>, EvalError> {
        self.inner.list_resources()
    }

    // Lookup calls that carry no authority pass through: the substrate
    // host decides what it can answer (contract §12).
    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        self.inner.file_exists(path)
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        self.inner.canonicalize_path(path)
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        self.inner.is_directory(path)
    }

    // ── ADR-091 FS face gating ───────────────────────────────────────
    //
    // Same two bits, no new capabilities: reads (open-for-read, stat,
    // listing) take FileRead; anything that creates, replaces, removes
    // or moves takes FileWrite; a read-write open needs both.

    fn open_file(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        let (reads, writes) = mode.reads_writes();
        if reads && !self.capabilities.contains(Capability::FileRead) {
            return Err(EvalError::capability_denied("FileRead"));
        }
        if writes && !self.capabilities.contains(Capability::FileWrite) {
            return Err(EvalError::capability_denied("FileWrite"));
        }
        self.inner.open_file(path, mode)
    }

    fn stat_path(&self, path: &str) -> Result<EntryMeta, EvalError> {
        if !self.capabilities.contains(Capability::FileRead) {
            return Err(EvalError::capability_denied("FileRead"));
        }
        self.inner.stat_path(path)
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>, EvalError> {
        if !self.capabilities.contains(Capability::FileRead) {
            return Err(EvalError::capability_denied("FileRead"));
        }
        self.inner.list_dir(path)
    }

    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        if !self.capabilities.contains(Capability::FileWrite) {
            return Err(EvalError::capability_denied("FileWrite"));
        }
        self.inner.make_dir(path, recursive)
    }

    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        if !self.capabilities.contains(Capability::FileWrite) {
            return Err(EvalError::capability_denied("FileWrite"));
        }
        self.inner.remove_path(path, recursive)
    }

    fn rename_path(&self, from: &str, to: &str) -> Result<(), EvalError> {
        if !self.capabilities.contains(Capability::FileWrite) {
            return Err(EvalError::capability_denied("FileWrite"));
        }
        self.inner.rename_path(from, to)
    }

    fn write_file_bytes_atomic(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        if !self.capabilities.contains(Capability::FileWrite) {
            return Err(EvalError::capability_denied("FileWrite"));
        }
        self.inner.write_file_bytes_atomic(path, data)
    }
}

fn diag_from(error: EvalError, span: Option<Span>) -> Diagnostic {
    Diagnostic {
        message: error.to_string(),
        span,
    }
}
