//! R-MACR-08. Lexical scope and definition-site resolution for `defsyntax`.
//!
//! A pattern macro defined with `defsyntax` expands through this module.
//! Its identifiers are syntax objects: an identifier carries a binding
//! context (`IdentCtx`) recording whether it was read from source,
//! introduced as a binder by a macro template, used as a reference to
//! such a binder, or minted outside every lexical world (`gensym`),
//! plus the expansion generation that owns it and the macro definition
//! span for error attribution.
//!
//! The pipeline is deliberately non-invasive. Nothing here replaces the
//! `Sexp` representation: the reader keeps producing plain `Sexp`, and
//! the expansion result handed back to the evaluator/compiler is plain
//! `Sexp` too. The syntax objects live *inside* the expansion pipeline
//! (the [`HNode`] tree below), where
//!
//! 1. pattern-variable substitutions enter as opaque `Caller` subtrees —
//!    caller data is never renamed, even when its spelling collides with
//!    a template-introduced binder (this is the hygiene core the legacy
//!    string-scope renamer approximated with head-form sniffing), and
//! 2. template-introduced binders lower to generation-unique operational
//!    names (`name__hyg_N`, the same spelling the legacy renamer used),
//!    with every template reference paired through the binding analysis
//!    rather than by string scope heuristics.
//!
//! Template-origin spans are dropped on lowering, exactly like the
//! procedural `defmacro` path whose expansions are fabricated data: a
//! runtime error inside expanded code therefore attributes to the call
//! site. Expansion diagnostics can also carry the definition span
//! from the rules form's head symbol.
//!
//! `defmacro` never enters this module: its expansion contract
//! (shadowing semantics, `gensym` escape, call-site spans) is frozen as
//! the explicit unhygienic exit.

use std::sync::atomic::Ordering;

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;

use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::span::Span;
use crate::value::Value;

/// The head a `defsyntax` body is stored under. `defmacro` bodies use
/// `syntax-rules`; `defsyntax` bodies use this head so the expander can
/// route the two contracts apart. The head symbol carries the
/// definition-site span wherever the creating face preserved one.
pub const HYGIENIC_RULES_HEAD: &str = "defsyntax-rules";

/// The private-spelling marker of the defsite lane (ADR-087 定义处卫生
/// scoped route). Every lane key embeds it, and `,` terminates a lexer
/// atom (it is the unquote prefix), so NO source spelling can carry it:
/// a marker symbol can only exist as fabricated runtime data, and every
/// resolution seam refuses one before any lookup. The lane itself is a
/// separate env table plain resolution never consults, so the marker is
/// display/refusal hardening, not the privacy mechanism.
pub const DEFSITE_MARK: char = ',';

/// Whether a spelling is a private defsite lane key.
pub fn is_defsite_spelling(name: &str) -> bool {
    name.contains(DEFSITE_MARK)
}

/// The typed refusal for a private spelling used as a public route:
/// the lane key appears in published expansions (an honest display of
/// what the expansion references), but it addresses a binding only
/// through the scoped reference route.
pub fn defsite_capture_conflict(name: &str) -> EvalError {
    EvalError::custom(format!(
        "private binding: {name} is a definition-site lane key, not a public name — it cannot be read, bound or exported"
    ))
}

/// The typed refusal at binder seams (AST `def`/`defun`/`flet`/`labels`/
/// `let` binders, the meta env's `:set`/`:set-fn`
/// writes, the meta `:begin-define` through `Env::begin_definition`):
/// a lane key can never be BOUND by a user form. The key appears in
/// published expansions as honest display data; binding it would be a
/// silent shadow of the definition module's private binding — one of
/// the three behaviors no ordinary import allows. Compiled faces
/// refuse at the instruction guards (`Declare`/`SetGlobal`/`Define`/
/// `DefineFn` in the VM engine); this helper is the interpreted faces'
/// same contract, so every face raises the identical typed error.
pub fn check_defsite_binder(name: &str, span: Option<Span>) -> Result<(), EvalError> {
    if is_defsite_spelling(name) {
        return Err(defsite_capture_conflict(name).with_opt_span(span));
    }
    Ok(())
}

/// The code-data seam (`eval`, `where` predicates): a PLAIN symbol whose
/// spelling carries the lane mark can only be fabricated display data —
/// the reader terminates atoms at the mark and a real scoped reference
/// arrives as `Sexp::DsRef` — so the compiled reentry refuses it before
/// the unit compiles, the same typed refusal the AST symbol seam raises.
/// Without this the VM slot resolution would route the spelling through
/// the private lane and re-enter the definition module's binding.
pub fn refuse_defsite_datum(form: &Sexp) -> Result<(), EvalError> {
    match form {
        Sexp::Symbol(name, span) if is_defsite_spelling(name) => {
            Err(defsite_capture_conflict(name).with_opt_span(*span))
        }
        Sexp::List(items, _) | Sexp::Vector(items, _) | Sexp::Set(items, _) => {
            items.iter().try_for_each(refuse_defsite_datum)
        }
        Sexp::Dotted(items, tail, _) => {
            items.iter().try_for_each(refuse_defsite_datum)?;
            refuse_defsite_datum(tail)
        }
        Sexp::Map(items, _) => items.iter().try_for_each(|(key, value)| {
            refuse_defsite_datum(key)?;
            refuse_defsite_datum(value)
        }),
        Sexp::Complex(real, imaginary, _) => {
            refuse_defsite_datum(real)?;
            refuse_defsite_datum(imaginary)
        }
        _ => Ok(()),
    }
}

/// How an identifier came into existence — the 绑定引入位/引用位
/// distinction the binding analysis assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentRole {
    /// Read from source (or substituted from caller data). Binders and
    /// references are both `Read` at this stage: the reader does not
    /// decide, the expander's binding analysis does.
    Read,
    /// Template-origin, not yet analyzed. The binding analysis refines
    /// this to `Binder`/`Use`; a free template reference stays
    /// `Template` and resolves at the call site.
    Template,
    /// A definition-site reference the hygiene layer lowered to a
    /// scoped route (`Sexp::DsRef` at lowering): resolves ONLY through
    /// the defsite lane, never as a plain symbol.
    Defsite,
    Binder,
    /// A template reference that the binding analysis paired with an
    /// introduced binder (引用位).
    Use,
    /// Minted outside every lexical world (`gensym`, fabricated data).
    Escape,
}

/// The binding context of a syntax object identifier: role, the
/// expansion generation that owns it, the defining macro, and the
/// definition-site span used for expansion-error attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentCtx {
    pub role: IdentRole,
    /// 宏展开代次: 0 for source identifiers, one fresh generation per
    /// hygienic expansion.
    pub generation: u64,
    /// The span of the macro definition this identifier came from
    /// (`None` for source identifiers and `gensym` escapes).
    pub def_site: Option<Span>,
    pub macro_name: Option<String>,
}

impl IdentCtx {
    pub fn read() -> Self {
        IdentCtx {
            role: IdentRole::Read,
            generation: 0,
            def_site: None,
            macro_name: None,
        }
    }
}

/// Global expansion generation. One increment per hygienic expansion;
/// identifiers stamped with a generation never pair across generations.
static EXPANSION_GEN: AtomicU64 = AtomicU64::new(1);

/// Operational-name counter, shared with the legacy syntax-rules
/// renamer's spelling (`name__hyg_N`) — one process-wide sequence so
/// nested legacy/hygienic expansions never mint the same operational
/// name for two different binders.
static RENAME_SERIAL: AtomicU64 = AtomicU64::new(1);

/// Mint the next operational-name serial (shared with the legacy
/// renamer; see macros.rs hygienic_rename).
pub(crate) fn next_rename_serial() -> u64 {
    RENAME_SERIAL.fetch_add(1, Ordering::Relaxed)
}

