//! Dynamic extent frames, continuations, effect handler selection, and per-run dynamic state.

use super::*;

/// One dynamic condition/restart/cleanup frame (condition contract §3–§5).
/// Lives on a chain shared by every `run_loop` invocation of this thread:
/// nested `call_value` loops inherit the full dynamic chain, so dynamic
/// extent survives calls into compiled functions and native HOF callbacks.
/// Frame pop = dynamic-extent end; there is no separate registry.
///
/// `owner` is the number of suspended call frames (`calls.len()`) when the
/// frame was pushed. Unwinding processes a frame only with the owner
/// activation's exact state (module, locals, operand stack): restart
/// targets jump in the owner's function, cleanup closures capture the
/// owner's bindings, and a callee error never interprets a caller's
/// restart PC or cleanup index in the callee's module.
#[derive(Debug, Clone)]
pub(crate) enum DynFrame {
    /// `(with-handlers ...)` — clauses in source order; dispatch matches
    /// from the end, so a duplicate name selects the last clause.
    WithHandlers {
        clauses: Vec<(String, Value, bool)>,
        owner: usize,
    },
    /// `(restart-case ...)` — name, fixed arity, clause target pc.
    RestartCase {
        clauses: Vec<(String, usize, usize)>,
        stack_len: usize,
        owner: usize,
        env: Gc<Env>,
        error_depth: usize,
    },
    /// Legacy try/catch table (`handler` install, ADR-087 决定 2): the SAME
    /// dynamic chain every other boundary walks — the parallel per-activation
    /// handler stack and its `dyn_boundary` interleaving are gone. `owner`
    /// is the installing call depth; `stack_len`/`env`/`error_depth` are the
    /// owner activation's install-time coordinates the catch transfer rolls
    /// back to; `classes` are the popped class selector values the k-th
    /// `CatchSelector::Class` entry matches against. Dispatch matches in
    /// written order; an unmatched error pops the table like any other
    /// boundary.
    Catch {
        table: Vec<(CatchSelector, usize, Option<String>)>,
        classes: Vec<Value>,
        stack_len: usize,
        env: Gc<Env>,
        error_depth: usize,
        owner: usize,
    },
    /// ONE dynamic extent (ADR-063, ADR-088 §5.1): the single lifecycle
    /// every cleanup-bearing dynamic frame shares — opened by
    /// `unwind-protect`, legacy `dynamic-wind`, or `%with-extent`; walked
    /// by error unwinding, continuation re-entry, and `discard` through
    /// the SAME one-variant match; closed by the pairing `End*`
    /// instruction. `id` identifies this activation (escape unwinding
    /// compares it against captured chains); `owner` is the capturing
    /// call depth. WHAT a discharge runs is the payload; WHEN it may run
    /// (once per activation, marked before any hook enters) is the
    /// lifecycle's discharge discipline, shared by both payloads.
    Extent {
        id: u64,
        owner: usize,
        payload: ExtentPayload,
    },
    /// `(handle body clause...)` — effect handler scope (ADR-043 S1).
    /// Clauses map op symbol → clause closure (the closure receives the
    /// pattern arguments plus the resume continuation). `owner` is the
    /// capturing call depth: the delimited continuation captured at
    /// `Perform` ends at this boundary. The exit continuation captures
    /// the state restored when the handler returns.
    EffectHandler {
        /// op → clause closure, plus the ADR-088 §1 `&once` flag: a
        /// once clause's slice continuation carries a shared consumption
        /// gate (first successful resume wins, later ones refuse).
        clauses: Vec<(Value, Value, bool)>,
        /// False while this handler's own clause is running. A clause is
        /// dynamically outside the handler it handles, while its saved
        /// continuation retains the active handler snapshot.
        active: bool,
        /// Optional normal-completion transform from a labeled `:return`.
        return_clause: Option<Value>,
        /// Optional `&else` fallback clause closure (ADR-088 §1):
        /// dispatch consults it only when no exact op clause in THIS
        /// handler matches, before looking at outer handlers — so an
        /// inner `&else` outranks any outer exact hit.
        else_clause: Option<Value>,
        /// ADR-088 §1 `&shallow`: a one-shot interceptor. After any hit
        /// (op clause or &else) this prompt's dispatch eligibility is
        /// unloaded — clauses and &else cleared — and `&result` is
        /// skipped for every later completion (`shallow_hit`), both
        /// live and in the slice's dyn snapshot (不随恢复续体残留).
        shallow: bool,
        shallow_hit: bool,
        /// ADR-088 §4.1 relative-Prompt slice: whether this frame was
        /// grafted onto the resume call point's evidence root by a
        /// slice re-entry (the boundary re-mount). `false` for a frame
        /// that was never re-entered.
        grafted: bool,
        /// ADR-091 §3.1: this prompt is the root IO consult's install —
        /// opened by the `(handler …)` installer the consult invoked, whose
        /// body is the synthetic re-perform thunk (no body frame ever
        /// exists at `body_depth`). Set ONLY when the trusted internal
        /// request carries `root_consult` (the unique synthetic thunk);
        /// ordinary `PerformRequest`s never touch it. It rides every
        /// clone (live frame, slice snapshot, boundary re-mount) and
        /// licenses: no handle exit (the decline is a fall-through, the
        /// resume is the slice), and the no-clause re-offer refusal.
        is_root_io_consult: bool,
        /// Whether the `&result` adapter is armed for the completion
        /// that is running. `RunEffectHandlerReturn` disarms it for the
        /// adapter call and `EndEffectHandlerReturn` re-arms it, so the
        /// adapter runs exactly once per completion.
        result_armed: bool,
        /// ADR-088 §1.1 Prompt activation identity: unique per install,
        /// stable across snapshots and re-entries. A relative slice's
        /// resume uses it to find THIS Prompt's boundary inside the
        /// resume call point's live evidence root.
        activation: u64,
        /// ADR-088 §1.1: the STATE identity of this frame's state view —
        /// fresh per install AND per branch fork (deliberately distinct
        /// from `activation`, which stays stable across snapshots and
        /// re-entries for the relative-slice matching). State descriptors
        /// resolve frames by THIS identity; a reinstall of the same
        /// handler value mints a new one and can never hijack an older
        /// closure's lexical binding.
        state_identity: u64,
        /// The activation's state cells, slot-indexed. Empty when the
        /// handler declares no `&state` — the zero-state path allocates
        /// nothing.
        states: Vec<Gc<RefCell<BindingCell>>>,
        /// The branch's derived mapping: (SOURCE identity, slot) → this
        /// branch's cell. A fork of a fork folds every EFFECTIVE
        /// ancestor's keys onto its own new cells (old closures survive at
        /// least three derivation levels); sibling keys never enter. Empty
        /// on a fresh install.
        derived: Vec<((u64, u32), Gc<RefCell<BindingCell>>)>,
        owner: usize,
        /// Index of the body frame in `calls` once the body closure is
        /// invoked: `owner + 1` under the compiler contract
        /// `[:effect-handler n][:closure body][:call 0]`. The delimited
        /// slice captured at `Perform` starts at this depth (the body
        /// frame and everything it calls are the slice; the frame holding
        /// the handle form stays live and is captured in the pending
        /// handle-exit continuation instead).
        body_depth: usize,
        env: Gc<Env>,
        /// The handle-exit continuation, captured at the FIRST perform of
        /// this handler instance (the holder frame is live in `calls`
        /// then) and reused by every later perform of the same instance —
        /// a perform inside a reinstated slice of the same handler does
        /// not have the holder frame in `calls` anymore, but the exit
        /// never changes: the holder stays suspended at the same pc with
        /// the same stack for the whole body extent. `None` until the
        /// first perform stores it.
        exit: Option<Box<Continuation>>,
    },
    /// ADR-089 决定 2: one compiled `(with-layers …)` / `(without-layers …)`
    /// increment. The frame CARRIES the actual `LayerFrame` payload, so a
    /// continuation snapshot keeps its local increments and a re-entry
    /// folds them onto the target chain's current outer layers
    /// (`resume_continuation` pushes captured frames on top); error
    /// unwinding pops them. The active chain is the fold over these
    /// payloads — the only storage, no side stack. No GC edges:
    /// `LayerFrame` holds `u32`s only.
    Layer {
        owner: usize,
        frame: crate::zos::layer::LayerFrame,
    },
    // ADR-068. Captured and unwound together with the dispatched method.
    Method {
        owner: usize,
        fiber: Option<u64>,
        classes: Vec<crate::zos::object::ClassRef>,
    },
}

