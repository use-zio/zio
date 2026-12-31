use crate::span::Span;
use crate::value::Value;
use im::Vector;
use std::time::Duration;
use thiserror::Error;

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ReaderError {
    #[error("Unexpected EOF")]
    UnexpectedEOF,
    #[error("Unexpected token: {0}")]
    UnexpectedToken(String),
    #[error("unknown dispatch: {0}")]
    UnknownDispatch(String),
    #[error("Map must have even number of elements")]
    OddMapElements,
    #[error("Missing expression after quote")]
    MissingQuoteExpr,
    #[error("Malformed string: {0}")]
    MalformedString(String),
    #[error("integer literal out of 64-bit range: {0}")]
    IntegerOutOfRange(String),
    /// ADR-037: a token that looks like an integer literal but violates
    /// the hex/binary/underscore rules (`_1`, `1_`, `1__0`, `0x`, `0b2`…).
    /// Typed, not a symbol fallback: the token was written as a number.
    #[error("malformed number literal: {0}")]
    MalformedNumber(String),
    /// R-NOTA-09: a keyword must carry a non-empty name — the bare `:`
    /// is a typed refusal, never an empty-name keyword.
    #[error("keyword must have a non-empty name: {0}")]
    EmptyKeyword(String),
    /// ADR-037: a `#|` block comment that never reaches its `|#`. The
    /// reader refuses instead of silently eating the rest of the source.
    #[error("unterminated block comment")]
    UnterminatedBlockComment,
    /// ADR-090: a raw foreign/DSL block (`#tag<…>#`) that reached EOF
    /// without its symmetric closer. Typed, like the unterminated block
    /// comment, so the rest of the source is never silently eaten.
    #[error("unterminated raw foreign block")]
    UnterminatedRawBlock,
    /// ADR-053: the dot of `(a . b)` arrived with no form before it.
    #[error("dotted pair needs at least one form before the dot")]
    NothingBeforeDot,
    /// ADR-053: two forms after the dot — `(a . b c)` is not a pair.
    #[error("only one form may follow the dot of a dotted pair")]
    ExtraFormAfterDot,
    /// ADR-053: a dot inside `[...]` or `{...}` — pairs are paren syntax.
    #[error("a dotted tail is only allowed in a paren list")]
    DottedTailOutsideParenList,
    /// ADR-053: a rational literal with a zero denominator.
    #[error("division by zero in rational literal: {0}")]
    RationalLiteralDivisionByZero(String),
    /// ADR-053: the self-hosted meta evaluator's reader does not know
    /// the dotted-pair / rational / complex literal syntax yet. It
    /// refuses LOUDLY rather than reading `(1 . 2)` as a three-element
    /// list — a silent divergence would be worse than a gap.
    #[error("meta evaluator does not support this syntax yet (ADR-053): {0}")]
    MetaFaceUnsupported(String),
    #[error("nesting deeper than {0} is refused")]
    NestingTooDeep(usize),
    #[error("{error} at line {}, col {}", .span.line, .span.col)]
    Located { error: Box<ReaderError>, span: Span },
}

impl ReaderError {
    pub fn at(self, span: Span) -> Self {
        if self.span().is_some() {
            self
        } else {
            Self::Located {
                error: Box::new(self),
                span,
            }
        }
    }

    pub fn span(&self) -> Option<Span> {
        match self {
            Self::Located { span, .. } => Some(*span),
            _ => None,
        }
    }

    /// The underlying failure, with any location wrapper removed.
    ///
    /// A reader error carries where it happened; the category of what
    /// happened is still the part a caller can act on. Returning the
    /// wrapper as the answer would force every caller to unwrap it, and
    /// matching on the located form instead would mean the category
    /// cannot be compared at all.
    pub fn root_cause(&self) -> ReaderError {
        match self {
            Self::Located { error, .. } => error.root_cause(),
            other => other.clone(),
        }
    }

    pub fn into_eval(self, name: &str) -> EvalError {
        // The location rides the EvalError's span, which its Display
        // prints once; the message carries the bare cause, so a located
        // reader error never reads `… at line 1, col 8 at line 1, col 8`.
        let span = self.span();
        EvalError::custom(format!("parse error in {name}: {}", self.root_cause()))
            .with_opt_span(span)
    }
}

/// Source location context attached to evaluation errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanContext {
    pub span: Option<Span>,
}

impl SpanContext {
    pub const DUMMY: SpanContext = SpanContext { span: None };

    pub fn new(span: Option<Span>) -> Self {
        SpanContext { span }
    }

    pub fn from_span(span: Span) -> Self {
        SpanContext { span: Some(span) }
    }

    /// Return the formatted span location string, empty if no span.
    pub fn location(&self) -> String {
        match &self.span {
            Some(s) => format!(" at line {}, col {}", s.line, s.col),
            None => String::new(),
        }
    }
}

impl From<Option<Span>> for SpanContext {
    fn from(span: Option<Span>) -> Self {
        SpanContext { span }
    }
}

impl std::error::Error for SpanContext {}

impl std::fmt::Display for SpanContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.span {
            Some(s) => write!(f, "at {}:{}", s.line, s.col),
            None => Ok(()),
        }
    }
}

/// The wire shape a projected condition's `:span` slot carries (R-ERR-08/09:
/// 位置归 =:span=): the same map the syntax layer's provenance uses
/// (`:source :start :end :line :col`), with a missing span staying `nil` —
/// the projection never invents a position. The message carries NO location
/// suffix; this map is the only place a catch handler reads one from.
pub(crate) fn condition_span_value(span: Option<Span>) -> Value {
    let Some(span) = span else {
        return Value::Nil;
    };
    let mut map = im::HashMap::new();
    map.insert(
        Value::Keyword("source".into()),
        Value::Integer(span.source_id.0 as i64),
    );
    map.insert(
        Value::Keyword("start".into()),
        Value::Integer(span.start.0 as i64),
    );
    map.insert(
        Value::Keyword("end".into()),
        Value::Integer(span.end.0 as i64),
    );
    map.insert(
        Value::Keyword("line".into()),
        Value::Integer(span.line as i64),
    );
    map.insert(
        Value::Keyword("col".into()),
        Value::Integer(span.col as i64),
    );
    Value::Map(std::sync::Arc::new(map))
}

/// Closed set of the fine-grained S1 handle/effect compiler diagnostics
/// (P1-7) and the ADR-093 §3/§4 declaration-pass diagnostics. The
/// category is part of the typed error envelope, not only a prefix
/// embedded in its message; catch/error objects can therefore expose
/// the exact stable category name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompilerDiagnosticKind {
    InvalidHandleClause,
    DuplicateEffectClause,
    InvalidHandleOption,
    UnsupportedHandleOption,
    InvalidEffectParameters,
    /// ADR-093 §3: a malformed `declare` clause, a clause illegal in
    /// its position, a misplaced or mid-body `declare`, or a body left
    /// without an executable expression after its declares.
    InvalidDeclareClause,
    /// ADR-093 §3.2: the same function (or name) declared with two
    /// different signatures / types / effect sets — never a silent
    /// override.
    DeclareConflict,
    /// ADR-093 §4.3: a call or `perform` inside a body with an explicit
    /// closed `:effects` set whose (open or out-of-set) effects are not
    /// provably covered.
    OpenEffectCall,
    /// ADR-093 §4.1: under `typecheck :strict`, an exported function
    /// without a signature declaration.
    UndeclaredExport,
    /// ADR-012 Stage 2: static type mismatch detected by declaration /
    /// occurrence-typing analysis under `typecheck :strict`.
    TypeMismatch,
}

impl CompilerDiagnosticKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidHandleClause => "invalid-handle-clause",
            Self::DuplicateEffectClause => "duplicate-effect-clause",
            Self::InvalidHandleOption => "invalid-handle-option",
            Self::UnsupportedHandleOption => "unsupported-handle-option",
            Self::InvalidEffectParameters => "invalid-effect-parameters",
            Self::InvalidDeclareClause => "invalid-declare-clause",
            Self::DeclareConflict => "declare-conflict",
            Self::OpenEffectCall => "open-effect-call",
            Self::UndeclaredExport => "undeclared-export",
            Self::TypeMismatch => "type-mismatch",
        }
    }

    /// Stable ADR-013 diagnostic code for compiler diagnostics.
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidHandleClause => "ZIO-E101",
            Self::DuplicateEffectClause => "ZIO-E102",
            Self::InvalidHandleOption => "ZIO-E103",
            Self::UnsupportedHandleOption => "ZIO-E104",
            Self::InvalidEffectParameters => "ZIO-E105",
            Self::InvalidDeclareClause => "ZIO-E106",
            Self::DeclareConflict => "ZIO-E107",
            Self::OpenEffectCall => "ZIO-E108",
            Self::UndeclaredExport => "ZIO-E109",
            Self::TypeMismatch => "ZIO-E110",
        }
    }
}

