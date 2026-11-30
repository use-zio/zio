//! ADR-061 phase 2: the syntax object hygiene layer.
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
//! site (L0 contract, frozen). Only expansion-time failures — a call
//! that matches no clause, a malformed clause — carry the macro
//! *definition* span that rides the rules form's head symbol.
//!
//! `defmacro` never enters this module: its expansion contract
//! (shadowing semantics, `gensym` escape, call-site spans) is frozen as
//! the explicit unhygienic exit.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::span::Span;

/// The head a `defsyntax` body is stored under. `defmacro` bodies use
/// `syntax-rules`; `defsyntax` bodies use this head so the expander can
/// route the two contracts apart. The head symbol carries the
/// definition-site span wherever the creating face preserved one.
pub const HYGIENIC_RULES_HEAD: &str = "defsyntax-rules";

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
    /// Introduced by a macro template in a binder position (绑定引入位:
    /// the macro definition, recorded in `def_site`).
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
    Map(Vec<(HNode, HNode)>),
    /// A non-identifier template atom (numbers, strings, nil, …).
    Lit(Sexp),
}

/// The per-expansion state: generation, definition site, macro name,
/// operational names minted so far, and the binder registry used to
/// pair out-of-scope references with their binder (same leniency the
/// legacy renamer had through its hygiene map).
struct Session {
    generation: u64,
    def_site: Option<Span>,
    macro_name: Option<String>,
    renames: std::collections::HashMap<String, String>,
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
/// to the call site.
pub fn expand_hygienic_rules(rules: &Sexp, args: &[Sexp]) -> Result<Sexp, EvalError> {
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
        renames: std::collections::HashMap::new(),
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
            resolve_tree(&mut tree, &mut session);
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
    arity_or_no_clause(&clauses, args, def_site)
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
    def_site: Option<Span>,
) -> Result<Sexp, EvalError> {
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
            return Err(match def_site {
                Some(span) => error.with_span(span),
                None => error,
            });
        }
        if !any_variadic && got > max_fixed {
            let error = EvalError::wrong_arg_count(max_fixed, got);
            return Err(match def_site {
                Some(span) => error.with_span(span),
                None => error,
            });
        }
    }
    Err(macro_def_error("no matching defsyntax clause", def_site))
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
            // segments hold caller data, so each repetition expands with
            // nothing in scope — but caller data is opaque anyway; the
            // fresh walk exists to keep nested template syntax from
            // inheriting this position's structure.
            if let Sexp::Symbol(var, _) = &items[i] {
                // Ellipsis repetition walks bindings in match order —
                // the order the elements matched in.
                let values: Vec<&Sexp> = bindings
                    .iter()
                    .filter(|(k, _)| k == var)
                    .map(|(_, v)| v)
                    .collect();
                // An unbound variable under ellipsis contributes
                // nothing — same reading the legacy walker had.
                for value in &values {
                    out.push(build_tree(value, bindings, literals, session));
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

/// Resolve the tree: template-introduced binders get operational names,
/// references paired through scope (with the binder registry as the
/// out-of-scope fallback, matching the legacy hygiene-map leniency).
/// Caller subtrees are opaque.
fn resolve_tree(tree: &mut HNode, session: &mut Session) {
    resolve_scoped(tree, session, &mut Scope::default());
}

/// One scope layer: names introduced here, paired to operational names.
#[derive(Default)]
struct Scope {
    layers: Vec<std::collections::HashMap<String, String>>,
}

impl Scope {
    fn lookup(&self, name: &str) -> Option<&String> {
        for layer in self.layers.iter().rev() {
            if let Some(operational) = layer.get(name) {
                return Some(operational);
            }
        }
        None
    }
    fn push(&mut self) {
        self.layers.push(std::collections::HashMap::new());
    }
    fn pop(&mut self) {
        self.layers.pop();
    }
    fn introduce(&mut self, name: &str, operational: &str) {
        if let Some(layer) = self.layers.last_mut() {
            layer.insert(name.to_string(), operational.to_string());
        }
    }
}

fn resolve_scoped(tree: &mut HNode, session: &mut Session, scope: &mut Scope) {
    match tree {
        HNode::Ident { name, ctx } => {
            if ctx.role == IdentRole::Read || name == "_" {
                return;
            }
            if let Some(operational) = scope.lookup(name) {
                *name = operational.clone();
                ctx.role = IdentRole::Use;
            } else if session.renames.contains_key(name) {
                // Out-of-scope reference to a binder this template
                // introduced — pair it with the same operational name
                // (the legacy hygiene-map leniency).
                *name = session.renames[name].clone();
                ctx.role = IdentRole::Use;
            }
        }
        HNode::Caller(_) => {}
        HNode::Lit(_) => {}
        HNode::List(items) | HNode::Vector(items) => resolve_form(items, session, scope),
        HNode::Map(pairs) => {
            for (k, v) in pairs {
                resolve_scoped(k, session, scope);
                resolve_scoped(v, session, scope);
            }
        }
    }
}

/// Resolve a form: binder-introducing heads open scopes around their
/// binder positions; everything else resolves in the enclosing scope.
fn resolve_form(items: &mut [HNode], session: &mut Session, scope: &mut Scope) {
    let head = match items.first() {
        Some(HNode::Ident { name, ctx, .. }) if ctx.role != IdentRole::Read => Some(name.clone()),
        _ => None,
    };
    match head.as_deref() {
        Some(h) if h == "let" || h == "let*" || h == "loop" => {
            if items.len() >= 2 {
                // Bindings vector: binder at even indices, init beside it.
                let bindings_vector = &mut items[1];
                if let HNode::Vector(pairs) | HNode::List(pairs) = bindings_vector {
                    scope.push();
                    for (i, pair) in pairs.iter_mut().enumerate() {
                        if i % 2 == 0 {
                            introduce_binder(pair, session, scope);
                        } else {
                            resolve_scoped(pair, session, scope);
                        }
                    }
                } else {
                    resolve_scoped(bindings_vector, session, scope);
                }
                for item in items.iter_mut().skip(2) {
                    resolve_scoped(item, session, scope);
                }
                scope.pop();
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, session, scope);
                }
            }
        }
        Some(h) if h == "fn" || h == "lambda" => {
            if items.len() >= 2 {
                // Params vector binds for the whole form.
                scope.push();
                if let HNode::Vector(params) | HNode::List(params) = &mut items[1] {
                    for param in params.iter_mut() {
                        introduce_binder(param, session, scope);
                    }
                } else {
                    resolve_scoped(&mut items[1], session, scope);
                }
                for item in items.iter_mut().skip(2) {
                    resolve_scoped(item, session, scope);
                }
                scope.pop();
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, session, scope);
                }
            }
        }
        Some(h) if h == "defn" || h == "defun" => {
            if items.len() >= 3 {
                scope.push();
                introduce_binder(&mut items[1], session, scope);
                if let HNode::Vector(params) | HNode::List(params) = &mut items[2] {
                    for param in params.iter_mut() {
                        introduce_binder(param, session, scope);
                    }
                } else {
                    resolve_scoped(&mut items[2], session, scope);
                }
                for item in items.iter_mut().skip(3) {
                    resolve_scoped(item, session, scope);
                }
                scope.pop();
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, session, scope);
                }
            }
        }
        // The defined name is not visible to its own value expression.
        Some(h) if h == "def" || h == "defmacro" || h == "defsyntax" => {
            if items.len() >= 2 {
                let mut scratch = Scope::default();
                scratch.layers.push(std::collections::HashMap::new());
                introduce_binder(&mut items[1], session, &mut scratch);
                for item in items.iter_mut().skip(2) {
                    resolve_scoped(item, session, scope);
                }
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, session, scope);
                }
            }
        }
        // (multiple-value-bind (n1 n2 ...) value-form body...)
        Some(h) if h == "multiple-value-bind" => {
            if items.len() >= 2 {
                scope.push();
                if let HNode::List(names) | HNode::Vector(names) = &mut items[1] {
                    for name in names.iter_mut() {
                        introduce_binder(name, session, scope);
                    }
                } else {
                    resolve_scoped(&mut items[1], session, scope);
                }
                for item in items.iter_mut().skip(2) {
                    resolve_scoped(item, session, scope);
                }
                scope.pop();
            } else {
                for item in items.iter_mut() {
                    resolve_scoped(item, session, scope);
                }
            }
        }
        _ => {
            for item in items.iter_mut() {
                resolve_scoped(item, session, scope);
            }
        }
    }
}