/// The cleanup payload of one extent — WHAT its discharge runs. The
/// discharge discipline itself (at most once per activation for one-shot
/// payloads, the discharge marked BEFORE any hook enters so a re-entry
/// or a failing hook can never re-run it) is the shared `Extent`
/// lifecycle, not the payload's business.
#[derive(Debug, Clone)]
pub(crate) enum ExtentPayload {
    /// `dynamic-wind` / `%with-extent`: the entry and exit hooks as
    /// evaluated function values (WP-06 slice 2). The legacy
    /// `dynamic-wind` cell is `policy: None` (equivalently `:each-exit` ×
    /// `:allow`): `after` re-runs on EVERY abandoned exit and `before`
    /// replays on re-entry, so its discharge is repeatable. A
    /// `%with-extent` policy carries its own `Rc` release token — every
    /// copy of the activation (live frame, captured snapshot, frozen
    /// fiber) shares ONE discharge state, and `nil` hooks are absent.
    Hooks {
        before: Value,
        after: Value,
        policy: Option<ExtentPolicy>,
    },
    /// `(unwind-protect ...)`: aggregate zero-arg cleanup function
    /// records — ALL of them run, the FIRST failure kept, the rest never
    /// skipped. One-shot per activation under the SAME release-token
    /// contract a policy extent uses: the shared `Rc<ExtentRelease>`
    /// rides every copy of the activation, so there is no second
    /// lifecycle side table and no historic-ID growth — the record dies
    /// with the last copy.
    Cleanups {
        cleanup_fns: Vec<usize>,
        release: Rc<ExtentRelease>,
    },
}
/// ADR-088 §1.1: the Prompt activation identity source. Each
/// `[:effect-handler]` install mints a fresh id; the id is stable in
/// every clone (live frame, captured slice, boundary re-mount), so a
/// relative slice's resume can locate its own Prompt inside the resume
/// call point's current evidence root.
pub(super) static PROMPT_ACTIVATION: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_prompt_activation() -> u64 {
    PROMPT_ACTIVATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn frame_activation(frame: &DynFrame) -> Option<u64> {
    match frame {
        DynFrame::EffectHandler { activation, .. } => Some(*activation),
        _ => None,
    }
}

/// ADR-088 §4.1: whether this frame was carried across a resume boundary
/// by a relative-slice composition. Grafted frames keep their CALLER's
/// owner coordinates, so owner-depth pairings in the resumed activation
/// (the tail-call gate, unwind pops) must treat them as caller-owned.
pub(super) fn frame_is_grafted(frame: &DynFrame) -> bool {
    matches!(frame, DynFrame::EffectHandler { grafted: true, .. })
}
/// The exact bytecode site whose `[:deliver-pending]` consumes a parked
/// handle exit. A `Perform` records the pc of the instruction that
/// follows it (the site 1 delivery site) together with its module and
/// function identity. Matching this — not a depth-derived "site prompt"
/// — is what makes site 1 consume the exit parked by THAT dispatch even
/// when an inner prompt shadows the selected outer one, and makes a
/// repeated perform that parked no new exit consume nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DeliverySite {
    pub(super) module: usize,
    pub(super) fn_index: usize,
    pub(super) pc: usize,
}

/// A parked resume target with its owning prompt's activation (see
/// `RunState::pending_resumes`): the tag routes each delivery to the
/// prompt it belongs to instead of whichever LIFO top comes first.
pub(super) struct PendingDelivery {
    /// `None` only for an ADR-088 §5.1 DEFERRED exit: a perform inside an
    /// exit hook whose callee runs in a nested loop (a generic function's
    /// method body, a host callback) cannot capture the holder frame. The
    /// resume path needs no exit, so the dispatch parks; a decline or the
    /// body-end delivery into a `None` reports the typed ADR-043 S1
    /// boundary instead of transferring.
    pub(super) continuation: Option<Continuation>,
    /// The owning prompt's activation (`None` = a whole-continuation
    /// caller rest, consumable anywhere).
    pub(super) prompt: Option<u64>,
    /// `Some` only for a handle exit parked at an instruction-face
    /// `Perform`: the exact site 1 that consumes it. `None` for a caller
    /// rest parked at a resume acceptance (a site 2 delivery) and for a
    /// handle exit parked from a call face, which has no site 1.
    pub(super) site: Option<DeliverySite>,
    /// ADR-088 §2 (abortive clause delivery): the identity of THIS
    /// parked exit. A clause invoked from a CALL face has no delivery
    /// site of its own — its decline (a Return without a resume) is
    /// directed here by the token the caller frame carries, so the
    /// clause's value completes the prompt instead of flowing out as an
    /// ordinary call result.
    pub(super) decline_token: Option<u64>,
    /// ADR-088 §4.1: a GRAPTED prompt's exit answers only its clause's
    /// Return (site 1 or the token) — never a body-end delivery. The
    /// resumed body's normal completion belongs to the resume caller
    /// rest parked above it, which runs the prompt's `&result` adapter.
    pub(super) exit_only: bool,
}

/// Whether a pending target belongs to the delivery site currently
/// executing (ADR-088 §4.1). Untagged whole-continuation pendings keep
/// the legacy consumable-anywhere behavior. A tagged one is owned only
/// when the innermost prompt whose body extent covers this depth — the
/// same predicate `Run`/`EndEffectHandler` use — carries its exact
/// activation. Scanning deeper for a matching tag would let a foreign
/// body-end site steal an outer prompt's exit through an inner one.
pub(super) fn pending_owned_by_prompt(state: &RunState<'_>, pending: &PendingDelivery) -> bool {
    let Some(activation) = pending.prompt else {
        return true;
    };
    let frames = state.dyn_frames.frames.borrow();
    frames
        .iter()
        .rposition(|frame| {
            matches!(frame, DynFrame::EffectHandler {
                body_depth, ..
            } if *body_depth <= state.calls.len())
        })
        .is_some_and(|pos| {
            matches!(
                &frames[pos],
                DynFrame::EffectHandler {
                    activation: site_activation,
                    ..
                } if *site_activation == activation
            )
        })
}