/// Evaluation errors with optional source location.
/// Display implementation includes span info when available.
#[derive(Debug, Clone, PartialEq)]
pub enum EvalError {
    SymbolNotFound(String, SpanContext),
    /// ADR-062: a name has a definition in this scope, but its initializer
    /// has not completed. Keep the definition site separate from `span`,
    /// which identifies the read that observed the pending binding.
    UninitializedBinding {
        name: String,
        definition_site: Option<Span>,
        span: SpanContext,
    },
    /// ADR-044 Lisp-2: a head-position / `(function x)` resolution found
    /// no function-slot binding AND no value fallback. Same catchable
    /// category as `SymbolNotFound` (`symbol-not-found`), but the message
    /// says what Lisp-2 knows: the name names no function.
    UndefinedFunction(String, SpanContext),
    /// ADR-044: a name was read in VALUE position that only exists in the
    /// function slot (a `defun`). Same `symbol-not-found` catch category;
    /// the message carries the `#'` hint the migration guide points at.
    FunctionHint(String, SpanContext),
    /// ADR-044: `(function x)` / `#'x` on a special-form name. Special
    /// forms are dispatched by name and are not function values, so the
    /// read is a rejection — but the message teaches the introspection
    /// path (`(help 'x)` / `(doc 'x)`) instead of a dead-end miss. Same
    /// `symbol-not-found` catch category as `FunctionHint`.
    SpecialFormHint(String, SpanContext),
    /// ADR-072 strict Lisp-2: a head-position name resolved to no function
    /// binding, while a VALUE binding of the same name exists (a lexical
    /// frame binding, or a non-callable global value). The silent value
    /// fallback is gone; the message says what Lisp-2 knows and teaches
    /// the `call` path. Same `symbol-not-found` catch category as
    /// `FunctionHint` — the mirror error: `FunctionHint` fires when a
    /// VALUE read misses and only the function slot knows the name, this
    /// fires when a HEAD read misses and only the value slots know it.
    HeadValueHint(String, SpanContext),
    /// ADR-081 决定 7: `defmethod` named a target that is not bound at
    /// all. Same catchable category as `SymbolNotFound`
    /// (`symbol-not-found`); the message names the missing generic
    /// function, not a bare symbol.
    GenericFunctionNotFound(String, SpanContext),
    /// ADR-081 决定 7: the `defmethod` target name IS bound, but to
    /// something that is not a generic function (a native, a plain
    /// function, a value). Catchable as `type-error`; the message says
    /// what was found and points at `defgeneric`.
    NotAGenericFunction {
        name: String,
        found: String,
        span: SpanContext,
    },
    /// ADR-043 S1: a `perform` found no dynamic handler clause for its op.
    /// Catchable as `unhandled-effect` (and by `any`); the message names
    /// the effect op.
    UnhandledEffect(String, SpanContext),
    /// S2 普通函数化 (方案 A, #622 裁定): `perform` 作为普通函数值被调用
    /// (`#'perform` / `call` / `apply` 路由) 时, 函数体本身没有 VM 状态,
    /// 于是携带已求值的 op 与实参沿错误通道上抛; 最近的 VM 调用站
    /// (`exec_call` 的帧内 call/apply 分发) 把它转成 `Perform` 指令的
    /// 同一分派机器. Native HOF 回调面 (map/reduce/sort、wind thunk) 捕获
    /// 到它时按 ADR-043 S1 边界拒绝 — 那里的嵌套 run_loop 无法到达
    /// handle exit. 与 `ParkEffect` 同样的装箱纪律 (result_large_err).
    PerformRequest(Box<PerformRequest>),
    /// ADR-088 §3: `resume-with` — the native body has no VM state, so
    /// the request rides the error channel to the nearest VM call site
    /// (the same face `#'perform` uses), which runs the gate stack,
    /// captures the caller's rest as the pending target, and raises the
    /// transfer whose slice carries the thunk. Same boxing discipline as
    /// `PerformRequest` (result_large_err).
    ResumeWithRequest {
        continuation: Box<crate::vm::engine::Continuation>,
        /// ADR-088 §3: the mutually exclusive delivery — the `resume-with`
        /// zero-arg thunk or the UNCONVERTED `throw-to` payload the resume
        /// point's dispatch owns.
        delivery: Box<crate::vm::engine::ResumeDelivery>,
        span: SpanContext,
    },
    /// P0-5 ②: Gate 3 归属诊断 — 续体所属的 run 已退出后的调用. 独立
    /// 类型化类别 (不再是裸 custom), 独立于 ContinuationEscape 例外位.
    EffectContinuationWrongRun {
        detail: String,
        span: SpanContext,
    },
    /// P0-5 ②: Gate 3 归属诊断 — 续体在 fiber A 捕获、在 fiber B (或在
    /// 无 fiber 的顶层) 调用. 同样独立于例外位.
    EffectContinuationWrongFiber {
        captured: String,
        invoked: String,
        span: SpanContext,
    },
    /// P1-7: 编译期细粒度诊断 — 5 类 handle/effect 类别
    /// (`invalid-handle-clause` / `duplicate-effect-clause` /
    /// `invalid-handle-option` / `unsupported-handle-option` /
    /// `invalid-effect-parameters`) 以独立类别上行, 主 span 标非法点,
    /// 可选关联 span 标冲突/首处 (如 duplicate 的第一个 op).
    CompilerDiagnostic {
        category: CompilerDiagnosticKind,
        message: String,
        associated: Option<crate::span::Span>,
        span: SpanContext,
    },
    /// ADR-043 S2: a registered scheduler op with no zio handler — the
    /// fiber PARKS. Freeze semantics (ADR-032): no cleanups run, extents
    /// survive; the driver resumes the delimited slice with the op's
    /// resolution value. Not an error surface: the scheduler driver
    /// converts it before any envelope reports it. The payload is boxed:
    /// the park rides the error channel through every
    /// `Result<_, EvalError>` return in the engine, so the variant must
    /// not tax them with its size (clippy result_large_err).
    ParkEffect(Box<ParkedEffect>),
    /// ADR-067: a `deref` on an undelivered computed future asks the
    /// calling fiber to park until the future delivers. The VM turns
    /// this into a park slice at the native call site (the ADR-079 park
    /// row: own frames drained to `dyn_base`, values `None`, freeze —
    /// no hooks, no collection). Not an error surface: the scheduler
    /// converts it before any envelope reports it. If it reaches a face
    /// that cannot park (the AST evaluator), it surfaces as a typed
    /// rejection instead of hanging.
    FuturePark {
        future: Box<Value>,
        span: SpanContext,
    },
    /// ADR-067: the fiber that computes a future dereferenced that very
    /// future — a typed deadlock (`{:type :deadlock :future <id>}`).
    /// Raised in place of a blocking suspension: the self-deref can
    /// never be delivered, so waiting for it would hang.
    FutureDeadlock {
        future: u64,
        span: SpanContext,
    },
    NotAFunction {
        value: String,
        span: SpanContext,
    },
    WrongArgCount {
        expected: usize,
        got: usize,
        span: SpanContext,
    },
    WrongArgCountMin {
        min: usize,
        got: usize,
        span: SpanContext,
    },
    /// ADR-044 L1 增补注: a function call supplied fewer arguments than the
    /// bound parameters require. Distinct from `WrongArgCountMin` so the
    /// parameter-binding site can carry the typed name the CL lambda-list
    /// contract pins (the generic min-arity error keeps serving native and
    /// macro arity checks).
    MissingRequiredArg {
        min: usize,
        got: usize,
        span: SpanContext,
    },
    WrongArgCountRange {
        min: usize,
        max: usize,
        got: usize,
        span: SpanContext,
    },
    IndexOutOfBounds {
        index: usize,
        length: usize,
        span: SpanContext,
    },
    TypeError {
        expected: &'static str,
        got: String,
        span: SpanContext,
    },
    /// ADR-093 L1: a value failed a first-class type-descriptor check
    /// (`check-type` / `the` / slot `:type` writes). Like `TypeError` but
    /// with a dynamic expected description (the rendered descriptor), so
    /// it cannot reuse the `&'static str` field. Same catch category:
    /// `type-error`.
    TypeCheck {
        expected: String,
        got: String,
        span: SpanContext,
    },
    DivisionByZero {
        span: SpanContext,
    },
    InvalidForm(String, SpanContext),
    MacroError(String, SpanContext),
    RecurNotTail {
        span: SpanContext,
    },
    RecurWithoutLoop {
        span: SpanContext,
    },
    /// The run was cancelled (harness contract §9): a `cancel` request was
    /// delivered before or during the run. Distinct from a program error:
    /// the program did not do anything wrong, and a retry is legitimate.
    Cancelled {
        fuel_spent: u64,
        span: SpanContext,
    },
    /// A scheduler fiber was cancelled while parked (ADR-088 §5.1, ADR-091
    /// §3.3): the cancellation unwind runs the suspended activation's
    /// extents innermost-first. Not a program error and not catchable —
    /// legacy catch tables and restart cases pop past it, conditions never
    /// see it — so a harvested fiber cannot resume past its cancellation.
    FiberCancelled {
        reason: String,
        span: SpanContext,
    },
    /// A cleanup tried to SUSPEND while a cancellation unwind was closing
    /// the suspended activation's extents (ADR-088 §5.1): a park, a
    /// sleep, a yield or a deref of an undelivered future. The freeze
    /// would carry the half-unwound state (the remaining extents
    /// included) out of the unwind machinery inside the error and drop
    /// it, so the suspension is refused AT THE PERFORM POINT — before
    /// any take-down, before any registration. The refusal is a
    /// catchable program error: the cleanup may handle it, and the
    /// unwind keeps closing the remaining extents. Typed, so the
    /// refusal is not a generic failure: `{:type :cleanup-suspension-refused}`.
    CleanupSuspensionRefused {
        op: String,
        span: SpanContext,
    },
    /// A continuation tried to RE-ENTER an exclusive-resource extent
    /// whose resource was already released (ADR-088 §5.1, ADR-091 §2.3):
    /// the extent's `:cleanup :once` discharge already ran, and the
    /// `:reentry :deny` policy refuses the re-entry at the boundary
    /// BEFORE any hook or resource side effect happens — the extent's
    /// `before` hook never runs, the released resource is never touched
    /// again. Typed, so the refusal is not a generic failure:
    /// `{:type :continuation-reentered-released-resource}`.
    ReleasedResourceReentered {
        span: SpanContext,
    },
    /// A resume was attempted on an abortive effect handle (ADR-088 §2 /
    /// R-ERR-09): an `error` delivery's handle, or the legacy
    /// `zio/error` symbol's. The refusal runs at either invoke face
    /// BEFORE anything is captured or consumed — fetching `#'resume`
    /// without invoking it is silent. Typed, so the refusal is not a
    /// generic failure: `{:type :effect-cannot-resume}`.
    EffectCannotResume {
        span: SpanContext,
    },
    /// A `%with-extent` install declared an illegal policy combination
    /// (ADR-088 §5.1: `:cleanup :each-exit` with `:reentry :deny`). The
    /// refusal happens at the open instruction, before the frame is
    /// installed and before the body or any hook runs. Typed, so the
    /// rejection is not a generic failure:
    /// `{:type :invalid-extent-option-combination}`.
    InvalidExtentOptionCombination {
        detail: String,
        span: SpanContext,
    },
    /// A capability-gated host call was refused (harness contract
    /// §10/§12). The launcher did not grant the capability, so the call
    /// never reached the host. `capability` names the missing bit
    /// ("FileRead", "Network", …). Typed, not a generic failure.
    CapabilityDenied {
        capability: String,
        span: SpanContext,
    },
    /// A continuation captured inside a continuation barrier was invoked
    /// after its barrier domain exited (ADR-065 decision 1; ADR-079
    /// §9.3). The unified typed rejection, isomorphic to the capability
    /// denial: `{:type :continuation-barrier :boundary <entry>}`. The
    /// `boundary` field names the host entry that owns the barrier
    /// (`:host-callback` / `:js-callback` / `:py-sidecar` /
    /// `:wasm-export`); the span lands on the CAPTURE point (R-ERR-02).
    ContinuationBarrier {
        boundary: String,
        span: SpanContext,
    },
    /// A condition was signalled and no dynamic handler recovered it
    /// (condition contract §8). Rendered to the session as
    /// `uncaught-condition: <name>` with payload and span attached; the
    /// condition value itself carries name, payload, and its own span.
    Condition {
        condition: Box<Value>,
        span: SpanContext,
    },
    /// Internal control transfer (condition contract §4): a handler
    /// invoked a restart and the request is travelling to the binding
    /// `restart-case`, which catches it and runs the restart body. Never
    /// surfaces as a session error.
    RestartRequested {
        name: Box<str>,
        args: Box<Vector<Value>>,
        span: SpanContext,
    },
    /// Internal control transfer (WP-06, ADR-023): `(k v)` invoked a
    /// continuation. The unwinding walks past handlers and legacy catch
    /// tables, runs the abandoned extents' cleanups, and the chain-owning
    /// `run_loop` resumes the snapshot. Escaping that loop (a finished
    /// run) is translated to a typed error at the owner boundary. Never
    /// surfaces as a session error when the owner is alive.
    ContinuationTransfer {
        continuation: std::rc::Rc<crate::vm::engine::Continuation>,
        value: Box<Value>,
        /// ADR-043 S1: present when the invoked continuation is a
        /// delimited effect slice — the resume caller's continuation,
        /// parked by the owning loop and consumed by `DeliverPending`.
        pending: Option<std::rc::Rc<crate::vm::engine::Continuation>>,
        span: SpanContext,
    },
    /// Host-initiated pause reached its capture checkpoint (WP-06 slice 3,
    /// ADR-032). Not an error surface: the run boundary converts it into
    /// the paused outcome before any envelope reports it. Freezes the
    /// extents — no handler dispatch, no cleanup runs on the way out.
    Paused {
        state: Box<crate::vm::engine::PausedRunState>,
        span: SpanContext,
    },
    /// A cleanup form failed while unwinding for an existing exit cause
    /// (condition contract §5). Both are reported, original first.
    WithCleanupError {
        cause: Box<EvalError>,
        cleanup: Box<EvalError>,
        span: SpanContext,
    },
    /// The run exceeded its wall-clock budget (harness contract §8).
    /// The budget check is at the run boundary in Slice 2, so the
    /// measurement is approximate, never nanosecond-precise.
    TimedOut {
        elapsed_ms: u64,
        fuel_spent: u64,
        span: SpanContext,
    },
    /// A still image (`.zioge`) could not be parsed or restored (harness contract
    /// §14). The image is malformed, from another runtime version, or
    /// demands a native registration the target context lacks.
    LoadError(String, SpanContext),
    /// A write targeted a read-only mount path (ADR-046 I/O 统一模型:
    /// 镜像挂载不可变). Distinct from a missing path and from a
    /// capability denial: the route exists, but no grant makes a mirror
    /// writable. The mirror data view stays readable through the
    /// resource APIs.
    ReadOnlyPath {
        path: String,
        span: SpanContext,
    },
    /// The session workspace byte quota refused a write (ADR-046 会话
    /// 工作区: 可写、限额). Distinct from an arbitrary I/O failure: the
    /// substrate is healthy, the budget is spent. `used` is the table's
    /// total before the refused write, `quota` the configured ceiling.
    QuotaExceeded {
        used: u64,
        quota: u64,
        span: SpanContext,
    },
    /// A text file API met bytes that are not valid UTF-8 (ADR-046 路径
    /// 规范/编码显式). The bytes are refused by name — never lossily
    /// replaced; byte APIs read the same file faithfully.
    EncodingError {
        path: String,
        span: SpanContext,
    },
    /// A CFFI Tier1 contract rejection (ADR-082). The failure is at the
    /// generated C bridge, not in Zio program semantics: an unsupported
    /// declared type, an ownership declaration that cannot be honored,
    /// a use-after-free / double-free of an opaque handle, or a
    /// forbidden cross-thread callback. `kind` is the fixed vocabulary
    /// (`type`, `ownership`, `manifest`, `use-after-free`,
    /// `double-free`, `cross-thread`); Display renders `cffi-{kind}: …`.
    Cffi {
        kind: &'static str,
        message: String,
        span: SpanContext,
    },
    Custom(String, SpanContext),
}

