//! ADR-089 §2.3: the Assembly declaration seam — the private compiler
//! seam the `defassembly` / `with-assembly` expansions generate calls to.
//!
//! A `defassembly` binds an OPAQUE declaration object, not a plain map:
//! the object carries a VM-minted identity (`zos_object_eq` compares
//! identity + class name, and a `Value::Object` clone shares the cell),
//! so a caller-side copy of the binding IS the declaration, while a
//! user-constructed or copy-modified map can never impersonate a
//! registered one — no field it can spell mints a declaration. There is
//! no user-visible constructor: only the seal marker route below mints
//! one, and that route is a defsite-lane marker key no source spelling
//! can carry (the `,` mark).
//!
//! Every declaration also carries its VERSION, and a `with-assembly`
//! expansion emits ONE declaration check per referenced assembly BEFORE
//! its first dynamic lane opens (never per call, never per lane): the
//! check resolves the assembly through its own global binding, verifies
//! the live binding IS the current registered declaration, verifies the
//! compiled version pin against the live declaration, and RETURNS the
//! verified declaration — every dynamic lane read of that assembly then
//! takes the verified value, never a name re-resolved mid-frame, so a
//! thunk-install side effect cannot mix a second generation into an
//! already-verified frame.
//!
//! The version pin is explicit about its source (no clock, no
//! randomness — a timestamp nonce is both deterministic-hostile and
//! clock-less on wasm):
//!
//! - `locked:{durable key}` — the owning env's module identity is
//!   digest-backed (a locked pack whose lock tuple carries the content
//!   sha256, ADR-087 D5.3). The digest pins the module content, so the
//!   same locked declaration reloaded across artifacts and processes
//!   matches legitimately: this is the portable identity.
//! - `local:env{N}` — no digest-backed durable identity (a script env,
//!   or a project-tree module whose display path alone cannot
//!   distinguish a same-path revision). The declaration is
//!   process-local by construction; a pin that says `local:` only ever
//!   matches the same process, and there the VM-minted declaration
//!   ordinal catches a post-compile redefinition. A wire artifact
//!   compiled against a local declaration refuses with a typed
//!   identity mismatch — never a later symbol-not-found.
use crate::error::EvalError;
use crate::gc::{Gc, Trace};
use crate::value::Value;
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;

/// The opaque `defassembly` declaration: the single source of truth for
/// one assembly's lanes and version. Lives behind `Value::Object`, so
/// its equality is identity-based and unforgeable by user data.
#[derive(Debug)]
pub(crate) struct AssemblyDeclaration {
    header: crate::zos::object::ObjectHeader,
    name: String,
    /// The compile-time tag lanes: `[tag, handler-value]` pairs captured
    /// at definition time (the values the syntax frame installs).
    syntax: Vec<Value>,
    tags: Vec<Value>,
    /// The dynamic lanes: the layer identities and first-class handler
    /// closures captured ONCE in the definition scope, read back at the
    /// use site through the trusted lane head.
    layers: Vec<Value>,
    handlers: Vec<Value>,
    /// The VM-minted declaration ordinal (a bare monotonic counter — no
    /// clock, no randomness). Process-local: it distinguishes a
    /// post-compile redefinition inside one process.
    decl: u64,
    /// The explicit version source: `locked:{durable key}` when the
    /// owning env's module identity is digest-backed (portable,
    /// content-linked), `local:env{N}` otherwise (process-local).
    source: String,
}