/// ADR-088 §4.1: the handle exit of a GRAFTED prompt. Its holder frame
/// lives in the resume caller's chain, which only the caller rest parked
/// at that resume still carries: the frame at the prompt's owner depth
/// (`body_depth - 1`) sits suspended at the `[:end-effect-handler]` that
/// closes this prompt. Truncating the rest there yields the same exit
/// shape a non-grafted prompt captures from `state.calls`; the frames
/// above the holder (the invoking clause's own body) ride the rest and
/// are abandoned with it.
pub(super) fn grafted_exit(
    state: &RunState<'_>,
    handler_idx: usize,
    body_depth: usize,
) -> Option<Continuation> {
    let holder = body_depth.checked_sub(1)?;
    let rest = state
        .pending_resumes
        .iter()
        .rev()
        .filter(|pending| pending.site.is_none() && pending.decline_token.is_none())
        .filter_map(|pending| pending.continuation.as_ref())
        .find(|continuation| continuation.frames.len() > holder)?
        .clone();
    let dyn_frames = state
        .dyn_frames
        .frames
        .borrow()
        .iter()
        .take(handler_idx + 1)
        .cloned()
        .collect();
    Some(Continuation {
        run_token: state.dyn_frames.run_token.get(),
        once_gate: None,
        fiber: crate::vm::scheduler::current_fiber(),
        frames: rest.frames[..holder].to_vec(),
        current: rest.frames[holder].clone(),
        dyn_frames,
        delimited: false,
        effect_resumable: true,
        values: None,
        boundary: None,
        boundary_frame: None,
        resume_dyn_base: None,
        delivery: None,
        close_state: None,
        seed_fork: None,
    })
}

/// ADR-088 §5.1 one-shot discharge token for a logical extent. The
/// discharge right is acquired and marked BEFORE the cleanup enters, so
/// a re-entry or a failing hook can never run it twice; every copy of
/// the activation references the same token.
#[derive(Debug)]
pub(crate) struct ExtentRelease {
    pub(super) released: Cell<bool>,
    /// The fiber that opened the extent — the recorded true owner. A
    /// cross-fiber re-mount of the exclusive activation is refused at
    /// the invoke point (ADR-088 §5.1 table, the `:once` × `:deny` row).
    pub(super) owner_fiber: Cell<Option<u64>>,
}

impl ExtentRelease {
    pub(super) fn new() -> Self {
        ExtentRelease {
            released: Cell::new(false),
            owner_fiber: Cell::new(crate::vm::scheduler::current_fiber()),
        }
    }

    /// The one-shot discharge protocol, shared by a policy extent's
    /// `:once` cleanup and every unwind-protect cleanup branch (normal
    /// close, error unwind, re-entry compensation, discard): claim the
    /// discharge atomically BEFORE any hook enters — `true` = this
    /// caller claimed it and must run the hook, `false` = some earlier
    /// exit already did and the hook must be skipped. A re-entrant hook
    /// can therefore never re-open a claimed cleanup.
    pub(super) fn consume_once(&self) -> bool {
        !self.released.replace(true)
    }
}

/// The `%with-extent` policy of one extent activation.
#[derive(Debug, Clone)]
pub(crate) struct ExtentPolicy {
    pub cleanup: ExtentCleanup,
    pub reentry: ExtentReentry,
    pub release: Rc<ExtentRelease>,
}

impl ExtentPolicy {
    /// Whether the entry hook replays on a genuine re-entry: only the
    /// `:each-exit` cell re-establishes the resource; the `:once` cells
    /// never re-run `before` (ADR-088 §5.1 table).
    pub(super) fn replays_entry(&self) -> bool {
        self.cleanup == ExtentCleanup::EachExit
    }

    /// The real-exit protocol: consume the token BEFORE the exit hook.
    /// Returns false when the hook must be skipped because the token was
    /// already discharged (a re-entered `:once` extent).
    pub(super) fn consume_for_exit(&self) -> bool {
        match self.cleanup {
            ExtentCleanup::EachExit => true,
            ExtentCleanup::Once => self.release.consume_once(),
        }
    }

    /// The re-entry refusal (ADR-088 §5.1, ADR-091 §2.3): a `:deny`
    /// extent whose resource is already released refuses the re-entry,
    /// and so does a cross-fiber re-mount of an exclusive activation
    /// (the recorded owner is another fiber than the resuming one).
    /// Both refusals land at the boundary, before any hook or resource
    /// side effect. Fiber identities are process-wide (the scheduler
    /// mints them from one monotonic counter), so the owner comparison
    /// cannot confuse two schedulers' identically-numbered fibers.
    pub(super) fn check_reentry(&self) -> Result<(), EvalError> {
        if self.reentry == ExtentReentry::Deny {
            let released = self.release.released.get();
            let foreign = self.release.owner_fiber.get() != crate::vm::scheduler::current_fiber();
            if released || foreign {
                return Err(EvalError::released_resource_reentered());
            }
        }
        Ok(())
    }

    /// Whether an install of THIS policy is legal at all: `:each-exit`
    /// × `:deny` has no coherent contract (each real exit would release
    /// a resource whose re-entry is denied) and is refused before
    /// install.
    pub(super) fn installable(&self) -> bool {
        !(self.cleanup == ExtentCleanup::EachExit && self.reentry == ExtentReentry::Deny)
    }
}

unsafe impl crate::gc::Trace for DynFrame {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            DynFrame::WithHandlers { clauses, .. } => {
                for (_, handler, _) in clauses {
                    handler.trace(visit);
                }
            }
            DynFrame::RestartCase { env, .. } => env.trace(visit),
            // The layer owner is a plain call-stack index — no GC edge.
            DynFrame::Catch { classes, env, .. } => {
                for class in classes {
                    class.trace(visit);
                }
                env.trace(visit);
            }
            DynFrame::Layer { .. } => {}
            DynFrame::Method { classes, .. } => {
                for class in classes {
                    class.trace(visit);
                }
            }
            DynFrame::Extent { payload, .. } => match payload {
                // Cleanup function records are call-stack indices — no
                // GC edge; the release token holds no Values either.
                ExtentPayload::Cleanups { .. } => {}
                ExtentPayload::Hooks { before, after, .. } => {
                    before.trace(visit);
                    after.trace(visit);
                }
            },
            DynFrame::EffectHandler {
                clauses,
                env,
                exit,
                return_clause,
                else_clause,
                states,
                derived,
                ..
            } => {
                for (op, clause, _) in clauses {
                    // P1-8 ②: the clause key is a Value (the effect op);
                    // visiting both halves keeps the trace honest for any
                    // future op representation with GC edges.
                    op.trace(visit);
                    clause.trace(visit);
                }
                if let Some(clause) = return_clause {
                    clause.trace(visit);
                }
                if let Some(clause) = else_clause {
                    clause.trace(visit);
                }
                env.trace(visit);
                for cell in states {
                    cell.trace(visit);
                }
                for (_, cell) in derived {
                    cell.trace(visit);
                }
                if let Some(exit) = exit {
                    exit.trace(visit);
                }
            }
        }
    }
}