/// Mint the operational name for a template-introduced binder.
fn introduce_binder(binder: &mut HNode, session: &mut Session, scope: &mut Scope) {
    match binder {
        HNode::Ident { name, ctx } => {
            if ctx.role == IdentRole::Read || name == "_" {
                // Caller data (gensym etc.) or the wildcard: verbatim.
                return;
            }
            if let Some(existing) = scope.lookup(name) {
                *name = existing.clone();
                ctx.role = IdentRole::Use;
                return;
            }
            let serial = next_rename_serial();
            let operational = format!("{name}__hyg_{serial}");
            session.renames.insert(name.clone(), operational.clone());
            *name = operational.clone();
            ctx.role = IdentRole::Binder;
            scope.introduce(name, &operational);
        }
        // Destructuring or caller data in binder position: resolve in
        // place; only template identifiers inside patterns rename.
        other => resolve_scoped(other, session, scope),
    }
}

// ── 3. lowering: back to plain Sexp ─────────────────────────────────

/// Lower the tree to plain `Sexp`. Template-origin spans are dropped —
/// fabricated expansions carry no spans, so runtime errors attribute to
/// the call site exactly like `defmacro` expansions (whose output is
/// data). Caller subtrees lower verbatim, keeping caller spans.
fn lower(tree: &HNode) -> Result<Sexp, EvalError> {
    Ok(match tree {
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
        HNode::Map(pairs) => {
            let mut out = im::HashMap::new();
            for (k, v) in pairs {
                let key = lower(k)?;
                let value = lower(v)?;
                out.insert(key, value);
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
        "(defsyntax-rules () ((swap! a b) (let [tmp a] (do (set! a b) (set! b tmp)))))";

    #[test]
    fn template_binders_rename_consistently_and_caller_data_stays() {
        let out = expand(SWAP, &["x", "y"]);
        // The template's tmp binder renames; its use pairs with it.
        // set! stays verbatim; x/y lower verbatim.
        assert!(out.starts_with("(let [tmp__hyg_"), "got {out}");
        assert!(out.contains("(set! y tmp__hyg_"), "got {out}");
        assert!(out.contains("(set! x y)"), "got {out}");
        let binder = out
            .split('[')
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
        assert!(out.starts_with("(let [tmp__hyg_"), "got {out}");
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
            &one("(syntax-rules () ((sw a b) (let [tmp a] (do (set! a b) (set! b tmp)))))"),
            &[one("x"), one("y")],
        )
        .unwrap();
        let hyg = expand(
            "(defsyntax-rules () ((_ a b) (let [tmp a] (+ tmp b))))",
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
            "(defsyntax-rules () ((_ a b) (let [tmp a] (+ tmp b))))",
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
            "(defsyntax-rules () ((bind name expr body) (let [name expr] body)))",
            &["t-9", "5", "(+ t-9 t-9)"],
        );
        assert_eq!(out, "(let [t-9 5] (+ t-9 t-9))");
    }
}