impl AssemblyDeclaration {
    fn new(
        name: String,
        syntax: Vec<Value>,
        tags: Vec<Value>,
        layers: Vec<Value>,
        handlers: Vec<Value>,
        decl: u64,
        source: String,
    ) -> Self {
        AssemblyDeclaration {
            header: crate::zos::object::ObjectHeader {
                class: Gc::new(crate::zos::object::Class {
                    version: None,
                    shared: Default::default(),
                    metaclass: Default::default(),
                    sealed: false,
                    doc: Default::default(),
                    name: "Assembly".into(),
                    superclasses: Vec::new(),
                    slots: Vec::new(),
                    cpl: vec!["Assembly".into()],
                }),
                flags: crate::zos::object::ObjectFlags::NONE,
                // ADR-087 决定 3: the declaration is a heap object with
                // its own identity — `eq?` never confuses two
                // declarations, and the registry check below compares
                // identities, not fields.
                identity: Some(crate::value::next_object_identity()),
                persistent_id: None,
            },
            name,
            syntax,
            tags,
            layers,
            handlers,
            decl,
            source,
        }
    }
}

impl crate::zos::object::ZosObject for AssemblyDeclaration {
    fn header(&self) -> &crate::zos::object::ObjectHeader {
        &self.header
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn clone_box(&self) -> Box<dyn crate::zos::object::ZosObject> {
        // The box clone is the LAST-RESORT deep copy; the ordinary
        // `Value::Object` clone shares the cell (ADR-087 决定 3), so a
        // copied assembly binding stays the SAME declaration.
        Box::new(AssemblyDeclaration {
            header: self.header.clone(),
            name: self.name.clone(),
            syntax: self.syntax.clone(),
            tags: self.tags.clone(),
            layers: self.layers.clone(),
            handlers: self.handlers.clone(),
            decl: self.decl,
            source: self.source.clone(),
        })
    }
    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        self.syntax.trace(visit);
        self.tags.trace(visit);
        self.layers.trace(visit);
        self.handlers.trace(visit);
    }
}

impl std::fmt::Display for AssemblyDeclaration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#<Assembly {}>", self.name)
    }
}

/// The declaration ordinal counter: bare, monotonic, no clock and no
/// randomness. Process-local by design — the portable version identity
/// is the declaration's `source`, never this number.
static ASSEMBLY_DECL_COUNTER: AtomicU64 = AtomicU64::new(1);

/// The defsite lane key the declaration registry lives under: the
/// assembly's own name plus the owning env's defsite identity — the
/// same shape `Env::resolve_declaration_owner` derives.
fn assembly_decl_lane(name: &str, identity: &str) -> String {
    format!("{name}{}asm-{}", crate::hygiene::DEFSITE_MARK, identity)
}

/// The declaration's explicit version source, minted from the defining
/// env: `locked:{durable key}` only when the env's durable identity is
/// digest-backed (a locked pack), `local:env{N}` otherwise.
fn declaration_source(engine: &dyn crate::context::EvalEngine) -> String {
    let env = engine.env();
    if env.durable_identity_locked() {
        if let Some(key) = env.durable_identity() {
            return format!("locked:{key}");
        }
    }
    format!("local:env{}", env.id())
}

fn incompatible(name: &str, detail: String) -> EvalError {
    EvalError::custom(format!("incompatible assembly version: {name} {detail}"))
}