impl DynFrame {
    pub(super) fn owner_depth(&self) -> usize {
        match self {
            Self::WithHandlers { owner, .. }
            | Self::RestartCase { owner, .. }
            | Self::Extent { owner, .. }
            | Self::EffectHandler { owner, .. }
            | Self::Catch { owner, .. }
            | Self::Method { owner, .. }
            | Self::Layer { owner, .. } => *owner,
        }
    }
}

/// A captured continuation (WP-06, ADR-023): a snapshot of the whole VM
/// frame chain and dynamic extent at the `call-cc` capture point. Frames
/// are cloned, so invoking is multi-shot; environments are shared handles,
/// so `set!` effects persist across invocations; budget keeps charging on
/// re-entry (fuel lives on the engine, never on a frame).
///
/// Owner binding: the snapshot records the run token of the dynamic chain
/// that captured it. Only the chain-owning `run_loop` accepts a transfer;
/// anything else — a later run, a finished session — rejects it.
/// ADR-088 §3: what a resume delivery carries — mutually exclusive by
/// construction (the request channel mints exactly one). `Thunk` is the
/// `resume-with` zero-arg closure; `Throw` is the unconverted `throw-to`
/// payload the resume point's dispatch owns.
#[derive(Debug, Clone, PartialEq)]
pub enum ResumeDelivery {
    Thunk(Value),
    Throw(Value),
}

unsafe impl crate::gc::Trace for ResumeDelivery {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        match self {
            Self::Thunk(value) | Self::Throw(value) => value.trace(visit),
        }
    }
}
/// A captured continuation (WP-06, ADR-023): a snapshot of the whole VM
/// frame chain and dynamic extent at the `call-cc` capture point.
#[derive(Debug, Clone)]
pub struct Continuation {
    pub(super) run_token: u64,
    /// P0-5 ②: the Gate-3 fiber half of the ownership stamp — the
    /// scheduler fiber identity executing at capture (`None` = the top
    /// level). The transfer acceptance refuses a continuation invoked
    /// from a different fiber (or across the fiber/top-level edge),
    /// independently of the escape exception.
    pub(super) fiber: Option<u64>,
    /// Outer suspended frames, bottom-first. Guards are not carried: the
    /// resuming loop re-arms depth for the whole chain (conservatively
    /// held until the run's loop exits).
    pub(super) frames: Vec<CapturedFrame>,
    /// The capturing frame's exact resumable state (pc = after the call of
    /// the captured function).
    pub(super) current: CapturedFrame,
    /// The dynamic chain at capture (handlers, restarts, cleanups, winds).
    pub(super) dyn_frames: Vec<DynFrame>,
    /// ADR-043 S1: true for the delimited slices captured at `Perform`
    /// (the capture ends at the matching handle's boundary, and the
    /// current pc lands on `DeliverPending`). A transfer into a delimited
    /// slice first captures the caller's continuation as the pending
    /// resume target, so the slice's body value flows back to the resume
    /// call site (call-style resume). Full `call-cc` captures leave this
    /// false and transfer exactly as WP-06 defined.
    pub(super) delimited: bool,
    /// Whether a user effect continuation may be resumed. `zio/error` is abortive.
    pub(super) effect_resumable: bool,
    /// ADR-073: the multiple-values register state at capture. Re-entry
    /// restores it (mv forms take the full delivery; single-value
    /// positions take the primary — ADR-066). Effect-handler resumes and
    /// pause/restore deliveries stay single-value (mirror boundary,
    /// ADR-050 §6/§7 unchanged).
    pub(super) values: Option<Arc<im::Vector<Value>>>,
    /// ADR-065 / ADR-079 §9.1 (gate 1): the barrier domain that captured
    /// this continuation, when the capture happened inside a host call
    /// domain. `None` = the capture happened outside every host
    /// boundary, so the gate-2 refusal is vacuous for this value.
    /// Invoking a marked continuation after its domain exited is the one
    /// action the barrier refuses (`:continuation-barrier`).
    pub(super) boundary: Option<crate::barrier::BoundaryMark>,
    /// ADR-088 §1: the `&once` consumption gate. `Some` only on the
    /// delimited slice captured at a perform whose matched clause is a
    /// `(&once …)` clause: every alias of the handle (the clause-local
    /// `resume` slot and any escaped `#'resume`) shares this one
    /// `Rc<Cell<bool>>`, so the first SUCCESSFUL resume start consumes
    /// it and any later invoke is refused
    /// (`effect-continuation-already-resumed`). `None` = ungated.
    pub(super) once_gate: Option<Rc<std::cell::Cell<bool>>>,
    /// ADR-088 §4.1 relative Prompt slice: `Some` only on the delimited
    /// slice captured at `Perform`. The frame is the matched Prompt's
    /// boundary at capture time (dispatch-active, pre-deactivation), and
    /// the slice's `dyn_frames` carry ONLY the local increment above that
    /// boundary. Resuming grafts the increment onto the resume call
    /// point's current evidence root (the caller-rest base) and re-mounts
    /// this boundary above it — deep prompts keep their `&result`
    /// adapter, shallow ones ride their `shallow_hit` identity. `None` on
    /// every whole-chain capture (call-cc, exits, park/pause slices).
    pub(super) boundary_frame: Option<DynFrame>,
    /// ADR-088 §4.1: the resume call point's current evidence root — the
    /// caller's live dynamic chain captured at the invoke site. A
    /// relative slice's resume grafts onto this base instead of
    /// replacing the chain, so handlers installed between the perform
    /// and the resume (and Prompt-exterior frames) stay visible.
    /// `None` when the invoke site had no state access (the transfer is
    /// re-raised by a state-holding face) — the resume then falls back
    /// to the whole-chain install.
    pub(super) resume_dyn_base: Option<Vec<DynFrame>>,
    /// ADR-088 §3: what the reinstated slice delivers at the restored
    /// request frame — `Some(Thunk)` runs the zero-arg closure inside the
    /// restored domain (the perform point becomes the thunk's caller via
    /// a normal VM call in the owning loop; the thunk's value sequence
    /// delivers at the perform point); `Some(Throw)` injects the
    /// unconverted `throw-to` payload owned by the suspended point's
    /// dynamic chain. `None` on every plain resume/invoke.
    pub(super) delivery: Option<ResumeDelivery>,
    /// ADR-088 §3 `discard`: the shared close state of the slice — all
    /// aliases (the clause slot and any escaped `#'resume`) reference
    /// one `Rc`, so a close is atomic and the gate visible at every
    /// invoke face. `closed` blocks every further resume;
    /// `owned` records that the suspended activation's exit obligations
    /// still belong to the handle — a resume commit transfers them to
    /// the live branch, so a running branch is never taken down.
    pub(super) close_state: Option<Rc<std::cell::Cell<SliceCloseState>>>,
    /// ADR-088 §1.1: the frozen state seed an extracted `#'resume` handle
    /// carries (EffectStateBindingJoin's `SeedFork`): the compose fork
    /// remounts the matched Prompt's state context from this seed, keyed
    /// on `source_identity`, so every call of the handle forks
    /// independent branch cells. `None` on every non-extracted handle.
    pub(super) seed_fork: Option<crate::vm::types::SeedFork>,
}