/// The internal expansion tree. Caller data rides as an opaque subtree;
/// template syntax carries identifiers with their contexts.
enum HNode {
    Ident {
        name: String,
        ctx: IdentCtx,
    },
    /// Pattern-variable substitution — caller syntax, verbatim, never
    /// renamed and never entered by the binding analysis.
    Caller(Sexp),
    List(Vec<HNode>),
    Vector(Vec<HNode>),
    Set(Vec<HNode>),
    Map(Vec<(HNode, HNode)>),
    /// A non-identifier template atom (numbers, strings, nil, …).
    Lit(Sexp),
}

/// Metadata shared by every identifier stamped in this expansion.
struct Session {
    generation: u64,
    def_site: Option<Span>,
    macro_name: Option<String>,
}

impl Session {
    fn stamp(&self, name: &str) -> HNode {
        HNode::Ident {
            name: name.to_string(),
            ctx: IdentCtx {
                role: IdentRole::Template,
                generation: self.generation,
                def_site: self.def_site,
                macro_name: self.macro_name.clone(),
            },
        }
    }

    fn literal(&self, name: &str) -> HNode {
        HNode::Ident {
            name: name.to_string(),
            ctx: IdentCtx {
                role: IdentRole::Read,
                generation: 0,
                def_site: None,
                macro_name: None,
            },
        }
    }
}

/// Expand a hygienic rules form against macro-call arguments.
///
/// `rules` is `(defsyntax-rules <literals> <clause>+)` with the head
/// symbol carrying the definition span when the creating face kept one;
/// `args` are the unevaluated call-site forms. Errors raised here carry
/// the definition span — the ADR-061 rule that expansion-time failures
/// attribute to the macro definition, while `defmacro` keeps attributing
pub fn expand_hygienic_rules(rules: &Sexp, args: &[Sexp]) -> Result<Sexp, EvalError> {
    expand_hygienic_rules_in(rules, args, None)
}

/// [`expand_hygienic_rules`] with the macro's definition environment
/// attached (ADR-087 定义处卫生): a template identifier the binding
/// analysis leaves free — no introduced binder pairs it — names a
/// binding of the DEFINITION env when that env owns it, and is lowered
/// to the defsite operational spelling (see `resolve_defsite`). Free
/// identifiers the definition env does not own keep the frozen legacy
/// reading: a bare name resolved at the call site.
pub fn expand_hygienic_rules_in(
    rules: &Sexp,
    args: &[Sexp],
    def_env: Option<&Gc<Env>>,
) -> Result<Sexp, EvalError> {
    expand_hygienic_rules_at(rules, args, def_env, None)
}

/// [`expand_hygienic_rules_in`] with the macro call site span attached
/// (R-MACR-08/09): expansion-time call failures attribute their primary
/// span to the call site (falling back to the definition site when none
/// is available) while preserving the definition site as context.
pub fn expand_hygienic_rules_at(
    rules: &Sexp,
    args: &[Sexp],
    def_env: Option<&Gc<Env>>,
    call_span: Option<Span>,
) -> Result<Sexp, EvalError> {
    let list = match rules {
        Sexp::List(l, _) => l,
        _ => return Err(macro_def_error("defsyntax rules must be a list form", None)),
    };
    let head_span = match list.front() {
        Some(Sexp::Symbol(_, span)) => *span,
        _ => None,
    };
    let (def_site, literals, clauses) = (head_span, list.get(1), list.iter().skip(2));
    if list.len() < 3 {
        return Err(macro_def_error(
            "defsyntax requires (literals ...) and at least one clause",
            def_site,
        ));
    }
    let literals = match literals {
        Some(Sexp::List(l, _)) | Some(Sexp::Vector(l, _)) => {
            let mut ls = Vec::new();
            for item in l.iter() {
                if let Sexp::Symbol(s, _) = item {
                    ls.push(s.clone());
                }
            }
            ls
        }
        // ADR-053: nil IS the empty list — `nil` reads as an empty
        // literals list, the same reading `()` has.
        Some(Sexp::Nil) | None => Vec::new(),
        Some(_) => {
            return Err(macro_def_error(
                "defsyntax literals must be a list",
                def_site,
            ));
        }
    };
    let clauses: Vec<&Sexp> = clauses.collect();
    if clauses.is_empty() {
        return Err(macro_def_error(
            "defsyntax requires at least one clause",
            def_site,
        ));
    }

    let mut session = Session {
        generation: EXPANSION_GEN.fetch_add(1, Ordering::Relaxed),
        def_site,
        macro_name: None,
    };

    // Patterns expect the macro-name head position consumed — prepend
    // the same dummy head the legacy syntax-rules path does.
    let mut adjusted: Vec<Sexp> = Vec::with_capacity(args.len() + 1);
    adjusted.push(Sexp::Symbol("_".into(), None));
    adjusted.extend_from_slice(args);

    for clause in &clauses {
        let clause_list = match clause {
            Sexp::List(l, _) if l.len() == 2 => l,
            Sexp::List(l, _) if l.len() == 1 => {
                // Allow (((pat tmpl))) — outer list with one inner list,
                // the same leniency syntax-rules has.
                if let Sexp::List(inner, _) = &l[0] {
                    if inner.len() == 2 { inner } else { l }
                } else {
                    l
                }
            }
            _ => {
                return Err(macro_def_error(
                    "defsyntax clause must have (pattern template)",
                    clause.span().or(def_site),
                ));
            }
        };
        if clause_list.len() != 2 {
            return Err(macro_def_error(
                "defsyntax clause must have (pattern template)",
                clause.span().or(def_site),
            ));
        }
        let pattern = &clause_list[0];
        let template = &clause_list[1];
        let mut bindings = Vec::new();
        if crate::macros::match_pattern(pattern, &adjusted, &literals, &mut bindings) {
            let mut tree = build_tree(template, &bindings, &literals, &mut session);
            resolve_scoped(&mut tree, &mut Scope::default());
            if let Some(def_env) = def_env {
                resolve_defsite_at(&mut tree, def_env, QuasiDepth::Code)
                    .map_err(|e| e.with_opt_span(call_span.or(def_site)))?;
            }
            return lower(&tree);
        }
    }

    // No clause matched. If the call's arg count is outside every
    // clause's arity window, the failure is an ARITY error — the same
    // typed refusal the procedural defmacro param binding raises —
    // not a clause-match failure: fixed-only clause sets raise
    // WrongArgCount, a clause set with any root ellipsis raises
    // MissingRequiredArg below the floor. Genuinely non-matching
    // shapes stay a clause-match failure.
    arity_or_no_clause(&clauses, args, call_span, def_site)
}

/// Unwrap a clause into its (pattern, template) pair, or None.
fn clause_pair(clause: &Sexp) -> Option<(&im::Vector<Sexp>, &Sexp)> {
    match clause {
        Sexp::List(l, _) if l.len() == 2 => Some((l, &l[1])),
        Sexp::List(l, _) if l.len() == 1 => {
            if let Sexp::List(inner, _) = &l[0] {
                if inner.len() == 2 {
                    return Some((inner, &inner[1]));
                }
            }
            None
        }
        _ => None,
    }
}

/// Fixed parameter count of a root pattern (the head is consumed, the
/// trailing ellipsis marks the variadic tail). `None` for non-list or
/// malformed patterns — those contribute nothing to the arity window.
fn root_arity(pattern: &Sexp) -> Option<(usize, bool)> {
    match pattern {
        Sexp::List(items, _) if !items.is_empty() => {
            let variadic = matches!(
                items.back(),
                Some(Sexp::Symbol(s, _)) if s == "..."
            );
            // Head consumed; a variadic tail consumes both its variable
            // and the ellipsis marker — `(_ rest ...)` fixes nothing.
            let fixed = items.len() - 1 - if variadic { 2 } else { 0 };
            Some((fixed, variadic))
        }
        _ => None,
    }
}