fn declaration<'a>(name: &str, value: &'a Value) -> Result<&'a AssemblyDeclaration, EvalError> {
    let Value::Object(object) = value else {
        return Err(EvalError::custom(format!(
            "{name} is not a defassembly value: got a {}",
            value.value_type()
        )));
    };
    match object
        .inner()
        .as_any()
        .downcast_ref::<AssemblyDeclaration>()
    {
        Some(declaration) => Ok(declaration),
        None => Err(EvalError::custom(format!(
            "{name} is not a defassembly value: got a {}",
            object.inner().header().class.name
        ))),
    }
}
/// `(compiler/assembly-seal 'Name {map})` — the defassembly lowering's
/// ONE declaration-minting step. Mints the declaration object (lanes
/// captured, ordinal stamped, explicit source derived from the defining
/// env), registers it in the OWNING env's defsite lane — the registry
/// lives where the declaration lives, keeps only the current
/// registration (a redefinition replaces the entry), and dies with the
/// env — and returns the object the name binds. User data can copy an
/// existing declaration's binding (it then IS that declaration) but can
/// never mint or forge a fresh one.
pub(crate) fn assembly_seal(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let name = match &args[0] {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "assembly name symbol",
                other.value_type(),
            ));
        }
    };
    let Value::Map(map) = &args[1] else {
        return Err(EvalError::type_error(
            "a defassembly value",
            args[1].value_type(),
        ));
    };
    if !map
        .get(&Value::Keyword("zio--assembly".into()))
        .is_some_and(|v| matches!(v, Value::Boolean(true)))
    {
        return Err(EvalError::type_error(
            "a defassembly value",
            args[1].value_type(),
        ));
    }
    let lane = |key: &str| -> Result<Vec<Value>, EvalError> {
        match map.get(&Value::Keyword(key.into())) {
            Some(Value::Vector(items)) => Ok(items.iter().cloned().collect()),
            _ => Err(EvalError::custom(format!(
                "defassembly value is malformed: :{key} must be a vector"
            ))),
        }
    };
    let syntax = lane("syntax")?;
    let tags = lane("tags")?;
    let layers = lane("layers")?;
    let handlers = lane("handlers")?;
    let decl = ASSEMBLY_DECL_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let source = declaration_source(engine);
    let declaration = Box::new(AssemblyDeclaration::new(
        (name.clone()).to_string(),
        syntax,
        tags,
        layers,
        handlers,
        decl,
        source,
    ));
    let sealed = Value::object(declaration);
    let identity = engine.env().defsite_identity();
    engine.env().set_defsite(
        &assembly_decl_lane(&name, &identity),
        None,
        Some(sealed.clone()),
    );
    Ok(sealed)
}
/// `(compiler/assembly-view value 'Name)` — the compile face's data
/// reader. The compile face cannot destructure an opaque declaration,
/// so it asks for the plain data view: the four lanes (the tag lanes as
/// `[tag handler-value]` pairs, the dynamic lanes as the captured
/// vectors) plus the version pair (`:decl`, `:source`) the expansion
/// pins into the emitted check. Refuses anything that is not a
/// registered declaration object, with the assembly's name.
pub(crate) fn assembly_view(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let name = match &args[1] {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "assembly name symbol",
                other.value_type(),
            ));
        }
    };
    let declaration = declaration(&name, &args[0])?;
    let mut view = im::HashMap::new();
    view.insert(
        Value::Keyword("name".into()),
        Value::String((declaration.name.clone()).into()),
    );
    view.insert(
        Value::Keyword("syntax".into()),
        Value::Vector(std::sync::Arc::new(
            declaration.syntax.iter().cloned().collect(),
        )),
    );
    view.insert(
        Value::Keyword("tags".into()),
        Value::Vector(std::sync::Arc::new(
            declaration.tags.iter().cloned().collect(),
        )),
    );
    view.insert(
        Value::Keyword("layers".into()),
        Value::Vector(std::sync::Arc::new(
            declaration.layers.iter().cloned().collect(),
        )),
    );
    view.insert(
        Value::Keyword("handlers".into()),
        Value::Vector(std::sync::Arc::new(
            declaration.handlers.iter().cloned().collect(),
        )),
    );
    view.insert(
        Value::Keyword("decl".into()),
        Value::Integer(declaration.decl as i64),
    );
    view.insert(
        Value::Keyword("source".into()),
        Value::String((declaration.source.clone()).into()),
    );
    Ok(Value::Map(std::sync::Arc::new(view)))
}