/// ADR-088 §3: the discard state shared by every alias of one delimited
/// effect slice (see [`Continuation::close_state`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SliceCloseState {
    pub(crate) closed: bool,
    pub(crate) owned: bool,
}

impl SliceCloseState {
    /// The fresh state a perform slice captures with: open, and the
    /// suspended activation's exit obligations still owned by the
    /// handle.
    pub(crate) fn open() -> Self {
        SliceCloseState {
            closed: false,
            owned: true,
        }
    }
}

impl Continuation {
    /// Whether this continuation's captured dynamic chain still holds the
    /// wind extent with `id` — the common-prefix test for transfers (WP-06
    /// slice 2).
    pub(crate) fn has_wind(&self, id: u64) -> bool {
        self.dyn_frames
            .iter()
            .any(|f| {
                matches!(f, DynFrame::Extent { payload: ExtentPayload::Hooks { .. }, id: w, .. } if *w == id)
            })
    }

    /// ADR-043 S1: whether this is a delimited effect slice (true for
    /// captures at `Perform`; whole `call/cc` captures are false). The
    /// `resume` builtin type-checks on this before delivering.
    pub(crate) fn is_delimited(&self) -> bool {
        self.delimited
    }

    /// ADR-092 L0: the multiple-values register state captured with this
    /// continuation. The scheduler's reduction-yield resume restores it,
    /// so an interleaved fiber's delivery cannot leak into the resumed
    /// activation.
    pub(crate) fn captured_values(&self) -> Option<Arc<im::Vector<Value>>> {
        self.values.clone()
    }

    /// ADR-088 §1: the `&once` gate, checked and committed at the
    /// invoke entry — check first, commit only when every earlier gate
    /// passed, so a refused invoke consumes nothing (先过门后提交).
    pub(crate) fn once_gate_check(&self) -> Result<(), EvalError> {
        if let Some(gate) = &self.once_gate {
            if gate.get() {
                crate::mvalues::clear();
                return Err(EvalError::custom(
                    "effect-continuation-already-resumed: the &once handle was already resumed",
                ));
            }
            gate.set(true);
        }
        Ok(())
    }

    /// ADR-088 §3: whether this handle's aliases are closed (`discard`).
    pub(crate) fn is_closed(&self) -> bool {
        self.close_state
            .as_ref()
            .is_some_and(|close| close.get().closed)
    }

    /// ADR-088 §3: atomically mark the handle closed (every alias shares
    /// this one state). Returns whether the still-owned suspended
    /// activation remains to be taken down — a resume commit transferred
    /// the exit obligations to the live branch (`owned = false`), and an
    /// already-closed handle reports false (idempotent close).
    pub(crate) fn close_handle(&self) -> bool {
        let Some(close) = &self.close_state else {
            return false;
        };
        let state = close.get();
        if state.closed {
            return false;
        }
        close.set(SliceCloseState {
            closed: true,
            owned: state.owned,
        });
        state.owned
    }

    /// ADR-088 §5.3: whether the handle still owns actual cleanup
    /// obligations (open, and the suspended activation's exit duties have
    /// not been transferred to a live branch).
    pub(crate) fn has_owned_obligations(&self) -> bool {
        match &self.close_state {
            Some(close) => {
                let s = close.get();
                s.owned && !s.closed
            }
            None => false,
        }
    }
}

/// ADR-088 §5.3: `discard` ownership/host verification — the caller must
/// be the handle's legitimate holder before any alias is closed or any
/// hook runs: the barrier mark is honored (gate 1/2 discipline), the
/// caller is on the capturing run (token equality, the same test the
/// transfer acceptance applies) and on the capturing fiber (gate 3).
pub(crate) fn discard_ownership_check(continuation: &Continuation) -> Result<(), EvalError> {
    barrier_invoke_check(continuation)?;
    // ADR-088 §5.3: the token must MATCH — a host/AST direct call with no
    // current run (live_token None) cannot prove ownership either.
    let live_token = VM_DYN_FRAMES.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|(_, chain)| chain.run_token.get())
    });
    if live_token != Some(continuation.run_token) {
        return Err(EvalError::EffectContinuationWrongRun {
            detail: "discard: the handle belongs to another run (ADR-088 §5.3 ownership)".into(),
            span: crate::error::SpanContext::DUMMY,
        });
    }
    let here = crate::vm::scheduler::current_fiber();
    if continuation.fiber != here {
        let label = |fiber: Option<u64>| match fiber {
            Some(id) => format!("fiber {id}"),
            None => "the top level".to_string(),
        };
        return Err(EvalError::EffectContinuationWrongFiber {
            captured: label(continuation.fiber),
            invoked: label(here),
            span: crate::error::SpanContext::DUMMY,
        });
    }
    Ok(())
}

/// The full resumable state of a paused run (WP-06 slice 3, ADR-032):
/// the VM snapshot of the capturing top-level form's rest, plus the
/// per-form program bookmark — the source and the form index the run
/// continues from once the captured form completes. Held by the session
/// that owns the paused run (same thread, ADR-014); never serialized.
#[derive(Debug, Clone, PartialEq)]
pub struct PausedRunState {
    pub(crate) continuation: Continuation,
    pub(crate) source_name: String,
    pub(crate) source_text: String,
    pub(crate) next_form: usize,
}

/// Cloneable projection of a `CallFrame` without its depth guard.
#[derive(Debug, Clone)]
pub(super) struct CapturedFrame {
    pub(super) module: Arc<ModuleArtifact>,
    pub(super) fn_index: usize,
    pub(super) locals: Vec<LocalSlot>,
    pub(super) env: Gc<Env>,
    pub(super) stack: Vec<Value>,
    pub(super) error_envs: Vec<Gc<Env>>,
    pub(super) source_id: Option<crate::span::SourceId>,
    pub(super) pc: usize,
    pub(super) call_pc: usize,
    /// ADR-088 §2 (abortive clause delivery): the token of the parked
    /// handle exit this frame must deliver its value into when the
    /// CLAUSE it called RETURNS without resuming. Carried through the
    /// capture so a RESUME — which captures the clause's caller as the
    /// pending rest — keeps the token: the clause's decline after the
    /// resume still reaches the prompt's exit.
    pub(super) decline_token: Option<u64>,
}

impl CapturedFrame {
    pub(super) fn of(frame: &CallFrame<'_>) -> Self {
        CapturedFrame {
            module: frame.module.clone(),
            fn_index: frame.fn_index,
            locals: frame.locals.clone(),
            env: frame.env.clone(),
            stack: frame.stack.clone(),
            error_envs: frame.error_envs.clone(),
            source_id: frame.source_id,
            pc: frame.pc,
            call_pc: frame.call_pc,
            decline_token: frame.decline_token,
        }
    }
}

impl PartialEq for Continuation {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for Continuation {}

unsafe impl crate::gc::Trace for Continuation {
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        for frame in &self.frames {
            frame.locals.trace(visit);
            frame.env.trace(visit);
            frame.stack.trace(visit);
            frame.error_envs.trace(visit);
        }
        self.current.locals.trace(visit);
        self.current.env.trace(visit);
        self.current.stack.trace(visit);
        self.current.error_envs.trace(visit);
        self.delivery.trace(visit);
        if let Some(seed) = &self.seed_fork {
            for (_, cell) in &seed.values {
                cell.trace(visit);
            }
        }
        self.dyn_frames.trace(visit);
    }
}