/// The payload of [`EvalError::ParkEffect`] (ADR-043 S2), boxed out of
/// the enum: the park rides the error channel through every
/// `Result<_, EvalError>` return, and the variant's op/deadline/args
/// fields would otherwise push the enum past the large-variant
/// threshold for all of them.
#[derive(Debug, Clone, PartialEq)]
pub struct ParkedEffect {
    pub slice: Box<crate::vm::engine::Continuation>,
    pub op: String,
    /// The wake deadline for timed ops (sleep); None for yield.
    pub deadline: Option<std::time::Instant>,
    pub args: Vector<Value>,
    pub span: SpanContext,
    /// ADR-092 L0: true only for the VM's soft reduction yield. The
    /// driver reads this TYPED flag — never the op string — to tell the
    /// yield from a park, so a user or host label that happens to spell
    /// the internal op name still books an ordinary park.
    pub(crate) reduction_yield: bool,
}

/// ADR-088 §2: the internal delivery mode riding an instance request.
/// `signal` and `error` reuse the ONE instance dispatch (the same
/// selection walk, clause faces, and resume machinery as `perform`) and
/// differ only in this mode, so the request — never the op's spelling —
/// decides the delivery contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMode {
    /// Ordinary `perform`: unmatched falls through the scheduler and the
    /// root-IO consult, then refuses `unhandled-effect`; matched requests
    /// are resumable — even when the instance's class is under the
    /// kernel `Error` root.
    Perform,
    /// `signal`: unmatched delivers `nil` at the signal point and the
    /// dynamic range continues (no scheduler, no consult, no refusal);
    /// matched requests are resumable like `perform`.
    Signal,
    /// `error`: the instance is abortive — a matched request's slice is
    /// recorded non-resumable, so a resume attempt at either invoke face
    /// reports `effect-cannot-resume` (fetching `#'resume` without
    /// invoking it is silent); unmatched propagates the original
    /// instance as a typed error.
    Error,
}

/// The payload of a `perform` invocation through the function slot
/// (`#'perform` / `call` / `apply`, and now the `signal` / `error`
/// instance faces). The nearest VM call site converts it into the same
/// dispatch the `Perform` instruction runs, honoring the delivery mode.
#[derive(Debug, Clone, PartialEq)]
pub struct PerformRequest {
    pub op: Value,
    pub args: Vec<Value>,
    pub span: SpanContext,
    /// ADR-088 §2: the delivery mode above. The root-IO reperform and
    /// the `#'perform` function face both preserve it — the mode rides
    /// the request, so a re-raised instance keeps its delivery contract.
    pub mode: DeliveryMode,
    /// ADR-091 §3.1: set ONLY by the root IO consult's synthetic
    /// re-perform thunk — the trusted internal request telling the
    /// nearest VM call site to mark the freshly installed consult prompt
    /// (`is_root_io_consult`). Ordinary `perform` requests never set it,
    /// so a user prompt can never be mistaken for the consult's.
    pub root_consult: bool,
}