/// `(compiler/assembly-check 'Name pinned-decl pinned-source)` — the
/// SINGLE declaration read/verify every `with-assembly` expansion emits
/// per referenced assembly, BEFORE its first dynamic lane opens. The
/// pinned pair is what the COMPILE face resolved; the live binding must
/// be the registered declaration of that same version, or the body
/// refuses before any layer/handler/body runs. Returns the verified
/// declaration: every dynamic lane read of this assembly takes it, so
/// no later side effect can mix a second generation into the frame.
pub(crate) fn assembly_check(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let name = match &args[0] {
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "assembly name symbol",
                other.value_type(),
            ));
        }
    };
    let pinned_decl = match &args[1] {
        Value::Integer(i) if *i >= 0 => *i as u64,
        other => {
            return Err(EvalError::type_error(
                "a declaration ordinal",
                other.value_type(),
            ));
        }
    };
    let pinned_source = match &args[2] {
        Value::String(s) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "a declaration source",
                other.value_type(),
            ));
        }
    };
    // The runtime twin of the compile face's `interpreter/env :lookup`:
    // the assembly's own global binding, never a caller lexical.
    let live = engine
        .env()
        .get_checked(&name)?
        .ok_or_else(|| EvalError::custom(format!("assembly {name} is not defined")))?;
    let declaration = declaration(&name, &live)?;
    // The declaration registry lives in the OWNING env: the live
    // binding must BE the current registered declaration — a rebind to
    // a stale copy or a forged map refuses. Object equality is
    // identity-based, so a field-for value can never pass.
    let Some((_, registered)) = engine.env().resolve_declaration_owner(&name) else {
        return Err(incompatible(
            &name,
            "has no owning declaration registration".into(),
        ));
    };
    let Some(registered) = registered else {
        return Err(incompatible(
            &name,
            "is not a sealed defassembly declaration".into(),
        ));
    };
    if registered != live {
        return Err(incompatible(
            &name,
            "was rebound away from its registered declaration".into(),
        ));
    }
    // The version: the explicit source first — it decides portability.
    if declaration.source != pinned_source {
        let portable = |source: &str| source.starts_with("locked:");
        let detail = if !portable(&pinned_source) || !portable(&declaration.source) {
            format!(
                "compiled against identity {:?}, the live identity is {:?} \
                 (a process-local declaration identity is not portable)",
                pinned_source, declaration.source
            )
        } else {
            format!(
                "compiled against locked identity {:?}, the live locked identity is {:?}",
                pinned_source, declaration.source
            )
        };
        return Err(incompatible(&name, detail));
    }
    // A local pin names a declaration minted in THIS process: it holds
    // only while the live declaration is still the compiled one — any
    // later redefinition (same source shape or not) invalidates it. A
    // locked pin is content-linked (the pack digest pins the module
    // content), so it needs no ordinal: the same locked declaration
    // reloads to the same identity across artifacts and processes.
    if pinned_source.starts_with("local:") && declaration.decl != pinned_decl {
        return Err(incompatible(
            &name,
            format!(
                "compiled against declaration {}, the live declaration is {}",
                pinned_decl, declaration.decl
            ),
        ));
    }
    Ok(live)
}

/// `(compiler/assembly-lane declaration key index)` — the trusted lane
/// read. Takes the VERIFIED declaration the pre-check returned (never a
/// name to re-resolve: one verified read serves every dynamic lane of
/// the frame), and returns the whole lane vector (index nil) or the
/// element at that index (typed bounds refusal otherwise).
pub(crate) fn assembly_lane(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let key = match &args[1] {
        Value::Keyword(k) if k == "layers" || k == "handlers" => k.clone(),
        other => {
            return Err(EvalError::type_error(
                ":layers or :handlers",
                other.value_type(),
            ));
        }
    };
    let declaration = declaration("assembly", &args[0])?;
    let lane = match key.as_str() {
        "layers" => &declaration.layers,
        _ => &declaration.handlers,
    };
    match &args[2] {
        Value::Nil => Ok(Value::Vector(std::sync::Arc::new(
            lane.clone().into_iter().collect(),
        ))),
        Value::Integer(i) => {
            let index = usize::try_from(*i)
                .map_err(|_| EvalError::custom("assembly lane index must not be negative"))?;
            lane.get(index)
                .cloned()
                .ok_or_else(|| EvalError::index_out_of_bounds(index, lane.len()))
        }
        other => Err(EvalError::type_error(
            "nil or an integer index",
            other.value_type(),
        )),
    }
}