pub(super) static RUN_TOKEN: AtomicU64 = AtomicU64::new(1);

// P0-5 ④ probe support: the pending-resume depth of the active run(s) on
// this thread. Effect pushes/pops are rare (effect machinery only), so a
// thread-local depth/peak pair costs nothing on ordinary paths. Depth is
// an aggregate across activations and resets only via
// `effect_pending_probe_reset` — a probe resets before its measured run
// and reads the peak after; it never drives behavior.
thread_local! {
    static EFFECT_PENDING_DEPTH: Cell<usize> = const { Cell::new(0) };
    static EFFECT_PENDING_PEAK: Cell<usize> = const { Cell::new(0) };
}

/// Peak `pending_resumes` depth observed since the last probe reset.
#[doc(hidden)]
pub fn effect_pending_peak() -> usize {
    EFFECT_PENDING_PEAK.with(|peak| peak.get())
}

/// Reset the pending-resume depth/peak probe (S2-P4 tail-chain O(1) probe).
#[doc(hidden)]
pub fn effect_pending_probe_reset() {
    EFFECT_PENDING_DEPTH.with(|depth| depth.set(0));
    EFFECT_PENDING_PEAK.with(|peak| peak.set(0));
}

pub(super) fn effect_pending_push() {
    EFFECT_PENDING_DEPTH.with(|depth| {
        let next = depth.get() + 1;
        depth.set(next);
        EFFECT_PENDING_PEAK.with(|peak| peak.set(peak.get().max(next)));
    });
}

pub(super) fn effect_pending_pop() {
    EFFECT_PENDING_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
}