fn arity_or_no_clause(
    clauses: &[&Sexp],
    args: &[Sexp],
    call_span: Option<Span>,
    def_site: Option<Span>,
) -> Result<Sexp, EvalError> {
    let primary = call_span.or(def_site);
    let (mut min_fixed, mut max_fixed, mut any_variadic) = (usize::MAX, 0usize, false);
    for clause in clauses {
        if let Some((list, _)) = clause_pair(clause)
            && let Some((fixed, variadic)) = root_arity(&list[0])
        {
            min_fixed = min_fixed.min(fixed);
            max_fixed = max_fixed.max(fixed);
            any_variadic |= variadic;
        }
    }
    if min_fixed != usize::MAX {
        let got = args.len();
        if got < min_fixed {
            let error = if any_variadic {
                EvalError::missing_required_arg(min_fixed, got)
            } else {
                EvalError::wrong_arg_count(min_fixed, got)
            };
            return Err(error.with_opt_span(primary));
        }
        if !any_variadic && got > max_fixed {
            let error = EvalError::wrong_arg_count(max_fixed, got);
            return Err(error.with_opt_span(primary));
        }
    }
    let msg = match def_site {
        Some(ds) if call_span.is_some() => format!(
            "no matching defsyntax clause (defined at line {}, col {})",
            ds.line, ds.col
        ),
        _ => "no matching defsyntax clause".to_string(),
    };
    Err(macro_def_error(&msg, primary))
}

/// Expansion-time failure inside the hygiene layer: always carries the
/// definition site when one is known (fallback: the clause's own span).
fn macro_def_error(message: &str, span: Option<Span>) -> EvalError {
    let error = EvalError::macro_error(message.to_string());
    match span {
        Some(span) => error.with_span(span),
        None => error,
    }
}

// ── 1. template → expansion tree ────────────────────────────────────

/// Build the expansion tree from a template. Pattern variables become
/// opaque caller subtrees; every other template symbol is stamped with
/// the session's generation. Ellipsis handling matches the legacy
/// template walker: a bare pattern variable followed by `...` repeats
/// once per binding of that variable.
fn build_tree(
    template: &Sexp,
    bindings: &[(String, Sexp)],
    literals: &[String],
    session: &mut Session,
) -> HNode {
    match template {
        Sexp::Symbol(s, _) => {
            if s == "_" || s == "..." || literals.contains(s) {
                session.literal(s)
            } else if let Some((_, value)) = bindings.iter().rev().find(|(k, _)| k == s) {
                HNode::Caller(value.clone())
            } else {
                session.stamp(s)
            }
        }
        Sexp::List(items, _) => HNode::List(build_items(items, bindings, literals, session)),
        Sexp::Vector(items, _) => HNode::Vector(build_items(items, bindings, literals, session)),
        Sexp::Set(items, _) => HNode::Set(build_items(items, bindings, literals, session)),
        Sexp::Map(map, _) => {
            let mut pairs = Vec::new();
            for (k, v) in map.iter() {
                let key = build_tree(k, bindings, literals, session);
                let value = build_tree(v, bindings, literals, session);
                pairs.push((key, value));
            }
            HNode::Map(pairs)
        }
        other => HNode::Lit(other.clone()),
    }
}

fn build_items(
    items: &im::Vector<Sexp>,
    bindings: &[(String, Sexp)],
    literals: &[String],
    session: &mut Session,
) -> Vec<HNode> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let next_is_ellipsis = items
            .get(i + 1)
            .is_some_and(|s| matches!(s, Sexp::Symbol(t, _) if t == "..."));
        if next_is_ellipsis {
            // Repeat the preceding element per binding. Repeated
            // segments hold matched caller data: splice it verbatim as
            // opaque caller subtrees, exactly like build_tree's normal
            // capture branch. Re-walking the data with the bindings in
            // scope would corrupt it — a caller symbol sharing a
            // pattern-variable name (e.g. the x of
            // (->> xs (map #'inc) (map (fn (x) …)))) was substituted
            // with the bound value instead of kept.
            if let Sexp::Symbol(var, _) = &items[i] {
                // Ellipsis repetition walks bindings in match order —
                // the order the elements matched in. A variable with no
                // binding contributes nothing — same reading the legacy
                // walker had.
                for (_, value) in bindings.iter().filter(|(k, _)| k == var) {
                    out.push(HNode::Caller(value.clone()));
                }
            }
            i += 2;
            continue;
        }
        out.push(build_tree(&items[i], bindings, literals, session));
        i += 1;
    }
    out
}

// ── 2. binding analysis: introduce binders, pair references ─────────

// A binding table introduces either parameters/values or function names.
// Looking through a layer of the other kind preserves Lisp-2 shadowing.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Value,
    Function,
}

#[derive(Default)]
struct Scope {
    layers: Vec<(Slot, std::collections::HashMap<String, String>)>,
}

impl Scope {
    fn lookup(&self, name: &str, slot: Slot) -> Option<&String> {
        self.layers
            .iter()
            .rev()
            .filter(|(kind, _)| *kind == slot)
            .find_map(|(_, names)| names.get(name))
    }
    fn push(&mut self, slot: Slot) {
        self.layers.push((slot, std::collections::HashMap::new()));
    }
    fn pop(&mut self) {
        self.layers.pop();
    }
}

fn resolve_reference(node: &mut HNode, scope: &Scope, slot: Slot) {
    if let HNode::Ident { name, ctx } = node {
        if ctx.role == IdentRole::Template && name != "_" {
            if let Some(operational) = scope.lookup(name, slot) {
                *name = operational.clone();
                ctx.role = IdentRole::Use;
            }
        }
    }
}

fn resolve_scoped(tree: &mut HNode, scope: &mut Scope) {
    resolve_scoped_at(tree, scope, QuasiDepth::Code);
}

fn resolve_scoped_at(tree: &mut HNode, scope: &mut Scope, depth: QuasiDepth) {
    match tree {
        HNode::Ident { .. } if depth == QuasiDepth::Code => {
            resolve_reference(tree, scope, Slot::Value)
        }
        HNode::Ident { .. } => {}
        HNode::Caller(_) => {}
        HNode::Lit(_) => {}
        HNode::List(items) => {
            if let Some((skip, inner)) = split_list(items, depth) {
                for item in items.iter_mut().skip(skip) {
                    resolve_scoped_at(item, scope, inner);
                }
            } else if depth == QuasiDepth::Code {
                resolve_form(items, scope);
            } else {
                for item in items {
                    resolve_scoped_at(item, scope, depth);
                }
            }
        }
        HNode::Vector(items) | HNode::Set(items) => {
            for item in items {
                resolve_scoped_at(item, scope, depth);
            }
        }
        HNode::Map(pairs) => {
            for (k, v) in pairs {
                resolve_scoped_at(k, scope, depth);
                resolve_scoped_at(v, scope, depth);
            }
        }
    }
}

