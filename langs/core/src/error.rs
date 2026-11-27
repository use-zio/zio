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
    /// ADR-037: a `#|` block comment that never reaches its `|#`. The
    /// reader refuses instead of silently eating the rest of the source.
    #[error("unterminated block comment")]
    UnterminatedBlockComment,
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
        let span = self.span();
        EvalError::custom(format!("parse error in {name}: {self}")).with_opt_span(span)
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

/// Evaluation errors with optional source location.
/// Display implementation includes span info when available.
#[derive(Debug, Clone, PartialEq)]
pub enum EvalError {
    SymbolNotFound(String, SpanContext),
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
    /// ADR-043 S1: a `perform` found no dynamic handler clause for its op.
    /// Catchable as `unhandled-effect` (and by `any`); the message names
    /// the effect op.
    UnhandledEffect(String, SpanContext),
    /// ADR-043 S2: a registered scheduler op with no zio handler — the
    /// fiber PARKS. Freeze semantics (ADR-032): no cleanups run, extents
    /// survive; the driver resumes the delimited slice with the op's
    /// resolution value. Not an error surface: the scheduler driver
    /// converts it before any envelope reports it. The payload is boxed:
    /// the park rides the error channel through every
    /// `Result<_, EvalError>` return in the engine, so the variant must
    /// not tax them with its size (clippy result_large_err).
    ParkEffect(Box<ParkedEffect>),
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
    /// A capability-gated host call was refused (harness contract
    /// §10/§12). The launcher did not grant the capability, so the call
    /// never reached the host. `capability` names the missing bit
    /// ("FileRead", "Network", …). Typed, not a generic failure.
    CapabilityDenied {
        capability: String,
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
        continuation: Box<crate::vm::engine::Continuation>,
        value: Box<Value>,
        /// ADR-043 S1: present when the invoked continuation is a
        /// delimited effect slice — the resume caller's continuation,
        /// parked by the owning loop and consumed by `DeliverPending`.
        pending: Option<Box<crate::vm::engine::Continuation>>,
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
            UnhandledEffect(op, ctx) => with_loc(f, format_args!("unhandled effect: {op}"), ctx),
            // Never surfaces: the scheduler driver converts the park
            // before any envelope reports it (ADR-043 S2).
            ParkEffect(..) => write!(f, "fiber parked on a scheduler effect"),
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
            CapabilityDenied {
                capability,
                span: ctx,
            } => with_loc(f, format_args!("capability denied: {capability}"), ctx),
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
                    _ => with_loc(f, format_args!("<invalid condition>"), ctx)?,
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

    pub fn symbol_not_found(name: impl Into<String>) -> Self {
        EvalError::SymbolNotFound(name.into(), SpanContext::DUMMY)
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

    /// A capability-gated host call was refused (harness contract
    /// §10/§12). `cap` names the missing bit, e.g. "FileRead".
    pub fn capability_denied(cap: &str) -> Self {
        EvalError::CapabilityDenied {
            capability: cap.to_string(),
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
        continuation: crate::vm::engine::Continuation,
        value: Value,
    ) -> Self {
        EvalError::ContinuationTransfer {
            continuation: Box::new(continuation),
            value: Box::new(value),
            pending: None,
            span: SpanContext::DUMMY,
        }
    }

    /// ADR-043 S1: a delimited-slice invoke carries the caller's
    /// continuation as the pending resume target — `DeliverPending`
    /// transfers the slice's body value into it (call-style resume).
    pub(crate) fn continuation_transfer_pending(
        continuation: crate::vm::engine::Continuation,
        value: Value,
        pending: crate::vm::engine::Continuation,
    ) -> Self {
        EvalError::ContinuationTransfer {
            continuation: Box::new(continuation),
            value: Box::new(value),
            pending: Some(Box::new(pending)),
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
        }))
    }

    /// Internal control transfer for a host pause (WP-06 slice 3).
    pub(crate) fn paused(state: crate::vm::engine::PausedRunState) -> Self {
        EvalError::Paused {
            state: Box::new(state),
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
            | UndefinedFunction(_, c)
            | FunctionHint(_, c)
            | SpecialFormHint(_, c)
            | UnhandledEffect(_, c)
            | InvalidForm(_, c)
            | MacroError(_, c)
            | LoadError(_, c)
            | Custom(_, c) => c,
            ParkEffect(p) => &p.span,
            NotAFunction { span, .. }
            | WrongArgCount { span, .. }
            | WrongArgCountMin { span, .. }
            | MissingRequiredArg { span, .. }
            | WrongArgCountRange { span, .. }
            | IndexOutOfBounds { span, .. }
            | TypeError { span, .. }
            | DivisionByZero { span }
            | RecurNotTail { span }
            | RecurWithoutLoop { span }
            | Cancelled { span, .. }
            | CapabilityDenied { span, .. }
            | TimedOut { span, .. }
            | Condition { span, .. }
            | RestartRequested { span, .. }
            | WithCleanupError { span, .. }
            | ContinuationTransfer { span, .. }
            | Paused { span, .. }
            | ReadOnlyPath { span, .. }
            | QuotaExceeded { span, .. }
            | EncodingError { span, .. } => span,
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
            Self::UndefinedFunction(s, _) => Self::UndefinedFunction(s, ctx),
            Self::FunctionHint(s, _) => Self::FunctionHint(s, ctx),
            Self::SpecialFormHint(s, _) => Self::SpecialFormHint(s, ctx),
            Self::UnhandledEffect(s, _) => Self::UnhandledEffect(s, ctx),
            Self::ParkEffect(_) => {
                // A park crosses no user-visible span boundary; the driver
                // rebuilds the fiber from the snapshot. Keep the frozen
                // shape verbatim.
                self
            }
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
            Self::DivisionByZero { .. } => Self::DivisionByZero { span: ctx },
            Self::InvalidForm(s, _) => Self::InvalidForm(s, ctx),
            Self::MacroError(s, _) => Self::MacroError(s, ctx),
            Self::RecurNotTail { .. } => Self::RecurNotTail { span: ctx },
            Self::RecurWithoutLoop { .. } => Self::RecurWithoutLoop { span: ctx },
            Self::Cancelled { fuel_spent, .. } => Self::Cancelled {
                fuel_spent,
                span: ctx,
            },
            Self::CapabilityDenied { capability, .. } => Self::CapabilityDenied {
                capability,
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
            Self::QuotaExceeded { used, quota, .. } => {
                Self::QuotaExceeded { used, quota, span: ctx }
            }
            Self::EncodingError { path, .. } => Self::EncodingError { path, span: ctx },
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

    /// Supply an enclosing location only when the raising expression has none.
    pub fn with_fallback_span(self, span: Option<Span>) -> Self {
        let context = match &self {
            Self::SymbolNotFound(_, context)
            | Self::UndefinedFunction(_, context)
            | Self::FunctionHint(_, context)
            | Self::SpecialFormHint(_, context)
            | Self::UnhandledEffect(_, context)
            | Self::InvalidForm(_, context)
            | Self::MacroError(_, context)
            | Self::Custom(_, context) => context,
            Self::ParkEffect(p) => &p.span,
            Self::NotAFunction { span, .. }
            | Self::WrongArgCount { span, .. }
            | Self::WrongArgCountMin { span, .. }
            | Self::MissingRequiredArg { span, .. }
            | Self::WrongArgCountRange { span, .. }
            | Self::IndexOutOfBounds { span, .. }
            | Self::TypeError { span, .. }
            | Self::DivisionByZero { span }
            | Self::RecurNotTail { span }
            | Self::RecurWithoutLoop { span }
            | Self::Cancelled { span, .. }
            | Self::CapabilityDenied { span, .. }
            | Self::TimedOut { span, .. }
            | Self::LoadError(_, span)
            | Self::Condition { span, .. }
            | Self::RestartRequested { span, .. }
            | Self::WithCleanupError { span, .. }
            | Self::ContinuationTransfer { span, .. }
            | Self::Paused { span, .. }
            | Self::ReadOnlyPath { span, .. }
            | Self::QuotaExceeded { span, .. }
            | Self::EncodingError { span, .. } => span,
        };
        if context.span.is_none() {
            self.with_opt_span(span)
        } else {
            self
        }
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