/// Identity of `dynamic-wind` extents. Each activation of
/// `(dynamic-wind ...)` mints a fresh id, so the common-prefix test for
/// continuation re-entry compares extents, not syntactic positions: two
/// activations of the same source form are different extents (WP-06
/// slice 2).
pub(super) static WIND_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_wind_id() -> u64 {
    WIND_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The highest extent id minted so far. A hook records it at staging: an
/// extent with a HIGHER id was opened after the hook started, so it is
/// the hook's own scope (a lower id rides a captured/resumed chain).
pub(super) fn wind_seq_now() -> u64 {
    WIND_SEQ.load(std::sync::atomic::Ordering::Relaxed)
}

// Nesting depth of run_loops on this thread. A pause capture (WP-06
// slice 3) is only valid in the outermost loop: an inner loop's frames
// are part of a native callback whose caller state lives in Rust stack
// frames no snapshot can reach. Depth 1 = the loop whose `calls` vec is
// the whole VM-visible chain.
thread_local! {
    pub(super) static RUN_LOOP_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The current dispatch-loop nesting depth on this thread (1 = the
/// outermost loop). ADR-092 L0: the scheduler's reduction ledger reads
/// it to confine a reduction yield to the fiber activation's ROOT VM
/// loop — a nested loop's caller state lives in Rust frames no
/// snapshot can reach (the pause capture's WP-06 boundary).
pub(crate) fn run_loop_depth() -> u32 {
    RUN_LOOP_DEPTH.with(|depth| depth.get())
}

pub(super) struct LoopDepthGuard(pub(super) Rc<VmDynamicState>);

impl Drop for LoopDepthGuard {
    fn drop(&mut self) {
        let outermost = RUN_LOOP_DEPTH.with(|d| {
            let depth = d.get();
            d.set(depth - 1);
            depth == 1
        });
        if outermost {
            // The dispatch marker only suppresses a second handler pass
            // while one condition is crossing nested run loops. The chain
            // outlives a top-level module execution, but condition cells do
            // not; clear the address before the allocator can reuse it in a
            // later run on the same EvalContext.
            self.0.dispatched.borrow_mut().take();
        }
    }
}

#[cfg(test)]
mod loop_depth_tests {
    use super::*;

    #[test]
    fn outermost_loop_exit_clears_the_condition_dispatch_marker() {
        RUN_LOOP_DEPTH.with(|depth| {
            assert_eq!(depth.get(), 0);
            depth.set(1);
        });
        let state = Rc::new(VmDynamicState::new_token());
        *state.dispatched.borrow_mut() = Some(Gc::new(crate::value::Condition::new(
            "boom",
            im::Vector::new(),
            None,
        )));

        drop(LoopDepthGuard(Rc::clone(&state)));

        assert_eq!(RUN_LOOP_DEPTH.with(Cell::get), 0);
        assert!(state.dispatched.borrow().is_none());
    }

    #[test]
    fn value_slot_tracks_parent_generation_after_warm_resolution() {
        let parent = Gc::new(Env::new(None));
        parent.set("outer-value".into(), Value::Integer(1));
        let child = Gc::new(Env::new(Some(parent.clone())));
        let engine = crate::context::EvalContext::new(child.clone());
        let slot = GlobalSlot::new("outer-value".into(), SlotNs::Value);

        assert_eq!(
            slot.resolve(&child, &engine).unwrap(),
            Value::Integer(1),
            "the first read captures the binding from the parent env"
        );
        parent.set("outer-value".into(), Value::Integer(2));
        assert_eq!(
            slot.resolve(&child, &engine).unwrap(),
            Value::Integer(2),
            "the child path must include the parent generation"
        );
    }
}

#[derive(Default)]
pub(crate) struct VmDynamicState {
    pub(super) frames: RefCell<Vec<DynFrame>>,
    // A condition crossing nested VM calls is dispatched once, not at every
    // caller's unwind boundary. Keep its cell alive while the marker is
    // active so allocator address reuse cannot impersonate the same condition;
    // the outermost run-loop guard clears it before the chain is reused.
    pub(super) dispatched: RefCell<Option<Gc<crate::value::Condition>>>,
    /// Identity of the run that created this chain. Shared by every nested
    /// loop of the same run; a continuation captured under this token can
    /// only be resumed by the chain-owning loop (WP-06).
    pub(super) run_token: Cell<u64>,
    /// ADR-088 §5.1: how many exit-hook frames are live anywhere in this
    /// run. The chain is shared across the run's nested loops, so a
    /// `perform` in a hook's callee (a generic function's method body, a
    /// host callback) can tell that an unreachable holder belongs to an
    /// exit hook and park a DEFERRED exit instead of refusing
    /// (`dispatch_perform`).
    pub(super) exit_hook_depth: Cell<u32>,
}

/// ADR-088 §5.1: one live exit-hook frame's claim on the run's
/// `exit_hook_depth`. Dropping the frame (return, unwind, abandoned
/// chain) releases it, so the marker can never outlive the hook.
pub(super) struct ExitHookGuard(Rc<VmDynamicState>);

impl VmDynamicState {
    pub(super) fn exit_hook_enter(self: &Rc<Self>) -> ExitHookGuard {
        self.exit_hook_depth.set(self.exit_hook_depth.get() + 1);
        ExitHookGuard(Rc::clone(self))
    }

    pub(super) fn exit_hook_active(&self) -> bool {
        self.exit_hook_depth.get() > 0
    }
}

impl Drop for ExitHookGuard {
    fn drop(&mut self) {
        let depth = self.0.exit_hook_depth.get();
        self.0.exit_hook_depth.set(depth.saturating_sub(1));
    }
}

impl VmDynamicState {
    pub(super) fn new_token() -> Self {
        VmDynamicState {
            run_token: Cell::new(RUN_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
            ..Default::default()
        }
    }
}

impl VmDynamicState {
    pub(super) fn dispatch(&self, mut error: EvalError, engine: &dyn EvalEngine) -> EvalError {
        'signal: loop {
            let condition = match &error {
                EvalError::Condition { condition, .. } => match condition.as_ref() {
                    Value::Condition(condition) => condition.clone(),
                    _ => return error,
                },
                _ => return error,
            };
            if self
                .dispatched
                .borrow()
                .as_ref()
                .is_some_and(|previous| previous.cell_id() == condition.cell_id())
            {
                return error;
            }
            *self.dispatched.borrow_mut() = Some(condition.clone());
            let mut handlers = Vec::new();
            for (frame, entry) in self.frames.borrow().iter().enumerate().rev() {
                if let DynFrame::WithHandlers { clauses, .. } = entry {
                    for (clause, (name, handler, enabled)) in clauses.iter().enumerate().rev() {
                        if *enabled && *name == condition.name {
                            handlers.push((frame, clause, handler.clone()));
                        }
                    }
                }
            }
            for (frame, clause, handler) in handlers {
                if let Some(DynFrame::WithHandlers { clauses, .. }) =
                    self.frames.borrow_mut().get_mut(frame)
                {
                    clauses[clause].2 = false;
                }
                let result = call_value(handler, vec![Value::Condition(condition.clone())], engine);
                if let Some(DynFrame::WithHandlers { clauses, .. }) =
                    self.frames.borrow_mut().get_mut(frame)
                {
                    clauses[clause].2 = true;
                }
                match result {
                    Ok(_) => {
                        *self.dispatched.borrow_mut() = Some(condition.clone());
                    }
                    Err(next) => {
                        error = next;
                        continue 'signal;
                    }
                }
            }
            return error;
        }
    }
}

// The dynamic chain for the whole thread, tagged with the executor that
// created it. Each `run_loop` invocation records `dyn_base` (chain length
// at entry): error unwinding consumes only frames at or above that
// boundary, so a nested `call_value` loop never pops frames owned by an
// outer loop. Nested loops of the same executor share the chain (dynamic
// extent must survive calls into compiled functions and native HOF
// callbacks); an independent evaluation on the same thread runs on a
// fresh chain and restores the previous one on exit.
std::thread_local! {
    pub(super) static VM_DYN_FRAMES: RefCell<Option<(usize, Rc<VmDynamicState>)>> =
        const { RefCell::new(None) };
}

/// One operation selection (ADR-088 §2): the frame that owns the
/// selected clause, the clause closure (or `&else`), the body depth the
/// perform-point capture keys on, whether the selection is the `&else`
/// fallback, and the clause's `&once` gate.
pub(super) struct EffectSelection {
    pub(super) handler_idx: usize,
    pub(super) clause: Value,
    pub(super) body_depth: usize,
    pub(super) else_hit: bool,
    pub(super) once: bool,
}

/// ADR-088 §2: the ONE operation-selection walk for both `perform`
/// dispatch and `handles-effect?`. Innermost prompt first; within one
/// prompt: exact identity (symbol, keyword, or made-label pointer
/// equality), then class clauses in written order (CPL membership of
/// the instance's committed class against each selector class), then
/// this prompt's `&else` — so an inner prompt's `&else` outranks any
/// outer exact hit. The scheduler host fallback (`sleep`/`yield`/`park`)
/// is NOT part of this walk: per ADR §2 the language chain decides
/// first, and the host boundary only answers when no language handler
/// exists; a scheduler registration never satisfies `handles-effect?`
/// by itself.
pub(super) fn select_effect_handler(frames: &[DynFrame], op: &Value) -> Option<EffectSelection> {
    // Resolved once, at the start of the operation: only a REAL
    // instance op — a class under the kernel Effect root — can enter
    // the class path, and its committed class view is fixed for the
    // whole selection. A `make-effect` lexical label (the kernel tag
    // mark minted by `make-effect`) matches by identity and `&else`
    // only and passes the user payload through, exactly like a keyword
    // or symbol id. The mark is the MINTING flag on the object header,
    // never the class identity: a real `(make-instance Effect)` is a
    // real instance.
    let op_class = if crate::zos::class::is_lexical_effect_tag(op) {
        None
    } else {
        crate::zos::class::effect_instance_class(op)
    };
    frames.iter().enumerate().rev().find_map(|(i, frame)| {
        let DynFrame::EffectHandler {
            clauses,
            else_clause,
            body_depth,
            active,
            ..
        } = frame
        else {
            return None;
        };
        if !*active {
            return None;
        }
        // Exact identity first — independent of instance classification
        // (a keyword, a symbol and a made label are three kinds; an
        // instance clause key matches only that one instance).
        if let Some((_, clause, once)) = clauses.iter().find(|(key, ..)| key == op) {
            return Some(EffectSelection {
                handler_idx: i,
                clause: clause.clone(),
                body_depth: *body_depth,
                else_hit: false,
                once: *once,
            });
        }
        // Instance ops: the first WRITTEN class clause whose selector
        // class the op's class belongs to (CPL membership against
        // committed revisions); C3 never reorders the source clauses.
        if let Some(op_class) = &op_class {
            if let Some((_, clause, once)) = clauses.iter().find(|(key, ..)| {
                crate::zos::class::class_object_ref(key)
                    .is_some_and(|selector| crate::zos::class::is_subclass_of(op_class, &selector))
            }) {
                return Some(EffectSelection {
                    handler_idx: i,
                    clause: clause.clone(),
                    body_depth: *body_depth,
                    else_hit: false,
                    once: *once,
                });
            }
        }
        // Not matched in this prompt: its &else speaks for it before
        // the walk looks outward.
        else_clause.clone().map(|clause| EffectSelection {
            handler_idx: i,
            clause,
            body_depth: *body_depth,
            else_hit: true,
            once: false,
        })
    })
}

/// ADR-091 §3.1: invoke the installed root IO handler — the `(handler …)`
/// installer closure — in-frame with the given arguments (the zero-arg
/// re-perform thunk). The installer's own compiled body opens the real
/// prompt through the normal `[:effect-handler]` protocol, so the consult
/// adds no second install surface and derives nothing from closure
/// internals.
pub(super) fn invoke_installed_handler<'a>(
    engine: &'a dyn EvalEngine,
    handler: &Value,
    call_args: Vec<Value>,
) -> Result<Outcome<'a>, EvalError> {
    let Value::Function(f) = handler else {
        return Err(EvalError::custom(
            "invalid-input: the root IO handler slot must hold a handler-form value",
        ));
    };
    let Some(closure) = f.compiled.as_ref() else {
        return Err(EvalError::custom(
            "invalid-input: the root IO handler value must be a compiled installer closure",
        ));
    };
    let arg_count = call_args.len();
    let next_module = closure.module.clone();
    let target = next_module
        .functions
        .get(closure.fn_index)
        .ok_or_else(|| EvalError::custom("closure references missing function"))?;
    let next_source = next_module
        .source
        .as_ref()
        .map(|source| source.bind(&next_module.name, engine))
        .transpose()?;
    let mut next_locals = Vec::new();
    bind_locals_iter(
        target,
        &closure.captures,
        call_args.into_iter(),
        arg_count,
        &mut next_locals,
    )?;
    let depth_guard = engine.observation().enter_depth().map_err(|()| {
        EvalError::stack_depth_exhausted(
            engine.observation().depth_reached(),
            engine.observation().depth_ceiling(),
        )
    })?;
    Ok(Outcome::Call {
        module: next_module,
        fn_index: closure.fn_index,
        locals: next_locals,
        env: f.env.clone(),
        source_id: next_source,
        depth: depth_guard,
        decline_token: None,
    })
}

/// ADR-088 §2: resolve a `perform` operation head. Symbol and keyword
/// ids carry their payload unchanged; so does a `make-effect` lexical
/// label — an instance OF the kernel `Effect` root itself matches by
/// identity and passes the user payload through. A real instance of a
/// class UNDER the root must be the ONLY argument and is the op
/// itself — the clause receives the instance as its sole argument.
/// A class object may be a clause selector but is never a performable
/// op; everything else is the typed `invalid-effect-id` refusal.
pub(crate) fn resolve_perform_op(
    op: Value,
    args: Vec<Value>,
) -> Result<(Value, Vec<Value>), EvalError> {
    match &op {
        Value::Symbol(_) | Value::Keyword(_) => Ok((op, args)),
        _ if crate::zos::class::effect_instance_class(&op).is_some() => {
            if !crate::zos::class::is_lexical_effect_tag(&op) && !args.is_empty() {
                return Err(EvalError::wrong_arg_count(1, args.len() + 1));
            }
            Ok((op, args))
        }
        _ => Err(EvalError::invalid_form(format!(
            "invalid-effect-id: {} is not an effect operation id (a symbol, a keyword, or an instance of the kernel Effect root)",
            crate::zos::object::value_short(&op)
        ))),
    }
}

/// True only when the active language dynamic chain would dispatch this
/// operation: the same selection walk `perform` runs; scheduler
/// registrations are never consulted.
pub(crate) fn handles_effect_current(op: &Value) -> bool {
    VM_DYN_FRAMES.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|(_, state)| select_effect_handler(&state.frames.borrow(), op).is_some())
    })
}