/// Resolve a form: binder-introducing heads open scopes around their
/// binder positions; everything else resolves in the enclosing scope.
///
/// Shapes are the ADR-096/ADR-097 surface: `let`/`let*`/`loop` take
/// paired bindings `((name init) ...)`, `defun`/`fn`/`flet`/`labels`
/// take a paren parameter table `(x &rest r)` or the multi-branch list
/// `((x) body…) ((x y) body…)` (ADR-097 A1). `defn`/`lambda`/`letfn`
/// are retired and no longer have a binder shape.
fn resolve_form(items: &mut [HNode], scope: &mut Scope) {
    let head = match items.first() {
        Some(HNode::Ident { name, ctx, .. }) if ctx.role != IdentRole::Read => Some(name.clone()),
        _ => None,
    };
    match head.as_deref() {
        Some(h) if h == "let" || h == "let*" || h == "loop" => {
            if items.len() >= 2 {
                scope.push(Slot::Value);
                if let HNode::List(pairs) = &mut items[1] {
                    // Parallel initializers cannot see any of the new names.
                    // For let*, introduce each name just after its initializer.
                    for pair in pairs.iter_mut() {
                        if let HNode::List(members) = pair {
                            if members.len() == 2 {
                                resolve_scoped(&mut members[1], scope);
                                if h == "let*" {
                                    introduce_binder(&mut members[0], scope);
                                }
                                continue;
                            }
                        }
                        resolve_scoped(pair, scope);
                    }
                    if h != "let*" {
                        for pair in pairs {
                            if let HNode::List(members) = pair {
                                if members.len() == 2 {
                                    introduce_binder(&mut members[0], scope);
                                }
                            }
                        }
                    }
                } else {
                    resolve_scoped(&mut items[1], scope);
                }
                for item in items.iter_mut().skip(2) {
                    resolve_scoped(item, scope);
                }
                scope.pop();
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, scope);
                }
            }
        }
        Some("fn") => resolve_function(&mut items[1..], scope),
        Some("defun") if items.len() >= 3 => {
            scope.push(Slot::Function);
            introduce_binder(&mut items[1], scope);
            resolve_function(&mut items[2..], scope);
            scope.pop();
        }
        Some(h) if h == "flet" || h == "labels" => {
            if items.len() >= 2 {
                scope.push(Slot::Function);
                if let HNode::List(specs) = &mut items[1] {
                    // ADR-097 A3: labels binders are visible in every
                    // spec body; flet binders are not (CL isolation).
                    if h == "labels" {
                        for spec in specs.iter_mut() {
                            if let HNode::List(parts) = spec {
                                if !parts.is_empty() {
                                    introduce_binder(&mut parts[0], scope);
                                }
                            }
                        }
                    }
                    for spec in specs.iter_mut() {
                        resolve_local_fn_spec(spec, scope);
                    }
                    if h == "flet" {
                        for spec in specs.iter_mut() {
                            if let HNode::List(parts) = spec {
                                if !parts.is_empty() {
                                    introduce_binder(&mut parts[0], scope);
                                }
                            }
                        }
                    }
                } else {
                    resolve_scoped(&mut items[1], scope);
                }
                for item in items.iter_mut().skip(2) {
                    resolve_scoped(item, scope);
                }
                scope.pop();
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, scope);
                }
            }
        }
        // The defined name is not visible to its own value expression,
        // except `(def #'name expr)` / `(def (function name) expr)` which
        // introduces a recursive function-slot binder like `defun`.
        Some(h) if h == "def" || h == "defmacro" || h == "defsyntax" => {
            if items.len() >= 2 {
                let is_fn_def = h == "def"
                    && matches!(
                        &items[1],
                        HNode::List(parts)
                            if parts.len() == 2
                                && matches!(&parts[0], HNode::Ident { name: op, .. } if op == "function")
                    );
                if is_fn_def {
                    scope.push(Slot::Function);
                    if let HNode::List(parts) = &mut items[1] {
                        introduce_binder(&mut parts[1], scope);
                    }
                    for item in items.iter_mut().skip(2) {
                        resolve_scoped(item, scope);
                    }
                    scope.pop();
                } else {
                    let mut scratch = Scope::default();
                    scratch.push(Slot::Value);
                    introduce_binder(&mut items[1], &mut scratch);
                    for item in items.iter_mut().skip(2) {
                        resolve_scoped(item, scope);
                    }
                }
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, scope);
                }
            }
        }
        // (multiple-value-bind (n1 n2 ...) value-form body...)
        Some("multiple-value-bind") => {
            if items.len() >= 3 {
                resolve_scoped(&mut items[2], scope);
                scope.push(Slot::Value);
                if let HNode::List(names) | HNode::Vector(names) = &mut items[1] {
                    for name in names.iter_mut() {
                        introduce_binder(name, scope);
                    }
                } else {
                    resolve_scoped(&mut items[1], scope);
                }
                for item in items.iter_mut().skip(3) {
                    resolve_scoped(item, scope);
                }
                scope.pop();
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, scope);
                }
            }
        }
        // (handler (tag (params...) body...) ...)
        Some("handler") if items.len() >= 2 => {
            for clause in items.iter_mut().skip(1) {
                match clause {
                    HNode::List(parts) if parts.len() >= 2 => {
                        resolve_scoped(&mut parts[0], scope);
                        resolve_function_body(&mut parts[1..], scope);
                    }
                    other => resolve_scoped(other, scope),
                }
            }
        }
        // (with-handlers ((tag fn) ...) body...) / (%with-handlers ...)
        Some("with-handlers") | Some("%with-handlers") if items.len() >= 2 => {
            if let HNode::List(bindings) | HNode::Vector(bindings) = &mut items[1] {
                for b in bindings.iter_mut() {
                    match b {
                        HNode::List(parts) | HNode::Vector(parts) if parts.len() >= 2 => {
                            if let HNode::Ident { ctx, .. } = &mut parts[0] {
                                ctx.role = IdentRole::Read;
                            }
                            for part in parts.iter_mut().skip(1) {
                                resolve_scoped(part, scope);
                            }
                        }
                        other => resolve_scoped(other, scope),
                    }
                }
            } else {
                resolve_scoped(&mut items[1], scope);
            }
            for item in items.iter_mut().skip(2) {
                resolve_scoped(item, scope);
            }
        }
        // (restart-case expr (restart-name (params...) body...) ...)
        Some("restart-case") | Some("%restart-case") if items.len() >= 2 => {
            resolve_scoped(&mut items[1], scope);
            for clause in items.iter_mut().skip(2) {
                match clause {
                    HNode::List(parts) if parts.len() >= 2 => {
                        if let HNode::Ident { ctx, .. } = &mut parts[0] {
                            ctx.role = IdentRole::Read;
                        }
                        resolve_function_body(&mut parts[1..], scope);
                    }
                    other => resolve_scoped(other, scope),
                }
            }
        }
        // (defclass name (supers...) ...) / (defgeneric name (params...) ...)
        Some("defclass") | Some("defgeneric") if items.len() >= 2 => {
            let mut scratch = Scope::default();
            scratch.push(Slot::Value);
            introduce_binder(&mut items[1], &mut scratch);
            for item in items.iter_mut().skip(2) {
                resolve_scoped(item, scope);
            }
        }
        // (defmethod name [qualifier] (params...) [:in Layer] body...)
        Some("defmethod") if items.len() >= 3 => {
            resolve_reference(&mut items[1], scope, Slot::Function);
            if let HNode::Ident { ctx, .. } = &mut items[1] {
                if ctx.role == IdentRole::Template {
                    ctx.role = IdentRole::Read;
                }
            }
            let params_idx =
                if matches!(items[2], HNode::Lit(_) | HNode::Ident { .. }) && items.len() >= 4 {
                    3
                } else {
                    2
                };
            let has_in_layer = params_idx + 2 < items.len()
                && matches!(
                    &items[params_idx + 1],
                    HNode::Lit(Sexp::Keyword(k, _)) if k == "in"
                );
            if has_in_layer {
                resolve_scoped(&mut items[params_idx + 2], scope);
                let (head_slice, tail_slice) = items.split_at_mut(params_idx + 3);
                scope.push(Slot::Value);
                introduce_param_table(&mut head_slice[params_idx], scope);
                for item in tail_slice {
                    resolve_scoped(item, scope);
                }
                scope.pop();
            } else {
                resolve_function_body(&mut items[params_idx..], scope);
            }
        }
        _ => {
            for (i, item) in items.iter_mut().enumerate() {
                if (i == 0 || (i == 1 && head.as_deref() == Some("function")))
                    && matches!(item, HNode::Ident { .. })
                {
                    resolve_reference(item, scope, Slot::Function);
                } else {
                    resolve_scoped(item, scope);
                }
            }
        }
    }
}

/// A function name lives in the enclosing function layer. Every
/// parameter table opens a value layer, including single-table defuns.
fn resolve_function(forms: &mut [HNode], scope: &mut Scope) {
    if matches!(forms.first(), Some(HNode::List(parts)) if matches!(parts.first(), Some(HNode::List(_))))
    {
        for branch in forms {
            match branch {
                HNode::List(parts) => resolve_function_body(parts, scope),
                other => resolve_scoped(other, scope),
            }
        }
    } else {
        resolve_function_body(forms, scope);
    }
}