/// Shared tail of every `EvalError::Display` arm that reports a span:
/// format `head`, then the span location suffix. Output is byte-identical
/// to the previous per-arm `write!(f, "…{}", ctx.location())` concatenation
/// (docs/plan/history/audit-remediation.md R7, audit I-6).
fn with_loc(
    f: &mut std::fmt::Formatter<'_>,
    head: std::fmt::Arguments<'_>,
    ctx: &SpanContext,
) -> std::fmt::Result {
    write!(f, "{head}{}", ctx.location())
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use EvalError::*;
        match self {
            SymbolNotFound(s, ctx) => with_loc(f, format_args!("symbol not found: {s}"), ctx),
            UninitializedBinding {
                name,
                definition_site,
                span: ctx,
            } => match definition_site {
                Some(site) => with_loc(
                    f,
                    format_args!(
                        "uninitialized binding: {name} (defined at line {}, col {})",
                        site.line, site.col
                    ),
                    ctx,
                ),
                None => with_loc(f, format_args!("uninitialized binding: {name}"), ctx),
            },
            GenericFunctionNotFound(s, ctx) => {
                with_loc(f, format_args!("generic function not found: {s}"), ctx)
            }
            NotAGenericFunction {
                name,
                found,
                span: ctx,
            } => with_loc(
                f,
                format_args!(
                    "{name} is not a generic function (found {found}); use (defgeneric {name} …) to define one"
                ),
                ctx,
            ),
            UndefinedFunction(s, ctx) => with_loc(f, format_args!("undefined function: {s}"), ctx),
            FunctionHint(s, ctx) => with_loc(
                f,
                format_args!(
                    "unbound variable: {s} ({s} names a function; use #'{s} to reference it)",
                ),
                ctx,
            ),
            SpecialFormHint(s, ctx) => with_loc(
                f,
                format_args!(
                    "{s} is a special form, not a function value; query it with (help '{s}) or (doc '{s})",
                ),
                ctx,
            ),
            HeadValueHint(s, ctx) => with_loc(
                f,
                format_args!(
                    "head '{s}' names no function: a value binding of '{s}' exists — call it explicitly with (call {s} ...)",
                ),
                ctx,
            ),
            UnhandledEffect(op, ctx) => with_loc(f, format_args!("unhandled effect: {op}"), ctx),
            PerformRequest(_) => write!(
                f,
                "internal: perform request escaped the VM call site without a dispatch"
            ),
            ResumeWithRequest { .. } => write!(
                f,
                "internal: resume-with request escaped the VM call site without a dispatch"
            ),
            EffectContinuationWrongRun { detail, span: ctx } => with_loc(
                f,
                format_args!("effect-continuation-wrong-run: {detail}"),
                ctx,
            ),
            EffectContinuationWrongFiber {
                captured,
                invoked,
                span: ctx,
            } => with_loc(
                f,
                format_args!(
                    "effect-continuation-wrong-fiber: continuation captured in {captured} cannot be invoked from {invoked} (ADR-023 L6 ownership)"
                ),
                ctx,
            ),
            CompilerDiagnostic {
                category,
                message,
                associated,
                span: ctx,
            } => match associated {
                Some(site) => write!(
                    f,
                    "{}: {message} (related: line {}, col {}){}",
                    category.as_str(),
                    site.line,
                    site.col,
                    ctx.location()
                ),
                None => with_loc(f, format_args!("{}: {message}", category.as_str()), ctx),
            },
            // Never surfaces: the scheduler driver converts the park
            // before any envelope reports it (ADR-043 S2).
            ParkEffect(..) => write!(f, "fiber parked on a scheduler effect"),
            // ADR-067: the deref park request. Never surfaces from the
            // instruction VM (the VM converts it into a park slice); a
            // face that cannot park reports the rejection.
            FuturePark { .. } => write!(
                f,
                "deref: the future cannot park here (a deref park needs the instruction VM)"
            ),
            // ADR-067: the typed self-deref deadlock.
            FutureDeadlock { future, span: ctx } => with_loc(
                f,
                format_args!("deadlock: future {future} dereferenced from its own fiber"),
                ctx,
            ),
            NotAFunction { value, span: ctx } => {
                with_loc(f, format_args!("not a function: {value}"), ctx)
            }
            WrongArgCount {
                expected,
                got,
                span: ctx,
            } => with_loc(
                f,
                format_args!("wrong argument count: expected {expected}, got {got}"),
                ctx,
            ),
            WrongArgCountMin {
                min,
                got,
                span: ctx,
            } => with_loc(
                f,
                format_args!("wrong argument count: expected at least {min}, got {got}"),
                ctx,
            ),
            MissingRequiredArg {
                min,
                got,
                span: ctx,
            } => with_loc(
                f,
                format_args!("missing-required-arg: expected at least {min}, got {got}"),
                ctx,
            ),
            WrongArgCountRange {
                min,
                max,
                got,
                span: ctx,
            } => with_loc(
                f,
                format_args!("wrong argument count: expected between {min} and {max}, got {got}"),
                ctx,
            ),
            IndexOutOfBounds {
                index,
                length,
                span: ctx,
            } => with_loc(
                f,
                format_args!("index out of bounds: index {index} but length is {length}"),
                ctx,
            ),
            TypeError {
                expected,
                got,
                span: ctx,
            } => with_loc(
                f,
                format_args!("type error: expected {expected}, got {got}"),
                ctx,
            ),
            TypeCheck {
                expected,
                got,
                span: ctx,
            } => with_loc(
                f,
                format_args!("type error: expected {expected}, got {got}"),
                ctx,
            ),
            DivisionByZero { span: ctx } => with_loc(f, format_args!("division by zero"), ctx),
            InvalidForm(msg, ctx) => with_loc(f, format_args!("invalid form: {msg}"), ctx),
            MacroError(msg, ctx) => with_loc(f, format_args!("macro error: {msg}"), ctx),
            RecurNotTail { span: ctx } => {
                with_loc(f, format_args!("recur not in tail position"), ctx)
            }
            RecurWithoutLoop { span: ctx } => {
                with_loc(f, format_args!("recur without loop frame"), ctx)
            }
            Cancelled {
                fuel_spent,
                span: ctx,
            } => with_loc(
                f,
                format_args!("run cancelled after {fuel_spent} evaluation steps"),
                ctx,
            ),
            FiberCancelled { reason, span: ctx } => {
                with_loc(f, format_args!("fiber cancelled: {reason}"), ctx)
            }
            CleanupSuspensionRefused { op, span: ctx } => with_loc(
                f,
                format_args!(
                    "cleanup-suspension-refused: a cleanup cannot suspend during a cancellation unwind ('{op}')"
                ),
                ctx,
            ),
            EffectCannotResume { span: ctx } => with_loc(
                f,
                format_args!(
                    "effect-cannot-resume: this handle is abortive — the request was delivered with the non-resumable mode"
                ),
                ctx,
            ),
            ReleasedResourceReentered { span: ctx } => with_loc(
                f,
                format_args!(
                    "continuation-reentered-released-resource: a continuation tried to re-enter an exclusive resource extent whose resource was already released"
                ),
                ctx,
            ),
            InvalidExtentOptionCombination { detail, span: ctx } => with_loc(
                f,
                format_args!("invalid-extent-option-combination: {detail}"),
                ctx,
            ),
            CapabilityDenied {
                capability,
                span: ctx,
            } => with_loc(f, format_args!("capability-denied: {capability}"), ctx),
            EvalError::ContinuationBarrier {
                boundary,
                span: ctx,
            } => with_loc(f, format_args!("continuation barrier: {boundary}"), ctx),
            EvalError::Cffi {
                kind,
                message,
                span: cffi_span,
            } => with_loc(f, format_args!("cffi-{kind}: {message}"), cffi_span),
            EvalError::Condition {
                condition,
                span: ctx,
            } => {
                write!(f, "uncaught-condition: ")?;
                match &**condition {
                    Value::Condition(c) => {
                        with_loc(f, format_args!("{}", c.name), ctx)?;
                        for p in c.payload.iter() {
                            write!(f, " {p}")?;
                        }
                    }
                    _ => with_loc(
                        f,
                        format_args!("{}", crate::zos::object::value_short(condition)),
                        ctx,
                    )?,
                }
                Ok(())
            }
            EvalError::RestartRequested {
                name, span: ctx, ..
            } => with_loc(f, format_args!("restart: {name}"), ctx),
            EvalError::ContinuationTransfer { span: ctx, .. } => {
                with_loc(f, format_args!("continuation transfer"), ctx)
            }
            EvalError::Paused { span: ctx, .. } => with_loc(f, format_args!("run paused"), ctx),
            EvalError::WithCleanupError { cause, cleanup, .. } => {
                write!(f, "{cause}; during cleanup: {cleanup}")
            }
            TimedOut {
                elapsed_ms,
                fuel_spent,
                span: ctx,
            } => with_loc(
                f,
                format_args!(
                    "run timed out after {elapsed_ms} ms ({fuel_spent} evaluation steps spent)"
                ),
                ctx,
            ),
            LoadError(msg, ctx) => with_loc(f, format_args!("image load error: {msg}"), ctx),
            ReadOnlyPath { path, span: ctx } => with_loc(
                f,
                format_args!("read-only path: {path} (mirror mounts are immutable)"),
                ctx,
            ),
            QuotaExceeded {
                used,
                quota,
                span: ctx,
            } => with_loc(
                f,
                format_args!("workspace byte quota exceeded: {used} bytes in use, quota {quota}"),
                ctx,
            ),
            EncodingError { path, span: ctx } => with_loc(
                f,
                format_args!(
                    "not valid UTF-8: {path} (text APIs refuse non-UTF-8 bytes; read them via the byte APIs)"
                ),
                ctx,
            ),
            Custom(msg, ctx) => with_loc(f, format_args!("{msg}"), ctx),
        }
    }
}

impl std::error::Error for EvalError {}

// ── Convenience constructors (default to Span DUMMY) ────────────

impl EvalError {
    pub fn type_error(expected: &'static str, got: impl AsRef<str>) -> Self {
        EvalError::TypeError {
            expected,
            got: got.as_ref().to_string(),
            span: SpanContext::DUMMY,
        }
    }
    /// ADR-093 L1: dynamic-expected counterpart of [`EvalError::type_error`]
    /// for first-class type descriptors.
    pub fn type_check_error(expected: impl Into<String>, got: impl AsRef<str>) -> Self {
        EvalError::TypeCheck {
            expected: expected.into(),
            got: got.as_ref().to_string(),
            span: SpanContext::DUMMY,
        }
    }

    pub fn symbol_not_found(name: impl Into<String>) -> Self {
        EvalError::SymbolNotFound(name.into(), SpanContext::DUMMY)
    }