/// An inner call sees the outer call's revision, including after a park.
pub(crate) fn outermost_method_pin(identity: &crate::zos::object::ClassIdentityRef) -> Option<u64> {
    VM_DYN_FRAMES.with(|slot| {
        let slot = slot.borrow();
        let chain = slot.as_ref()?.1.frames.borrow();
        let current = crate::vm::scheduler::current_fiber();
        chain.iter().find_map(|frame| match frame {
            DynFrame::Method { classes, fiber, .. } if *fiber == current => {
                classes.iter().find_map(|class| {
                    let version = class.version.as_ref()?;
                    crate::gc::ptr_eq(&version.identity, identity).then_some(version.number)
                })
            }
            _ => None,
        })
    })
}

/// The layer increments currently live on THIS thread's dynamic chain,
/// outermost first. `None` when no chain is active or no layer increment
/// is open — the layer-free base dispatch path allocates nothing.
///
/// The dyn-frame chain is the ONLY layer storage: `with-layers` pushes a
/// `DynFrame::Layer` carrying its `LayerFrame` payload, so restore,
/// pause, cancel, and error unwinding all move the chain through the one
/// existing mechanism.
pub(crate) fn current_layer_frames() -> Option<Vec<crate::zos::layer::LayerFrame>> {
    VM_DYN_FRAMES.with(|slot| {
        let state = slot.borrow().as_ref()?.1.clone();
        let mut frames = Vec::new();
        for frame in state.frames.borrow().iter() {
            if let DynFrame::Layer { frame, .. } = frame {
                frames.push(frame.clone());
            }
        }
        if frames.is_empty() {
            None
        } else {
            Some(frames)
        }
    })
}

/// ADR-089 决定 2: a spawned fiber's creation-time frozen layer base.
///
/// The install pushes a barrier `MaskAll` frame and then the frozen
/// increments, both BELOW the fiber turn's unwind boundary (`run_loop`
/// takes `dyn_base` after the install): the fiber's dispatches fold the
/// creation-time layers with its own increments on top, while the
/// driver's later activations — everything live on the shared chain
/// below the barrier — stay masked for the fiber's turn and untouched
/// for the driver's. The guard pops exactly what it pushed on every
/// turn exit (completed, parked, preempted, failed alike), so an
/// interleaved fiber never sees another fiber's base.
pub(crate) struct FiberLayerBase {
    pub(super) pushed: usize,
    pub(super) created: bool,
}

impl Drop for FiberLayerBase {
    fn drop(&mut self) {
        if self.pushed == 0 && !self.created {
            return;
        }
        VM_DYN_FRAMES.with(|slot| {
            let mut slot = slot.borrow_mut();
            if self.pushed > 0
                && let Some((_, state)) = slot.as_ref()
            {
                let mut chain = state.frames.borrow_mut();
                let len = chain.len();
                chain.truncate(len - self.pushed);
            }
            if self.created {
                // The turn minted this chain only to host the base; the
                // turn is over, so the slot goes back to empty.
                *slot = None;
            }
        });
    }
}

pub(crate) fn install_fiber_layer_base(
    engine: &dyn EvalEngine,
    frames: &[crate::zos::layer::LayerFrame],
) -> FiberLayerBase {
    let tag = engine_identity(engine);
    let mut pushed = 0usize;
    let mut created = false;
    VM_DYN_FRAMES.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            // No chain on this thread yet: the turn's run_loop would
            // mint one tagged with this engine — mint it here so the
            // base lands on the chain the loop will claim (Shared).
            *slot = Some((tag, Rc::new(VmDynamicState::new_token())));
            created = true;
        }
        let Some((existing_tag, state)) = slot.as_ref() else {
            return;
        };
        if *existing_tag != tag {
            // A foreign executor's chain is live; the turn will run on a
            // fresh chain (Borrowed claim) and never see the base. Skip
            // the install instead of splicing into a foreign chain.
            return;
        }
        let mut chain = state.frames.borrow_mut();
        // The barrier masks the driver's live layers for the fiber's
        // turn; the frozen increments then stack on the cleared base,
        // and the fiber's own activations stack above them. `owner` is
        // deliberately unreachable (`usize::MAX`), so no `LayerEnd` or
        // unwind below the turn boundary can ever pair with these.
        chain.push(DynFrame::Layer {
            owner: usize::MAX,
            frame: crate::zos::layer::LayerFrame::MaskAll,
        });
        for frame in frames {
            chain.push(DynFrame::Layer {
                owner: usize::MAX,
                frame: frame.clone(),
            });
        }
        pushed = frames.len() + 1;
    });
    FiberLayerBase { pushed, created }
}