fn resolve_function_body(forms: &mut [HNode], scope: &mut Scope) {
    if let Some((params, body)) = forms.split_first_mut() {
        scope.push(Slot::Value);
        introduce_param_table(params, scope);
        for item in body {
            resolve_scoped(item, scope);
        }
        scope.pop();
    }
}

/// Introduce the binders of one parameter table: names, `_`, destructuring
/// patterns, and `&rest`/`&optional`/`&key` markers with their
/// `(name initform)` pairs. Marker symbols starting with `&` are never
/// binders; an initform is code.
fn introduce_param_table(table: &mut HNode, scope: &mut Scope) {
    match table {
        HNode::List(params) | HNode::Vector(params) => {
            for param in params.iter_mut() {
                match param {
                    HNode::Ident { name, .. } if name.starts_with('&') => {}
                    HNode::List(pair) if pair.len() == 2 => {
                        // (name initform) under &optional / &key.
                        resolve_scoped(&mut pair[1], scope);
                        introduce_binder(&mut pair[0], scope);
                    }
                    other => introduce_binder(other, scope),
                }
            }
        }
        other => resolve_scoped(other, scope),
    }
}

/// One `(name params-or-branches body…)` flet/labels spec: the body sees
/// its own parameters; the spec name itself was introduced by the caller
/// (before the bodies for labels, after them for flet).
fn resolve_local_fn_spec(spec: &mut HNode, scope: &mut Scope) {
    match spec {
        HNode::List(parts) if parts.len() >= 2 => resolve_function(&mut parts[1..], scope),
        other => resolve_scoped(other, scope),
    }
}

/// Mint the operational name for a template-introduced binder.
fn introduce_binder(binder: &mut HNode, scope: &mut Scope) {
    match binder {
        HNode::Ident { name, ctx } => {
            if ctx.role == IdentRole::Read || name == "_" {
                // Caller data (gensym etc.) or the wildcard: verbatim.
                return;
            }
            // Repeated names within one table keep their spelling so the
            // ordinary duplicate-binder check still sees the collision.
            let (_, layer) = scope.layers.last_mut().expect("binder needs a scope");
            if let Some(existing) = layer.get(name) {
                *name = existing.clone();
                ctx.role = IdentRole::Use;
                return;
            }
            let serial = next_rename_serial();
            let operational = format!("{name}__hyg_{serial}");
            layer.insert(name.clone(), operational.clone());
            *name = operational;
            ctx.role = IdentRole::Binder;
        }
        // Destructuring or caller data in binder position: resolve in
        // place; only template identifiers inside patterns rename.
        other => resolve_scoped(other, scope),
    }
}

// ── 2b. definition-site resolution (ADR-087 定义处卫生) ────────────

/// One definition-site dependency a caller env must install when it
/// imports the macro. Both slots come from the same definition-site
/// lookup used when expanding the selected clause.
pub struct DefsiteDep {
    /// The template spelling the macro's free reference uses.
    pub ident: String,
    /// The opaque lane key the expander lowers the reference to.
    pub operational: String,
    /// Function binding visible at the definition site, if any.
    pub fn_value: Option<Value>,
    /// Value binding visible at the definition site, if any.
    pub value: Option<Value>,
}

/// The opaque lane key of a definition-site reference: deterministic
/// per (binding name, definition env), so repeated expansions mint the
/// same key and the lane entry is registered once. The identity is the
/// definition env's DURABLE module identity — the module display path
/// stamped at registration — so a compiled artifact's `[:ds …]`
/// reference survives a wire reload (fresh process, fresh env ids, same
/// module name). An env without a module identity (a plain script)
/// falls back to its process-internal id: same-process stability only,
/// the same durability the pre-lane mirror spellings had.
fn defsite_key(name: &str, def_env: &Gc<Env>) -> String {
    format!("{name}{DEFSITE_MARK}ds-{}", def_env.defsite_identity())
}

/// A named module sees its own definitions, explicit imports and the
/// prelude allowed by its header. Scripts retain their owned-only rule.
/// Use the same two slots for eager imports and expansion, including nil.
fn defsite_slots(name: &str, def_env: &Gc<Env>) -> Option<(Option<Value>, Option<Value>)> {
    let module = def_env.module_scope().is_some_and(|s| s.module.is_some());
    let (fn_value, value) = if module && !crate::module::ModuleScope::is_mechanism_name(name) {
        (def_env.get_fn(name), def_env.get(name))
    } else {
        (def_env.get_fn_owned(name), def_env.get_owned(name))
    };
    if fn_value.is_none() && value.is_none() {
        None
    } else {
        Some((fn_value, value))
    }
}

/// Bind a free template identifier to its definition-site binding:
/// probe the visible slots and register them in the definition env's
/// private lane under the opaque lane key — the same Gc values, so one
/// ABI, no recompilation, and NO binding ever lands in any public
/// namespace (`data`/`fns` stay untouched; the caller-side lane entries
/// come from the require install). Plain symbol resolution never
/// consults the lane, so the key is not a name anything user-reachable
/// can resolve. Idempotent: an unchanged entry is not rewritten.
/// Check missing bare names only after lexical resolution and clause
/// selection. Eager imports also scan binders and unused clauses.
pub(crate) fn defsite_bind(name: &str, def_env: &Gc<Env>) -> Result<Option<String>, EvalError> {
    if let Some((fn_value, value)) = defsite_slots(name, def_env) {
        let key = defsite_key(name, def_env);
        def_env.set_defsite(&key, fn_value, value);
        return Ok(Some(key));
    }
    // A named module fixes the vocabulary of a template. A missing bare
    // binding (including a masked prelude name) must not become a caller
    // reference. Leave syntax and qualified references to their own readers.
    if def_env.module_scope().is_some_and(|s| s.module.is_some())
        && !crate::special::is_special_form_name(name)
        && !crate::module::ModuleScope::is_mechanism_name(name)
        && !name.starts_with('&')
        && crate::special::internal_primitive_handler(name).is_none()
        && crate::module::qualified_parts(name).is_none()
        && crate::macros::dot_head_member(name).is_none()
    {
        return Err(EvalError::symbol_not_found(name));
    }
    Ok(None)
}