    /// ADR-062: distinguish a declared binding whose initializer has not
    /// completed from a name absent from every environment.
    pub fn uninitialized_binding(name: impl Into<String>, definition_site: Option<Span>) -> Self {
        EvalError::UninitializedBinding {
            name: name.into(),
            definition_site,
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-081: `defmethod` named a target that is not bound at all.
    /// Catchable as `symbol-not-found`.
    pub fn generic_function_not_found(name: impl Into<String>) -> Self {
        EvalError::GenericFunctionNotFound(name.into(), SpanContext::DUMMY)
    }

    /// ADR-081: the `defmethod` target is bound, but to something that
    /// is not a generic function. Catchable as `type-error`.
    pub fn not_a_generic_function(name: impl Into<String>, found: impl Into<String>) -> Self {
        EvalError::NotAGenericFunction {
            name: name.into(),
            found: found.into(),
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-044: head / `(function x)` resolution exhausted the function
    /// slot and the value fallback. Catchable as `symbol-not-found`.
    pub fn undefined_function(name: impl Into<String>) -> Self {
        EvalError::UndefinedFunction(name.into(), SpanContext::DUMMY)
    }

    /// ADR-044: value-namespace read of a name that only exists in the
    /// function slot. Catchable as `symbol-not-found`, message carries
    /// the `#'name` hint.
    pub fn function_hint(name: impl Into<String>) -> Self {
        EvalError::FunctionHint(name.into(), SpanContext::DUMMY)
    }

    /// ADR-044: `(function x)` on a special-form name — catchable as
    /// `symbol-not-found`, message points at `(help 'x)` / `(doc 'x)`.
    pub fn special_form_hint(name: impl Into<String>) -> Self {
        EvalError::SpecialFormHint(name.into(), SpanContext::DUMMY)
    }

    /// ADR-072 strict Lisp-2: a head-position name resolved to no function
    /// binding while a value binding of the same name exists. Catchable as
    /// `symbol-not-found`; the message carries the `call` hint.
    pub fn head_value_hint(name: impl Into<String>) -> Self {
        EvalError::HeadValueHint(name.into(), SpanContext::DUMMY)
    }

    pub fn invalid_form(msg: impl Into<String>) -> Self {
        EvalError::InvalidForm(msg.into(), SpanContext::DUMMY)
    }

    pub fn custom(msg: impl Into<String>) -> Self {
        EvalError::Custom(msg.into(), SpanContext::DUMMY)
    }

    pub fn macro_error(msg: impl Into<String>) -> Self {
        EvalError::MacroError(msg.into(), SpanContext::DUMMY)
    }

    pub fn wrong_arg_count(expected: usize, got: usize) -> Self {
        if std::env::var_os("ZIO_PROBE_ARITY").is_some() {
            eprintln!(
                "[arity] expected {expected} got {got}\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        }
        EvalError::WrongArgCount {
            expected,
            got,
            span: SpanContext::DUMMY,
        }
    }

    pub fn wrong_arg_count_min(min: usize, got: usize) -> Self {
        EvalError::WrongArgCountMin {
            min,
            got,
            span: SpanContext::DUMMY,
        }
    }

    pub fn missing_required_arg(min: usize, got: usize) -> Self {
        EvalError::MissingRequiredArg {
            min,
            got,
            span: SpanContext::DUMMY,
        }
    }

    pub fn wrong_arg_count_range(min: usize, max: usize, got: usize) -> Self {
        EvalError::WrongArgCountRange {
            min,
            max,
            got,
            span: SpanContext::DUMMY,
        }
    }

    pub fn index_out_of_bounds(index: usize, length: usize) -> Self {
        EvalError::IndexOutOfBounds {
            index,
            length,
            span: SpanContext::DUMMY,
        }
    }

    pub fn not_a_function(value: impl Into<String>) -> Self {
        EvalError::NotAFunction {
            value: value.into(),
            span: SpanContext::DUMMY,
        }
    }

    pub fn division_by_zero() -> Self {
        EvalError::DivisionByZero {
            span: SpanContext::DUMMY,
        }
    }

    pub fn recur_not_tail() -> Self {
        EvalError::RecurNotTail {
            span: SpanContext::DUMMY,
        }
    }

    /// The host's step budget ran out. Distinct from a program error: the
    /// program did not do anything wrong, it just did not stop, and a
    /// caller that retries with a bigger budget should not be told the
    /// source is broken.
    pub fn step_limit_exhausted(spent: u64) -> Self {
        EvalError::Custom(
            format!("step limit exhausted after {spent} evaluation steps"),
            SpanContext::DUMMY,
        )
    }

    /// The host's recursion budget ran out. Like
    /// [`EvalError::step_limit_exhausted`], this is a budget fact, not a
    /// program defect: the same source may succeed under a higher
    /// ceiling. A native stack abort would have killed the process —
    /// this error is the structured alternative.
    pub fn stack_depth_exhausted(depth: u64, ceiling: u64) -> Self {
        EvalError::Custom(
            format!("execution stopped: call depth {depth} reached the depth ceiling of {ceiling}"),
            SpanContext::DUMMY,
        )
    }

    pub fn recur_without_loop() -> Self {
        EvalError::RecurWithoutLoop {
            span: SpanContext::DUMMY,
        }
    }

    /// A cancel request was delivered for this run (harness contract §9).
    /// `fuel_spent` records how much of the budget the run consumed.
    pub fn cancelled(fuel_spent: u64) -> Self {
        EvalError::Cancelled {
            fuel_spent,
            span: SpanContext::DUMMY,
        }
    }
    /// A parked scheduler fiber was cancelled (ADR-088 §5.1): the
    /// cancellation unwind delivers this error through the suspended
    /// activation's extents.
    pub fn fiber_cancelled(reason: impl Into<String>) -> Self {
        EvalError::FiberCancelled {
            reason: reason.into(),
            span: SpanContext::DUMMY,
        }
    }
    /// A cleanup tried to suspend during a cancellation unwind (ADR-088
    /// §5.1): the suspension is refused at the perform point, before any
    /// take-down. `op` names the refused op.
    pub fn cleanup_suspension_refused(op: &str) -> Self {
        EvalError::CleanupSuspensionRefused {
            op: op.to_string(),
            span: SpanContext::DUMMY,
        }
    }

    /// A resume was attempted on an abortive effect handle (ADR-088 §2 /
    /// R-ERR-09). The refusal happens at either invoke face, before any
    /// capture consumption.
    pub fn effect_cannot_resume() -> Self {
        EvalError::EffectCannotResume {
            span: SpanContext::DUMMY,
        }
    }

    /// A continuation tried to re-enter an exclusive-resource extent
    /// whose resource was already released (ADR-088 §5.1, ADR-091 §2.3).
    /// The refusal happens at the boundary, before any hook runs.
    pub fn released_resource_reentered() -> Self {
        EvalError::ReleasedResourceReentered {
            span: SpanContext::DUMMY,
        }
    }

    /// A `%with-extent` install declared an illegal policy combination
    /// (ADR-088 §5.1): `:cleanup :each-exit` with `:reentry :deny`. The
    /// refusal happens at the open instruction, before install.
    pub fn invalid_extent_option_combination(detail: impl Into<String>) -> Self {
        EvalError::InvalidExtentOptionCombination {
            detail: detail.into(),
            span: SpanContext::DUMMY,
        }
    }

    /// A capability-gated host call was refused (harness contract
    /// §10/§12). `cap` names the missing bit, e.g. "FileRead".
    pub fn capability_denied(cap: &str) -> Self {
        EvalError::CapabilityDenied {
            capability: cap.to_string(),
            span: SpanContext::DUMMY,
        }
    }

    /// A continuation escaped its barrier domain (ADR-065 decision 1;
    /// ADR-079 §9.3). `boundary` is the host entry keyword
    /// (`:host-callback`, `:js-callback`, `:py-sidecar`, `:wasm-export`,
    /// `:c-callback`); `span` is the capture point, attached by the
    /// caller.
    pub fn continuation_barrier(boundary: &str, span: SpanContext) -> Self {
        EvalError::ContinuationBarrier {
            boundary: boundary.to_string(),
            span,
        }
    }

    /// A CFFI Tier1 rejection (ADR-082). `kind` is the fixed vocabulary
    /// (`type`, `ownership`, `manifest`, `use-after-free`,
    /// `double-free`, `cross-thread`); Display renders `cffi-{kind}: …`.
    pub fn cffi(kind: &'static str, message: impl Into<String>) -> Self {
        EvalError::Cffi {
            kind,
            message: message.into(),
            span: SpanContext::DUMMY,
        }
    }

    /// A condition was signalled and no dynamic handler recovered it.
    /// `condition` must be a `Value::Condition`; its own span seeds the
    /// error's source context.
    pub fn condition(condition: Value) -> Self {
        let span = match &condition {
            Value::Condition(c) => c
                .span
                .map(SpanContext::from_span)
                .unwrap_or(SpanContext::DUMMY),
            _ => SpanContext::DUMMY,
        };
        EvalError::Condition {
            condition: Box::new(condition),
            span,
        }
    }

    /// Internal control transfer for a continuation invoke (WP-06).
    pub(crate) fn continuation_transfer(
        continuation: impl Into<std::rc::Rc<crate::vm::engine::Continuation>>,
        value: Value,
    ) -> Self {
        EvalError::ContinuationTransfer {
            continuation: continuation.into(),
            value: Box::new(value),
            pending: None,
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-043 S1: a delimited-slice invoke carries the caller's
    /// continuation as the pending resume target — `DeliverPending`
    /// transfers the slice's body value into it (call-style resume).
    pub(crate) fn continuation_transfer_pending(
        continuation: impl Into<std::rc::Rc<crate::vm::engine::Continuation>>,
        value: Value,
        pending: impl Into<std::rc::Rc<crate::vm::engine::Continuation>>,
    ) -> Self {
        EvalError::ContinuationTransfer {
            continuation: continuation.into(),
            value: Box::new(value),
            pending: Some(pending.into()),
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-088 §3: `resume-with` — the native raises the evaluated thunk
    /// with its target continuation; the nearest VM call site converts
    /// it into the gated transfer (the same conversion face as
    /// `PerformRequest`).
    pub(crate) fn resume_with_request(
        continuation: crate::vm::engine::Continuation,
        thunk: Value,
    ) -> Self {
        EvalError::ResumeWithRequest {
            continuation: Box::new(continuation),
            delivery: Box::new(crate::vm::engine::ResumeDelivery::Thunk(thunk)),
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-088 §3: `throw-to` — the thrown value rides the same request
    /// channel UNCONVERTED; the resume point's dispatch owns the
    /// `do_error_fn` conversion (legacy message → custom, kernel Error
    /// instance → the ONE class dispatch with the abortive mode,
    /// non-Error kernel-Effect instance → typed refusal).
    pub(crate) fn throw_to_request(
        continuation: crate::vm::engine::Continuation,
        thrown: Value,
    ) -> Self {
        EvalError::ResumeWithRequest {
            continuation: Box::new(continuation),
            delivery: Box::new(crate::vm::engine::ResumeDelivery::Throw(thrown)),
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-043 S1: no dynamic handler clause matched the performed op.
    /// Raised from the VM dispatch arm, which carries no span context —
    /// the same convention as the other exec-arm refusals.
    pub(crate) fn unhandled_effect(op: &str) -> Self {
        EvalError::UnhandledEffect(op.to_string(), SpanContext::DUMMY)
    }

    /// ADR-043 S2: park the fiber on a scheduler-resolved op. Freeze
    /// semantics — the unwind must not run cleanups.
    pub(crate) fn park_effect(
        slice: crate::vm::engine::Continuation,
        op: String,
        deadline: Option<std::time::Instant>,
        args: Vector<Value>,
    ) -> Self {
        EvalError::ParkEffect(Box::new(ParkedEffect {
            slice: Box::new(slice),
            op,
            deadline,
            args,
            span: SpanContext::DUMMY,
            reduction_yield: false,
        }))
    }

    /// ADR-092 L0: the VM's soft reduction yield at a safe point (a
    /// function call or a loop back edge). NOT a user park: the op is
    /// never registered, so a user `perform` of any same-named label
    /// still raises UnhandledEffect (or books a true park), and the
    /// driver tells the yield from a park by this typed flag alone.
    /// Freeze semantics — no handler dispatch, no cleanup, no wind.
    pub(crate) fn reduction_yield(slice: crate::vm::engine::Continuation) -> Self {
        EvalError::ParkEffect(Box::new(ParkedEffect {
            slice: Box::new(slice),
            op: String::new(),
            deadline: None,
            args: Vector::new(),
            span: SpanContext::DUMMY,
            reduction_yield: true,
        }))
    }
    /// Internal control transfer for a host pause (WP-06 slice 3).
    pub(crate) fn paused(state: crate::vm::engine::PausedRunState) -> Self {
        EvalError::Paused {
            state: Box::new(state),
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-067: ask the calling fiber to park until the future delivers.
    /// The VM converts this into a park slice at the native call site.
    pub(crate) fn future_park(future: Value) -> Self {
        EvalError::FuturePark {
            future: Box::new(future),
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-067: the typed self-deref deadlock — the future's own fiber
    /// dereferenced the future it is computing.
    pub(crate) fn future_deadlock(future: u64) -> Self {
        EvalError::FutureDeadlock {
            future,
            span: SpanContext::DUMMY,
        }
    }

    /// Internal control transfer for a restart invocation (contract §4).
    pub fn restart_requested(name: impl Into<String>, args: Vector<Value>) -> Self {
        EvalError::RestartRequested {
            name: name.into().into_boxed_str(),
            args: Box::new(args),
            span: SpanContext::DUMMY,
        }
    }

    /// The source context attached to this error, wherever it lives in
    /// the variant. Used to carry the primary cause's location forward
    /// when chaining a cleanup failure.
    pub fn span_context(&self) -> &SpanContext {
        use EvalError::*;
        match self {
            SymbolNotFound(_, c)
            | GenericFunctionNotFound(_, c)
            | UndefinedFunction(_, c)
            | FunctionHint(_, c)
            | HeadValueHint(_, c)
            | SpecialFormHint(_, c)
            | UnhandledEffect(_, c)
            | InvalidForm(_, c)
            | MacroError(_, c)
            | LoadError(_, c)
            | Custom(_, c) => c,
            UninitializedBinding { span, .. } => span,
            NotAGenericFunction { span, .. } => span,
            ParkEffect(p) => &p.span,
            NotAFunction { span, .. }
            | WrongArgCount { span, .. }
            | WrongArgCountMin { span, .. }
            | MissingRequiredArg { span, .. }
            | WrongArgCountRange { span, .. }
            | IndexOutOfBounds { span, .. }
            | TypeError { span, .. }
            | TypeCheck { span, .. }
            | DivisionByZero { span }
            | RecurNotTail { span }
            | RecurWithoutLoop { span }
            | Cancelled { span, .. }
            | FiberCancelled { span, .. }
            | CleanupSuspensionRefused { span, .. }
            | EffectCannotResume { span }
            | ReleasedResourceReentered { span, .. }
            | InvalidExtentOptionCombination { span, .. }
            | CapabilityDenied { span, .. }
            | ContinuationBarrier { span, .. }
            | TimedOut { span, .. }
            | Condition { span, .. }
            | RestartRequested { span, .. }
            | WithCleanupError { span, .. }
            | ContinuationTransfer { span, .. }
            | Paused { span, .. }
            | ReadOnlyPath { span, .. }
            | QuotaExceeded { span, .. }
            | EncodingError { span, .. }
            | Cffi { span, .. } => span,
            FuturePark { span, .. } | FutureDeadlock { span, .. } => span,
            PerformRequest(p) => &p.span,
            ResumeWithRequest { span, .. } => span,
            EffectContinuationWrongRun { span, .. }
            | EffectContinuationWrongFiber { span, .. }
            | CompilerDiagnostic { span, .. } => span,
        }
    }

    /// Whether this error may enter a LANGUAGE capture at all (ADR-087
    /// 决定 2 / R-ERR-09). The closed excluded set is exactly the errors
    /// that are NOT program failures riding the error channel to a
    /// language-visible face:
    ///
    /// - internal control transfers (`RestartRequested`,
    ///   `ContinuationTransfer`, `PerformRequest`, `ResumeWithRequest`) —
    ///   the VM's own dispatch machinery consumes these; intercepting
    ///   one would swallow a transfer in flight;
    /// - termination envelopes (`Cancelled`, `FiberCancelled`) — the
    ///   program did nothing wrong; catch tables and restart cases pop
    ///   past them by contract;
    /// - pauses (`Paused`, `ParkEffect`, `FuturePark`) — suspension
    ///   requests, not errors: no cleanup runs, no handler fires;
    /// - budgets (`TimedOut`) and the harness boundary (`LoadError`,
    ///   which surfaces before any program code can catch anything).
    ///
    /// A caller that projects with [`EvalError::condition_message`] /
    /// `zos::class::project_error_condition` keeps the original
    /// `EvalError` for every `false` here — legacy report surfaces and
    /// unmatched-display still render it through `Display`.
    pub(crate) fn is_language_catchable(&self) -> bool {
        !matches!(
            self,
            Self::RestartRequested { .. }
                | Self::ContinuationTransfer { .. }
                | Self::PerformRequest(_)
                | Self::ResumeWithRequest { .. }
                | Self::Cancelled { .. }
                | Self::FiberCancelled { .. }
                | Self::Paused { .. }
                | Self::ParkEffect(_)
                | Self::FuturePark { .. }
                | Self::TimedOut { .. }
                | Self::LoadError(..)
        )
    }

    /// The plain-text condition message a projected condition instance
    /// carries in its `:message` slot (ADR-087 决定 2 / R-ERR-08: the
    /// message is 纯文本 — no debug quotes on a message string, and the
    /// ` at line X, col Y` location suffix belongs to `:span`, not to
    /// the message).
    ///
    /// The original `EvalError` is never altered: legacy report surfaces
    /// and the unmatched-catch display keep rendering it through
    /// `Display`, which still appends the location.
    pub(crate) fn condition_message(&self) -> String {
        // The uncaught-condition face keeps its structured data apart:
        // the NAME is the message (the payload list rides `:data`), and
        // a real kernel `Error` instance projects as itself — the
        // short rendering here only serves diagnostics.
        if let Self::Condition { condition, .. } = self {
            return match &**condition {
                Value::Condition(legacy) => legacy.name.clone(),
                other => crate::zos::object::value_short(other),
            };
        }
        let text = self.to_string();
        let location = self.span_context().location();
        if location.is_empty() {
            return text;
        }
        // Every `with_loc` arm ends Display's output with exactly the
        // suffix `SpanContext::location` renders from the same span, so
        // stripping it recovers the message body verbatim; an arm that
        // did not append it (e.g. the folded-cleanup Display) fails the
        // strip and keeps its full text.
        match text.strip_suffix(&location) {
            Some(body) => body.to_string(),
            None => text,
        }
    }

    /// The run exceeded its wall-clock budget (harness contract §8).
    pub fn timed_out(elapsed: Duration, fuel_spent: u64) -> Self {
        EvalError::TimedOut {
            elapsed_ms: elapsed.as_millis() as u64,
            fuel_spent,
            span: SpanContext::DUMMY,
        }
    }

    /// A still image (`.zioge`) could not be parsed or restored (harness contract
    /// §14).
    pub fn load_error(msg: impl Into<String>) -> Self {
        EvalError::LoadError(msg.into(), SpanContext::DUMMY)
    }

    /// An I/O failure at the host boundary (e.g. reading an image file).
    /// The message carries the detail; the type is generic `Custom`.
    pub fn io_failure(msg: impl Into<String>) -> Self {
        EvalError::Custom(format!("io failure: {}", msg.into()), SpanContext::DUMMY)
    }

    /// A write routed to a read-only mount (ADR-046). Typed, so callers
    /// distinguish it from a missing path without string matching.
    pub fn read_only_path(path: impl Into<String>) -> Self {
        EvalError::ReadOnlyPath {
            path: path.into(),
            span: SpanContext::DUMMY,
        }
    }

    /// The workspace byte quota refused a write (ADR-046 会话工作区).
    /// Typed for the same reason.
    pub fn quota_exceeded(used: u64, quota: u64) -> Self {
        EvalError::QuotaExceeded {
            used,
            quota,
            span: SpanContext::DUMMY,
        }
    }

    /// Bytes that are not valid UTF-8 met a text API (ADR-046). Typed:
    /// the refusal is the contract, not a lossy replacement.
    pub fn encoding_error(path: impl Into<String>) -> Self {
        EvalError::EncodingError {
            path: path.into(),
            span: SpanContext::DUMMY,
        }
    }

    /// Attach a source location to this error.
    pub fn with_span(self, span: Span) -> Self {
        let ctx = SpanContext { span: Some(span) };
        match self {
            Self::SymbolNotFound(s, _) => Self::SymbolNotFound(s, ctx),
            Self::GenericFunctionNotFound(s, _) => Self::GenericFunctionNotFound(s, ctx),
            Self::NotAGenericFunction { name, found, .. } => Self::NotAGenericFunction {
                name,
                found,
                span: ctx,
            },
            Self::UninitializedBinding {
                name,
                definition_site,
                ..
            } => Self::UninitializedBinding {
                name,
                definition_site,
                span: ctx,
            },
            Self::UndefinedFunction(s, _) => Self::UndefinedFunction(s, ctx),
            Self::FunctionHint(s, _) => Self::FunctionHint(s, ctx),
            Self::HeadValueHint(s, _) => Self::HeadValueHint(s, ctx),
            Self::SpecialFormHint(s, _) => Self::SpecialFormHint(s, ctx),
            Self::UnhandledEffect(s, _) => Self::UnhandledEffect(s, ctx),
            Self::ParkEffect(_) => {
                // A park crosses no user-visible span boundary; the driver
                // rebuilds the fiber from the snapshot. Keep the frozen
                // shape verbatim.
                self
            }
            // ADR-067: the deref park request is a freeze too — the VM
            // rebuilds the fiber from the captured call site.
            Self::FuturePark { .. } => self,
            Self::FutureDeadlock { future, .. } => Self::FutureDeadlock { future, span: ctx },
            Self::PerformRequest(_) => {
                // Internal channel: the nearest VM call site converts it
                // before any user-visible surface. No span re-dress.
                self
            }
            Self::ResumeWithRequest { .. } => {
                // Internal channel: the nearest VM call site converts it
                // before any user-visible surface. No span re-dress.
                self
            }
            Self::EffectCannotResume { .. } => self,
            Self::EffectContinuationWrongRun { detail, .. } => {
                Self::EffectContinuationWrongRun { detail, span: ctx }
            }
            Self::EffectContinuationWrongFiber {
                captured, invoked, ..
            } => Self::EffectContinuationWrongFiber {
                captured,
                invoked,
                span: ctx,
            },
            Self::CompilerDiagnostic {
                category,
                message,
                associated,
                ..
            } => Self::CompilerDiagnostic {
                category,
                message,
                associated,
                span: ctx,
            },
            Self::NotAFunction { value, .. } => Self::NotAFunction { value, span: ctx },
            Self::WrongArgCount { expected, got, .. } => Self::WrongArgCount {
                expected,
                got,
                span: ctx,
            },
            Self::WrongArgCountMin { min, got, .. } => Self::WrongArgCountMin {
                min,
                got,
                span: ctx,
            },
            Self::MissingRequiredArg { min, got, .. } => Self::MissingRequiredArg {
                min,
                got,
                span: ctx,
            },
            Self::WrongArgCountRange { min, max, got, .. } => Self::WrongArgCountRange {
                min,
                max,
                got,
                span: ctx,
            },
            Self::IndexOutOfBounds { index, length, .. } => Self::IndexOutOfBounds {
                index,
                length,
                span: ctx,
            },
            Self::TypeError { expected, got, .. } => Self::TypeError {
                expected,
                got,
                span: ctx,
            },
            Self::TypeCheck { expected, got, .. } => Self::TypeCheck {
                expected,
                got,
                span: ctx,
            },
            Self::DivisionByZero { .. } => Self::DivisionByZero { span: ctx },
            Self::InvalidForm(s, _) => Self::InvalidForm(s, ctx),
            Self::MacroError(s, _) => Self::MacroError(s, ctx),
            Self::RecurNotTail { .. } => Self::RecurNotTail { span: ctx },
            Self::RecurWithoutLoop { .. } => Self::RecurWithoutLoop { span: ctx },
            Self::Cancelled { fuel_spent, .. } => Self::Cancelled {
                fuel_spent,
                span: ctx,
            },
            Self::FiberCancelled { reason, .. } => Self::FiberCancelled { reason, span: ctx },
            Self::CleanupSuspensionRefused { op, .. } => {
                Self::CleanupSuspensionRefused { op, span: ctx }
            }
            Self::ReleasedResourceReentered { .. } => Self::ReleasedResourceReentered { span: ctx },
            Self::InvalidExtentOptionCombination { detail, .. } => {
                Self::InvalidExtentOptionCombination { detail, span: ctx }
            }
            Self::CapabilityDenied { capability, .. } => Self::CapabilityDenied {
                capability,
                span: ctx,
            },
            Self::ContinuationBarrier { boundary, .. } => Self::ContinuationBarrier {
                boundary,
                span: ctx,
            },
            Self::Condition { condition, .. } => Self::Condition {
                condition,
                span: ctx,
            },
            Self::RestartRequested { name, args, .. } => Self::RestartRequested {
                name,
                args,
                span: ctx,
            },
            Self::ContinuationTransfer {
                continuation,
                value,
                pending,
                ..
            } => Self::ContinuationTransfer {
                continuation,
                value,
                pending,
                span: ctx,
            },
            Self::Paused { state, .. } => Self::Paused { state, span: ctx },
            Self::WithCleanupError { cause, cleanup, .. } => Self::WithCleanupError {
                cause,
                cleanup,
                span: ctx,
            },
            Self::TimedOut {
                elapsed_ms,
                fuel_spent,
                ..
            } => Self::TimedOut {
                elapsed_ms,
                fuel_spent,
                span: ctx,
            },
            Self::LoadError(s, _) => Self::LoadError(s, ctx),
            Self::ReadOnlyPath { path, .. } => Self::ReadOnlyPath { path, span: ctx },
            Self::QuotaExceeded { used, quota, .. } => Self::QuotaExceeded {
                used,
                quota,
                span: ctx,
            },
            Self::EncodingError { path, .. } => Self::EncodingError { path, span: ctx },
            Self::Cffi { kind, message, .. } => Self::Cffi {
                kind,
                message,
                span: ctx,
            },
            Self::Custom(s, _) => Self::Custom(s, ctx),
        }
    }

    /// Attach an optional source location (no-op if None).
    pub fn with_opt_span(self, span: Option<Span>) -> Self {
        match span {
            Some(s) => self.with_span(s),
            None => self,
        }
    }

    /// P1-7: set both the main and the associated (conflict/first
    /// occurrence) span. The associated span only exists on
    /// [`EvalError::CompilerDiagnostic`]; other categories keep their
    /// shape and just take the main span.
    pub fn with_opt_span_and_associated(
        self,
        span: Option<Span>,
        associated: Option<Span>,
    ) -> Self {
        let dressed = self.with_opt_span(span);
        match (dressed, associated) {
            (
                Self::CompilerDiagnostic {
                    category,
                    message,
                    span,
                    ..
                },
                Some(site),
            ) => Self::CompilerDiagnostic {
                category,
                message,
                associated: Some(site),
                span,
            },
            (other, _) => other,
        }
    }

    /// Supply an enclosing location only when the raising expression has none.
    pub fn with_fallback_span(self, span: Option<Span>) -> Self {
        let context = match &self {
            Self::SymbolNotFound(_, context)
            | Self::GenericFunctionNotFound(_, context)
            | Self::UndefinedFunction(_, context)
            | Self::FunctionHint(_, context)
            | Self::HeadValueHint(_, context)
            | Self::SpecialFormHint(_, context)
            | Self::UnhandledEffect(_, context)
            | Self::InvalidForm(_, context)
            | Self::MacroError(_, context)
            | Self::Custom(_, context) => context,
            Self::UninitializedBinding { span, .. } => span,
            Self::NotAGenericFunction { span, .. } => span,
            Self::ParkEffect(p) => &p.span,
            Self::NotAFunction { span, .. }
            | Self::WrongArgCount { span, .. }
            | Self::WrongArgCountMin { span, .. }
            | Self::MissingRequiredArg { span, .. }
            | Self::WrongArgCountRange { span, .. }
            | Self::IndexOutOfBounds { span, .. }
            | Self::TypeError { span, .. }
            | Self::TypeCheck { span, .. }
            | Self::DivisionByZero { span }
            | Self::RecurNotTail { span }
            | Self::RecurWithoutLoop { span }
            | Self::Cancelled { span, .. }
            | Self::FiberCancelled { span, .. }
            | Self::CleanupSuspensionRefused { span, .. }
            | Self::ReleasedResourceReentered { span, .. }
            | Self::InvalidExtentOptionCombination { span, .. }
            | Self::CapabilityDenied { span, .. }
            | Self::ContinuationBarrier { span, .. }
            | Self::TimedOut { span, .. }
            | Self::LoadError(_, span)
            | Self::Condition { span, .. }
            | Self::RestartRequested { span, .. }
            | Self::WithCleanupError { span, .. }
            | Self::ContinuationTransfer { span, .. }
            | Self::Paused { span, .. }
            | Self::ReadOnlyPath { span, .. }
            | Self::QuotaExceeded { span, .. }
            | Self::EncodingError { span, .. }
            | Self::Cffi { span, .. }
            | Self::EffectCannotResume { span } => span,
            Self::FuturePark { span, .. } | Self::FutureDeadlock { span, .. } => span,
            Self::PerformRequest(p) => &p.span,
            Self::ResumeWithRequest { span, .. } => span,
            Self::EffectContinuationWrongRun { span, .. }
            | Self::EffectContinuationWrongFiber { span, .. }
            | Self::CompilerDiagnostic { span, .. } => span,
        };
        if context.span.is_none() {
            self.with_opt_span(span)
        } else {
            self
        }
    }
}

impl EvalError {
    /// Stable ADR-013 machine-readable diagnostic error code.
    pub fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::SymbolNotFound(_, _)
            | Self::UndefinedFunction(_, _)
            | Self::GenericFunctionNotFound(_, _) => "ZIO-E001",
            Self::FunctionHint(_, _) | Self::HeadValueHint(_, _) | Self::SpecialFormHint(_, _) => {
                "ZIO-E002"
            }
            Self::UninitializedBinding { .. } => "ZIO-E003",
            Self::InvalidForm(_, _) => "ZIO-E004",
            Self::MacroError(_, _) => "ZIO-E005",
            Self::TypeError { .. }
            | Self::TypeCheck { .. }
            | Self::NotAFunction { .. }
            | Self::NotAGenericFunction { .. } => "ZIO-E006",
            Self::WrongArgCount { .. }
            | Self::WrongArgCountMin { .. }
            | Self::MissingRequiredArg { .. }
            | Self::WrongArgCountRange { .. } => "ZIO-E007",
            Self::IndexOutOfBounds { .. } | Self::DivisionByZero { .. } => "ZIO-E008",
            Self::RecurNotTail { .. } | Self::RecurWithoutLoop { .. } => "ZIO-E009",
            Self::UnhandledEffect(_, _)
            | Self::EffectCannotResume { .. }
            | Self::ContinuationBarrier { .. }
            | Self::EffectContinuationWrongRun { .. }
            | Self::EffectContinuationWrongFiber { .. }
            | Self::CleanupSuspensionRefused { .. }
            | Self::ReleasedResourceReentered { .. }
            | Self::InvalidExtentOptionCombination { .. } => "ZIO-E010",
            Self::CapabilityDenied { .. }
            | Self::ReadOnlyPath { .. }
            | Self::QuotaExceeded { .. } => "ZIO-E011",
            Self::LoadError(_, _) | Self::EncodingError { .. } => "ZIO-E012",
            Self::Cancelled { .. }
            | Self::FiberCancelled { .. }
            | Self::TimedOut { .. }
            | Self::FutureDeadlock { .. } => "ZIO-E013",
            Self::Condition { .. } => "ZIO-E014",
            Self::Cffi { .. } => "ZIO-E015",
            Self::CompilerDiagnostic { category, .. } => category.code(),
            _ => "ZIO-E999",
        }
    }

    /// Stable ADR-013 machine-readable diagnostic category slug.
    pub fn diagnostic_category(&self) -> &'static str {
        match self {
            Self::SymbolNotFound(_, _)
            | Self::UndefinedFunction(_, _)
            | Self::GenericFunctionNotFound(_, _) => "symbol-not-found",
            Self::FunctionHint(_, _) | Self::HeadValueHint(_, _) | Self::SpecialFormHint(_, _) => {
                "lisp2-namespace-hint"
            }
            Self::UninitializedBinding { .. } => "uninitialized-binding",
            Self::InvalidForm(_, _) => "invalid-form",
            Self::MacroError(_, _) => "macro-error",
            Self::TypeError { .. } | Self::TypeCheck { .. } => "type-error",
            Self::NotAFunction { .. } => "not-a-function",
            Self::NotAGenericFunction { .. } => "not-a-generic-function",
            Self::WrongArgCount { .. }
            | Self::WrongArgCountMin { .. }
            | Self::MissingRequiredArg { .. }
            | Self::WrongArgCountRange { .. } => "wrong-arg-count",
            Self::IndexOutOfBounds { .. } => "index-out-of-bounds",
            Self::DivisionByZero { .. } => "division-by-zero",
            Self::RecurNotTail { .. } => "recur-not-tail",
            Self::RecurWithoutLoop { .. } => "recur-without-loop",
            Self::UnhandledEffect(_, _) => "unhandled-effect",
            Self::EffectCannotResume { .. } => "effect-cannot-resume",
            Self::ContinuationBarrier { .. } => "continuation-barrier",
            Self::EffectContinuationWrongRun { .. } | Self::EffectContinuationWrongFiber { .. } => {
                "effect-continuation-mismatch"
            }
            Self::CleanupSuspensionRefused { .. } => "cleanup-suspension-refused",
            Self::ReleasedResourceReentered { .. } => "released-resource-reentered",
            Self::InvalidExtentOptionCombination { .. } => "invalid-extent-option",
            Self::CapabilityDenied { .. } => "capability-denied",
            Self::ReadOnlyPath { .. } => "read-only-path",
            Self::QuotaExceeded { .. } => "quota-exceeded",
            Self::LoadError(_, _) => "load-error",
            Self::EncodingError { .. } => "encoding-error",
            Self::Cancelled { .. } | Self::FiberCancelled { .. } => "cancelled",
            Self::TimedOut { .. } => "timed-out",
            Self::FutureDeadlock { .. } => "future-deadlock",
            Self::Condition { .. } => "condition",
            Self::Cffi { .. } => "cffi-error",
            Self::CompilerDiagnostic { category, .. } => category.as_str(),
            _ => "runtime-error",
        }
    }

    /// Optional ADR-013 actionable repair hint for IDEs and AI coding tools.
    pub fn diagnostic_hint(&self) -> Option<String> {
        match self {
            Self::FunctionHint(name, _) => Some(format!(
                "use #'{name} to reference function '{name}' as a value (Lisp-2)"
            )),
            Self::HeadValueHint(name, _) => Some(format!(
                "use (call {name} ...) to invoke a function stored in value binding '{name}'"
            )),
            Self::SpecialFormHint(name, _) => Some(format!(
                "special forms are not first-class values; inspect with (help '{name})"
            )),
            Self::RecurNotTail { .. } => Some(
                "move (recur ...) to the tail position of its enclosing (loop ...)".to_string(),
            ),
            Self::RecurWithoutLoop { .. } => {
                Some("wrap (recur ...) inside a (loop (...) ...) form".to_string())
            }
            Self::CompilerDiagnostic {
                category: CompilerDiagnosticKind::OpenEffectCall,
                ..
            } => Some(
                "declare the callee's closed :effects set or wrap the call in a matching (handle ...)"
                    .to_string(),
            ),
            Self::CompilerDiagnostic {
                category: CompilerDiagnosticKind::UndeclaredExport,
                ..
            } => Some(
                "add (declare #'<fn> (Fn ...)) before exporting under (typecheck :strict)"
                    .to_string(),
            ),
            Self::CompilerDiagnostic {
                category: CompilerDiagnosticKind::InvalidDeclareClause,
                ..
            } => Some(
                "place (declare ...) at module top level or at the head of defun/fn/let/let*/loop/flet/labels"
                    .to_string(),
            ),
            Self::CompilerDiagnostic {
                category: CompilerDiagnosticKind::TypeMismatch,
                ..
            } => Some(
                "align the argument/return value with the declared type, narrow with a type predicate guard, or update (declare ...)"
                    .to_string(),
            ),
            _ => None,
        }
    }

    /// Serialize this error into an ADR-013 structured diagnostic JSON object.
    pub fn to_diagnostic_json(&self, file: Option<&str>) -> String {
        fn esc(s: &str) -> String {
            let mut out = String::with_capacity(s.len() + 2);
            out.push('"');
            for ch in s.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }

        let mut out = String::new();
        out.push_str(&format!(
            "{{\"code\":{},\"category\":{},\"severity\":\"error\",\"message\":{}",
            esc(self.diagnostic_code()),
            esc(self.diagnostic_category()),
            esc(&self.to_string())
        ));
        if let Some(f) = file {
            out.push_str(&format!(",\"file\":{}", esc(f)));
        }
        if let Some(span) = self.span_context().span {
            out.push_str(&format!(
                ",\"span\":{{\"line\":{},\"col\":{},\"start\":{},\"end\":{}}}",
                span.line, span.col, span.start.0, span.end.0
            ));
        }
        if let Some(hint) = self.diagnostic_hint() {
            out.push_str(&format!(",\"hint\":{}", esc(&hint)));
        }
        out.push('}');
        out
    }
}

impl std::cmp::PartialEq<str> for EvalError {
    fn eq(&self, other: &str) -> bool {
        self.to_string() == other
    }
}

impl From<std::convert::Infallible> for EvalError {
    fn from(x: std::convert::Infallible) -> Self {
        match x {}
    }
}