/// Lower the tree's definition-site references: a template identifier
/// the binding analysis left free (no introduced binder pairs it) whose
/// name is visible at the definition site is a reference into the macro's
/// definition world — lowered to a scoped route (`Sexp::DsRef` carrying
/// the opaque lane key) so a consumer's same-name binding can never
/// capture it and no published spelling can address the binding.
/// Follow the same depth rule as the evaluator's `quasi` (see [`QuasiDepth`]):
/// a depth-1 `unquote`/`unquote-splicing` form is CODE the caller's
/// evaluation runs, so its free identifiers ARE references.
fn resolve_defsite_at(
    tree: &mut HNode,
    def_env: &Gc<Env>,
    depth: QuasiDepth,
) -> Result<(), EvalError> {
    let split = match tree {
        HNode::List(items) => split_list(items, depth),
        _ => None,
    };
    match tree {
        HNode::Ident { name, ctx } => {
            // Data positions (inside a quasiquote, outside an active
            // unquote) hold literal symbols, never references.
            if depth == QuasiDepth::Code && ctx.role == IdentRole::Template && name != "_" {
                if let Some(key) = defsite_bind(name, def_env)? {
                    *name = key;
                    ctx.role = IdentRole::Defsite;
                }
            }
        }
        HNode::List(items) | HNode::Vector(items) | HNode::Set(items) => {
            let (skip, inner) = split.unwrap_or((0, depth));
            for item in items.iter_mut().skip(skip) {
                resolve_defsite_at(item, def_env, inner)?;
            }
        }
        HNode::Map(pairs) => {
            for (k, v) in pairs {
                resolve_defsite_at(k, def_env, depth)?;
                resolve_defsite_at(v, def_env, depth)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The quote/quasiquote state a template position walks under — the
/// shared contract of the defsite pass and the free-ident collection,
/// mirroring `quasi` in `special/data.rs` (what the caller's evaluation
/// of the expansion will actually run):
///
/// - `quote` is opaque data at every depth;
/// - inside `quasiquote`, a depth-1 `unquote`/`unquote-splicing` form is
///   CODE — its inner form is evaluated/spliced, so template
///   identifiers there are references, not data;
/// - a deeper `unquote`/`unquote-splicing` is inactive: rebuilt
///   literally, its inner form staying data at depth-1 (so a further
///   unquote under an inactive one re-activates, exactly like
///   `` `(a ,,(b)) `` evaluates);
/// - a nested `quasiquote` increases depth.
#[derive(Clone, Copy, PartialEq)]
enum QuasiDepth {
    /// Code position — template identifiers here are references.
    Code,
    /// Data position inside a quasiquote at this depth.
    Data(u32),
}

fn split_list(items: &[HNode], depth: QuasiDepth) -> Option<(usize, QuasiDepth)> {
    match items.first() {
        Some(HNode::Ident { name, .. }) => quasi_split(name, items.len(), depth),
        _ => None,
    }
}

/// How one form splits under the depth walker: `None` for an ordinary
/// form (every item walks at `depth`), `Some((skip, inner))` when the
/// head is a structural `quote`/`quasiquote`/`unquote` marker — the
/// head stays verbatim and the remaining items walk at `inner`. `skip`
/// covers the whole form for `quote` (fully opaque). Mirrors the
/// `wrapping_form` dispatch of `quasi` in `special/data.rs`.
fn quasi_split(head: &str, len: usize, depth: QuasiDepth) -> Option<(usize, QuasiDepth)> {
    match (head, depth) {
        ("quote", _) => Some((len, depth)),
        ("quasiquote", QuasiDepth::Code) => Some((1, QuasiDepth::Data(1))),
        ("quasiquote", QuasiDepth::Data(d)) => Some((1, QuasiDepth::Data(d + 1))),
        ("unquote", QuasiDepth::Data(1)) | ("unquote-splicing", QuasiDepth::Data(1)) => {
            Some((1, QuasiDepth::Code))
        }
        ("unquote", QuasiDepth::Data(d)) | ("unquote-splicing", QuasiDepth::Data(d)) => {
            Some((1, QuasiDepth::Data(d - 1)))
        }
        // An unquote outside any quasiquote is a typed runtime error
        // (special/data.rs) — the form never evaluates; the head stays
        // structural and the inner form keeps the code reading so the
        // free-ident collection stays complete.
        ("unquote" | "unquote-splicing", QuasiDepth::Code) => Some((1, QuasiDepth::Code)),
        _ => None,
    }
}

/// Collect a pattern's own symbols — the superset of names a template
/// of this clause may reference as pattern variables or introduced
/// binders. Template identifiers inside this set are paired (or
/// substituted) by the binding analysis, never free.
fn pattern_symbols(pattern: &Sexp, literals: &[String], out: &mut Vec<String>) {
    match pattern {
        Sexp::Symbol(s, _) => {
            if s != "_" && s != "..." && !literals.contains(s) && !out.contains(s) {
                out.push(s.clone());
            }
        }
        Sexp::List(items, _) | Sexp::Vector(items, _) | Sexp::Set(items, _) => {
            for item in items.iter() {
                pattern_symbols(item, literals, out);
            }
        }
        Sexp::Map(map, _) => {
            for (k, v) in map.iter() {
                pattern_symbols(k, literals, out);
                pattern_symbols(v, literals, out);
            }
        }
        _ => {}
    }
}

/// Collect a template's free identifiers: template symbols that are not
/// literals, not the wildcard, not pattern-variable spellings, and not
/// data under the [`QuasiDepth`] contract (quote opaque at every depth;
/// a depth-1 `unquote`/`unquote-splicing` form IS code; deeper ones
/// inactive). These are the candidates the require-install path
/// resolves against the definition env — the same reading
/// `resolve_defsite` applies when the expander lowers a call.
fn template_free_idents(
    template: &Sexp,
    literals: &[String],
    pattern_syms: &[String],
    out: &mut Vec<String>,
) {
    template_free_idents_at(template, literals, pattern_syms, out, QuasiDepth::Code);
}

fn template_free_idents_at(
    template: &Sexp,
    literals: &[String],
    pattern_syms: &[String],
    out: &mut Vec<String>,
    depth: QuasiDepth,
) {
    match template {
        Sexp::Symbol(s, _) => {
            if depth == QuasiDepth::Code
                && s != "_"
                && s != "..."
                && !literals.contains(s)
                && !pattern_syms.contains(s)
                && !out.contains(s)
            {
                out.push(s.clone());
            }
        }
        Sexp::List(items, _) | Sexp::Vector(items, _) | Sexp::Set(items, _) => {
            let head = match items.front() {
                Some(Sexp::Symbol(h, _)) if matches!(template, Sexp::List(..)) => Some(h.as_str()),
                _ => None,
            };
            match head.and_then(|h| quasi_split(h, items.len(), depth)) {
                Some((skip, inner)) => {
                    for item in items.iter().skip(skip) {
                        template_free_idents_at(item, literals, pattern_syms, out, inner);
                    }
                }
                None => {
                    for item in items.iter() {
                        template_free_idents_at(item, literals, pattern_syms, out, depth);
                    }
                }
            }
        }
        Sexp::Map(map, _) => {
            for (k, v) in map.iter() {
                template_free_idents_at(k, literals, pattern_syms, out, depth);
                template_free_idents_at(v, literals, pattern_syms, out, depth);
            }
        }
        _ => {}
    }
}

/// The cross-module install surface for the require path (the Loader
/// 前置 of ADR-087 定义处卫生): a caller env that imports a defsyntax
/// macro resolves the macro's free template references against the
/// DEFINITION env, but the mirror bindings live in the definition
/// chain — the caller's chain cannot answer them. The require-install
/// path calls this per imported defsyntax macro and installs every
/// returned pair into the importing env (`fn_value` via `set_fn`,
/// `value` via `set`) alongside the macro itself. The installed values
/// are the same Gc values the definition env owns — never recompiled
/// copies — and the operational names derive from the definition env's
/// internal identity, never from the module path or a public symbol, so
/// nothing here opens a guessable route to the private bindings.
pub fn defsite_deps(rules: &Sexp, def_env: &Gc<Env>) -> Vec<DefsiteDep> {
    let list = match rules {
        Sexp::List(l, _) => l,
        _ => return Vec::new(),
    };
    let literals: Vec<String> = match list.get(1) {
        Some(Sexp::List(l, _)) | Some(Sexp::Vector(l, _)) => l
            .iter()
            .filter_map(|item| match item {
                Sexp::Symbol(s, _) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut deps: Vec<DefsiteDep> = Vec::new();
    for clause in list.iter().skip(2) {
        let Some((items, template)) = clause_pair(clause) else {
            continue;
        };
        let pattern = &items[0];
        let mut pattern_syms = Vec::new();
        pattern_symbols(pattern, &literals, &mut pattern_syms);
        let mut idents = Vec::new();
        template_free_idents(template, &literals, &pattern_syms, &mut idents);
        for ident in idents {
            if deps.iter().any(|d| d.ident == ident) {
                continue;
            }
            if let Some((fn_value, value)) = defsite_slots(&ident, def_env) {
                deps.push(DefsiteDep {
                    operational: defsite_key(&ident, def_env),
                    ident,
                    fn_value,
                    value,
                });
            }
        }
    }
    deps
}

// ── 3. lowering: back to plain Sexp ─────────────────────────────────

/// Lower the tree to plain `Sexp`. Template-origin spans are dropped —
/// fabricated expansions carry no spans, so runtime errors attribute to
/// the call site exactly like `defmacro` expansions (whose output is
/// data). Caller subtrees lower verbatim, keeping caller spans.
fn lower(tree: &HNode) -> Result<Sexp, EvalError> {
    Ok(match tree {
        HNode::Ident { name, ctx } if ctx.role == IdentRole::Defsite => {
            Sexp::DsRef(name.clone(), None)
        }
        HNode::Ident { name, .. } => Sexp::Symbol(name.clone(), None),
        HNode::Caller(sexp) => sexp.clone(),
        HNode::Lit(sexp) => {
            let mut stripped = sexp.clone();
            stripped = stripped.with_span(None);
            stripped
        }
        HNode::List(items) => {
            let mut out = im::Vector::new();
            for item in items {
                out.push_back(lower(item)?);
            }
            Sexp::List(out, None)
        }
        HNode::Vector(items) => {
            let mut out = im::Vector::new();
            for item in items {
                out.push_back(lower(item)?);
            }
            Sexp::Vector(out, None)
        }
        HNode::Set(items) => {
            let mut out = im::Vector::new();
            for item in items {
                out.push_back(lower(item)?);
            }
            Sexp::Set(out, None)
        }
        HNode::Map(pairs) => {
            let mut out = im::Vector::new();
            for (k, v) in pairs {
                let key = lower(k)?;
                let value = lower(v)?;
                out.push_back((key, value));
            }
            Sexp::Map(out, None)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(src: &str) -> Sexp {
        // read_program_with_source keeps spans; the hygiene layer's
        // def-site behavior rides them.
        crate::reader::reader::read_program_with_source(src, crate::span::SourceId(0))
            .expect("read")
            .into_iter()
            .next()
            .unwrap()
    }

    fn expand(rules_src: &str, args: &[&str]) -> String {
        let rules = one(rules_src);
        let args: Vec<Sexp> = args.iter().map(|a| one(a)).collect();
        expand_hygienic_rules(&rules, &args)
            .unwrap_or_else(|e| panic!("expand failed: {e}"))
            .to_string()
    }

    const SWAP: &str =
        "(defsyntax-rules () ((swap! a b) (let ((tmp a)) (do (set! a b) (set! b tmp)))))";

    #[test]
    fn template_binders_rename_consistently_and_caller_data_stays() {
        let out = expand(SWAP, &["x", "y"]);
        // The template's tmp binder renames; its use pairs with it.
        // set! stays verbatim; x/y lower verbatim.
        assert!(out.starts_with("(let ((tmp__hyg_"), "got {out}");
        assert!(out.contains("(set! y tmp__hyg_"), "got {out}");
        assert!(out.contains("(set! x y)"), "got {out}");
        let binder = out
            .split("((")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .unwrap()
            .to_string();
        let tail = [binder.as_str(), ")))"].concat();
        assert!(out.ends_with(&tail), "got {out}");
    }

    #[test]
    fn caller_symbol_colliding_with_template_binder_is_not_renamed() {
        // The caller substitutes a symbol spelled like the template's
        // own binder — opacity means the substituted spelling survives
        // untouched while the template binder renames.
        let out = expand(SWAP, &["tmp", "b"]);
        assert!(out.contains("(set! tmp b)"), "got {out}");
        assert!(out.starts_with("(let ((tmp__hyg_"), "got {out}");
    }

    #[test]
    fn free_references_resolve_and_def_site_rides_the_head() {
        let rules = one("(defsyntax-rules () ((pair-with x) (list (helper x) x)))");
        let args = vec![one("21")];
        let out = expand_hygienic_rules(&rules, &args).unwrap();
        assert_eq!(out.to_string(), "(list (helper 21) 21)");
        if let Sexp::Symbol(_, span) = &match &rules {
            Sexp::List(items, _) => items[0].clone(),
            _ => unreachable!(),
        } {
            assert!(span.is_some(), "def site rides the rules head");
        }
    }

    #[test]
    fn no_matching_clause_carries_the_definition_span() {
        // A genuinely non-matching shape: the clause wants a two-element
        // list, the call passes a number. (An arg-count shortfall is the
        // typed arity refusal instead — see arity_or_no_clause.)
        let rules = one("(defsyntax-rules () (((a b) c) c))");
        let args = vec![one("5")];
        let err = expand_hygienic_rules(&rules, &args).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("no matching defsyntax clause"), "{text}");
        assert!(text.contains("at line 1, col 2"), "{text}");
    }

    #[test]
    fn operational_names_are_unique_across_legacy_and_hygienic_expansion() {
        // The legacy syntax-rules renamer and the hygiene layer draw
        // from ONE process-wide serial, so a legacy expansion nested in
        // a hygienic one (or two hygienic expansions of the same macro)
        // never mint the same operational name for two different
        // binders. Same spelling, different binders, no capture.
        let legacy = crate::macros::expand_syntax_rules(
            &one("(syntax-rules () ((sw a b) (let ((tmp a)) (do (set! a b) (set! b tmp)))))"),
            &[one("x"), one("y")],
        )
        .unwrap();
        let hyg = expand(
            "(defsyntax-rules () ((_ a b) (let ((tmp a)) (+ tmp b))))",
            &["x", "y"],
        );
        let legacy_temp = legacy.to_string();
        let legacy_name = legacy_temp
            .split("tmp__hyg_")
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .unwrap()
            .to_string();
        let hyg_name = hyg
            .split("tmp__hyg_")
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .unwrap()
            .to_string();
        assert_ne!(
            legacy_name, hyg_name,
            "legacy and hygienic expansions must not share an operational name"
        );
        // Two expansions of the same hygienic macro mint different names.
        let second = expand(
            "(defsyntax-rules () ((_ a b) (let ((tmp a)) (+ tmp b))))",
            &["x", "y"],
        );
        let second_name = second
            .split("tmp__hyg_")
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .unwrap()
            .to_string();
        assert_ne!(
            hyg_name, second_name,
            "two expansions of one macro must not share an operational name"
        );
    }

    #[test]
    fn gensym_substituted_binder_is_verbatim() {
        // A gensym'd symbol substituted into a binder position keeps its
        // fresh name; references substituted beside it pair by spelling.
        let out = expand(
            "(defsyntax-rules () ((bind name expr body) (let ((name expr)) body)))",
            &["t-9", "5", "(+ t-9 t-9)"],
        );
        assert_eq!(out, "(let ((t-9 5)) (+ t-9 t-9))");
    }

    #[test]
    fn ellipsis_splices_caller_data_verbatim() {
        // The repeated segment is matched caller data: it keeps its own
        // spelling, even when it collides with the pattern variable's
        // name. Re-walking it with the bindings in scope substituted the
        // caller's x with the bound value.
        let out = expand(
            "(defsyntax-rules () ((_ x rest ...) (list x rest ...)))",
            &["1", "(fn (x) (* x x))"],
        );
        assert_eq!(out, "(list 1 (fn (x) (* x x)))");
    }

    // ── definition-site resolution (ADR-087 定义处卫生) ────────────

    use crate::value::Value;

    fn def_env_with(slots: &[(&str, Value)]) -> Gc<Env> {
        let env = Gc::new(Env::new(None));
        for (name, value) in slots {
            env.set_fn((*name).to_string(), value.clone());
        }
        env
    }
    fn ds_key(env: &Gc<Env>, name: &str) -> String {
        format!("{name}{}ds-env{}", crate::hygiene::DEFSITE_MARK, env.id())
    }
    fn expand_in(def_env: Option<&Gc<Env>>, rules_src: &str, args: &[&str]) -> String {
        let rules = one(rules_src);
        let args: Vec<Sexp> = args.iter().map(|a| one(a)).collect();
        expand_hygienic_rules_in(&rules, &args, def_env)
            .unwrap_or_else(|e| panic!("expand failed: {e}"))
            .to_string()
    }

    #[test]
    fn free_reference_to_a_defsite_private_helper_binds_to_the_definition_env() {
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call x) (helper x)))",
            &["21"],
        );
        let key = ds_key(&env, "helper");
        assert_eq!(out, format!("({key} 21)"), "got {out}");
        // The private binding lives ONLY in the definition env's lane —
        // never in a public namespace, a caller scope or the global env.
        assert_eq!(
            env.get_defsite_owned(&key),
            Some((Some(Value::Integer(1)), None))
        );
        assert_eq!(env.get_fn_owned(&key), None);
    }

    #[test]
    fn unowned_free_reference_keeps_the_frozen_call_site_reading() {
        let env = def_env_with(&[("other", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call x) (helper x)))",
            &["21"],
        );
        assert_eq!(out, "(helper 21)");
        // No definition env attached: the pre-defsite reading, unchanged.
        let out = expand_in(None, "(defsyntax-rules () ((call x) (helper x)))", &["21"]);
        assert_eq!(out, "(helper 21)");
    }

    #[test]
    fn consumer_binding_cannot_capture_a_defsite_reference() {
        // The macro body binds its own local AND references the
        // definition env's private helper; a consumer binding spelled
        // `helper` never enters the picture — the reference lowers to
        // the operational spelling.
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call x) (let ((local 1)) (helper local))))",
            &["2"],
        );
        assert!(out.starts_with("(let ((local__hyg_"), "got {out}");
        assert!(
            out.contains(&format!("({} local__hyg_", ds_key(&env, "helper"))),
            "got {out}"
        );
    }

    #[test]
    fn quoted_template_data_is_not_defsite_renamed() {
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call x) (list 'helper x)))",
            &["21"],
        );
        assert_eq!(out, "(list (quote helper) 21)");
    }

    #[test]
    fn caller_data_colliding_with_a_defsite_name_stays_verbatim() {
        // The caller substitutes its own `helper` symbol as DATA —
        // opacity wins: the substituted spelling resolves at the call
        // site while the template's own free reference binds at the
        // definition site.
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call f x) (helper (f x))))",
            &["(fn (v) v)", "helper"],
        );
        assert_eq!(
            out,
            format!("({} ((fn (v) v) helper))", ds_key(&env, "helper"))
        );
    }
    #[test]
    fn defsite_deps_reports_owned_bindings_for_the_require_install() {
        let env = Gc::new(Env::new(None));
        env.set_fn("hidden-helper".into(), Value::Integer(7));
        env.set("tagged".into(), Value::Integer(8));
        let rules =
            one("(defsyntax-rules () ((m x) (list (hidden-helper x) tagged (list 'quoted))))");
        let deps = defsite_deps(&rules, &env);
        let idents: Vec<&str> = deps.iter().map(|d| d.ident.as_str()).collect();
        assert_eq!(idents, vec!["hidden-helper", "tagged"]);
        assert_eq!(deps[0].operational, ds_key(&env, "hidden-helper"));
        assert_eq!(deps[0].fn_value, Some(Value::Integer(7)));
        assert_eq!(deps[1].value, Some(Value::Integer(8)));
        // Pattern variables and quoted template data are not deps.
        let rules = one("(defsyntax-rules () ((m x) (list x (quote helper))))");
        assert!(defsite_deps(&rules, &env).is_empty());
    }

    // ── quote/quasiquote depth (mirrors quasi in special/data.rs) ──

    #[test]
    fn depth1_unquote_in_a_template_is_defsite_code() {
        // `` `(tag ,(helper x)) `` — the caller's evaluation of the
        // expansion runs the unquoted form, so the template's free
        // reference inside it is a defsite reference, not frozen data.
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call x) (list (quasiquote (tag (unquote (helper x)))))))",
            &["21"],
        );
        assert_eq!(
            out,
            format!(
                "(list (quasiquote (tag (unquote ({} 21)))))",
                ds_key(&env, "helper")
            ),
            "got {out}"
        );
    }

    #[test]
    fn depth1_unquote_splicing_is_defsite_code_too() {
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call x) (list (quasiquote (tag (unquote-splicing (helper x)))))))",
            &["21"],
        );
        assert_eq!(
            out,
            format!(
                "(list (quasiquote (tag (unquote-splicing ({} 21)))))",
                ds_key(&env, "helper")
            ),
            "got {out}"
        );
    }

    #[test]
    fn nested_backquote_inactive_unquote_stays_data() {
        // The inner unquote sits under TWO backquotes: inactive at this
        // depth, rebuilt literally — `helper` stays a data symbol, the
        // exact reading quasi in data.rs gives the same shape.
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call x) (list (quasiquote (outer (quasiquote (inner (unquote (helper x)))))))))",
            &["21"],
        );
        assert_eq!(
            out, "(list (quasiquote (outer (quasiquote (inner (unquote (helper 21)))))))",
            "got {out}"
        );
    }

    #[test]
    fn quoted_data_inside_a_quasiquote_stays_data() {
        // Quote is opaque at every depth: the quoted helper inside the
        // quasiquote is never a reference even though an active unquote
        // sits beside it.
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((call x) (list (quasiquote (tag (quote helper) (unquote (helper x)))))))",
            &["21"],
        );
        assert_eq!(
            out,
            format!(
                "(list (quasiquote (tag (quote helper) (unquote ({} 21)))))",
                ds_key(&env, "helper")
            ),
            "got {out}"
        );
    }

    #[test]
    fn defsite_deps_tracks_quasiquote_depth() {
        // The require-install path must agree with the expander: an
        // active depth-1 unquote reference IS a dep, an inactive nested
        // -backquote one is not.
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let active =
            one("(defsyntax-rules () ((m x) (list (quasiquote (tag (unquote (helper x)))))))");
        let idents: Vec<String> = defsite_deps(&active, &env)
            .into_iter()
            .map(|d| d.ident)
            .collect();
        assert_eq!(idents, vec!["helper".to_string()]);
        let inactive = one(
            "(defsyntax-rules () ((m x) (list (quasiquote (outer (quasiquote (inner (unquote (helper x)))))))))",
        );
        assert!(defsite_deps(&inactive, &env).is_empty());
    }

    #[test]
    fn restart_case_and_with_handlers_preserve_clause_tags_and_params() {
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out_rc = expand_in(
            Some(&env),
            "(defsyntax-rules () ((m e) (%restart-case e (retry (x) (helper x)))))",
            &["v"],
        );
        assert!(
            out_rc.starts_with("(%restart-case v (retry (x__hyg_"),
            "got {out_rc}"
        );
        assert!(out_rc.contains(&ds_key(&env, "helper")), "got {out_rc}");

        let out_wh = expand_in(
            Some(&env),
            "(defsyntax-rules () ((m e) (%with-handlers ((my-err (fn (c) (helper c)))) e)))",
            &["v"],
        );
        assert!(
            out_wh.starts_with("(%with-handlers ((my-err (fn (c__hyg_"),
            "got {out_wh}"
        );
        assert!(out_wh.contains(&ds_key(&env, "helper")), "got {out_wh}");
    }

    #[test]
    fn defmethod_preserves_target_name_specializes_params_and_resolves_in_layer() {
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((m) (defmethod draw ((x shape)) (helper x))))",
            &[],
        );
        assert!(
            out.starts_with("(defmethod draw ((x__hyg_"),
            "defmethod target name must not be renamed as a fresh binder: {out}"
        );
        assert!(out.contains(" shape)"), "got {out}");
        assert!(out.contains(&ds_key(&env, "helper")), "got {out}");

        let out_layer = expand_in(
            Some(&env),
            "(defsyntax-rules () ((m) (defmethod draw :around ((x shape)) :in x (helper x))))",
            &[],
        );
        assert!(
            out_layer.starts_with("(defmethod draw :around ((x__hyg_"),
            "got {out_layer}"
        );
        assert!(
            out_layer.contains(":in x ("),
            ":in Layer must resolve in outer scope, not be captured by param x: {out_layer}"
        );
    }

    #[test]
    fn def_function_slot_introduces_recursive_function_binder() {
        let env = def_env_with(&[("helper", Value::Integer(1))]);
        let out = expand_in(
            Some(&env),
            "(defsyntax-rules () ((m) (def (function rec) (fn (x) (if (= x 0) (helper) (rec (- x 1)))))))",
            &[],
        );
        assert!(
            out.starts_with("(def (function rec__hyg_"),
            "def #'name should rename binder in function slot: {out}"
        );
        assert!(out.contains(&ds_key(&env, "helper")), "got {out}");
    }
}
