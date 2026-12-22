//! The `zio` entry point.
//!
//! Four things live here, and nothing else. A REPL. A script runner. A
//! bounded runner for code the host did not write. And a machine-readable
//! `--emit-framed` mode, because a worker that cannot be spoken to in a
//! known shape is a worker whose output has to be scraped out of stdout
//! with a regular expression.
//!
//! The bounded runner builds a context with no application bindings at
//! all. That is the whole point of it: a host queues a generated
//! candidate, and the candidate must not inherit the queue's ability to
//! publish, write files, or open a socket. Grants are decided by whoever
//! launched the process, never by the source being run.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use zio_core::bootstrap::{
    ModuleRoots, base_env, language_context, language_context_with_graph, language_context_with_io,
};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::harness::{Capability, CapabilitySet};
use zio_core::io::CapturingIoHost;
use zio_core::module::{ForeignPin, PackageGraph, PackageNode};
use zio_core::value::{NativeFn, Value};

mod build_info;
mod bundle;
mod commands;
mod test_runner;
// The lifecycle module consumes the trusted-host providers (check /
// prepare / run pre-validation); lean builds keep the plain run only.
mod foreign_require;
#[cfg(feature = "host-platform")]
mod image_lifecycle;
mod package_manifest;
mod package_target;
mod pkg;
mod pkg_git;
mod source_unit;

// ── Context setup ───────────────────────────────────────────────

fn source_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// A lock selects module identities. Cache directories never become plain
/// search roots or application file grants.
fn project_graph(project: &Path) -> Result<Rc<PackageGraph>, EvalError> {
    let locked = pkg::locked_graph(project).map_err(EvalError::custom)?;
    let mut packs = std::collections::BTreeMap::new();
    for (key, pack) in locked.packs {
        let root = pack.root.canonicalize().map_err(|error| {
            EvalError::custom(format!(
                "locked pack {key} is not materialized at {}: {error}",
                pack.root.display()
            ))
        })?;
        packs.insert(
            key.clone(),
            PackageNode {
                key,
                package: pack.package,
                major: pack.major,
                sha256: pack.sha256,
                root,
                deps: pack.deps,
            },
        );
    }
    Ok(Rc::new(PackageGraph {
        packs,
        roots: locked.roots,
        foreign: locked
            .foreign
            .into_iter()
            .map(|entry| ForeignPin {
                ecosystem: entry.ecosystem,
                package: entry.name,
                version: entry.version,
                integrity: entry.integrity,
            })
            .collect(),
        project_root: locked.project_root,
    }))
}

fn language_parts(
    project: &Path,
    explicit: &[PathBuf],
) -> Result<(ModuleRoots, Option<Rc<PackageGraph>>), EvalError> {
    let graph = project_graph(project)?;
    let mut roots = explicit.to_vec();
    roots.push(project.to_path_buf());
    if let Some(paths) = std::env::var_os("ZIO_PATH") {
        roots.extend(std::env::split_paths(&paths));
    }
    if graph.project_root.is_none() && project != Path::new(".") {
        roots.push(PathBuf::from("."));
    }
    Ok((ModuleRoots::new(roots)?, Some(graph)))
}

/// Build the REPL/script evaluation context. The context owns the
/// SourceMap: every parsed source (script, REPL input, required module,
/// loaded file) registers there so spans resolve against one registry.
fn make_ctx(parts: (ModuleRoots, Option<Rc<PackageGraph>>)) -> Result<EvalContext, EvalError> {
    let (roots, graph) = parts;
    language_context_with_graph(roots, graph)
}

fn repl_ctx_from(parts: (ModuleRoots, Option<Rc<PackageGraph>>)) -> Result<EvalContext, EvalError> {
    let ctx = make_ctx(parts)?;
    // The REPL outlives its inputs; a runaway recursive experiment must
    // report an error, not take the whole session down with the stack.
    ctx.set_depth_ceiling(zio_core::harness::DEFAULT_RUN_DEPTH);
    // ADR-087 D4.5 热重载边界: the REPL is a development run — same-name
    // module re-registration (hot reload) is allowed here and keeps the
    // replace-on-redefine semantics. Script and application contexts
    // keep the production refusal.
    ctx.set_dev_module_reload(true);
    // ADR-012 D4: interactive REPL defaults to :warn on annotated units
    // (warnings go to stderr, never stdout).
    ctx.set_default_typecheck_mode(Some("warn"));
    Ok(ctx)
}

fn repl_ctx_rc() -> Result<Rc<EvalContext>, EvalError> {
    let (roots, graph) = language_parts(Path::new("."), &[])?;
    let ctx = Rc::new(repl_ctx_from((roots, graph.clone()))?);
    // ADR-087 D4.3/D6: the same lock the graph came from arms the
    // native runtime path for scoped foreign module requires.
    if let Some(graph) = &graph {
        foreign_require::install(&ctx, graph, None);
    }
    #[cfg(feature = "js-engine")]
    zio_js::interop::register(Rc::clone(&ctx));
    Ok(ctx)
}

// ── Script runner ───────────────────────────────────────────────

/// Run a script in the language context, without application host bindings.
///
/// `depth_limit` arms the recursion ceiling: `None` uses the CLI default,
/// a named value is used verbatim, and the caller refuses an explicit
/// `0`. The plain path runs the caller's own code, but a stack abort is
/// not a result an interactive caller can act on, so the default is
/// bounded here too.
fn run_script(
    path: &str,
    extra_roots: &[PathBuf],
    depth_limit: Option<u64>,
    step_limit: Option<u64>,
    timeout_ms: Option<u64>,
    grants: &CapabilitySet,
    py: Option<foreign_require::PyGrant>,
    script_args: &[String],
    net: zio_host::transport::NetPolicy,
) -> Result<Value, EvalError> {
    // ADR-091 §3.2: the TCP substrate is installed only when the
    // launcher granted the coarse `network` capability. No grant means
    // no backend, and the effect layer refuses with capability-denied
    // at the perform point — the endpoint allowlist is a second,
    // narrower gate rather than the only one. `None` here means "do not
    // install", so a normal script pays nothing.
    let net = grants.contains(Capability::Network).then_some(net);
    let (source, name) = if path == "-" {
        let mut source = String::new();
        io::stdin()
            .read_to_string(&mut source)
            .map_err(|e| EvalError::custom(format!("cannot read stdin: {e}")))?;
        (source, "stdin.zio".to_string())
    } else {
        (
            std::fs::read_to_string(path)
                .map_err(|e| EvalError::custom(format!("cannot read {path}: {e}")))?,
            path.to_string(),
        )
    };
    let ctx = script_ctx(path, extra_roots, py, net)?;
    // ADR-084 decision 6: the launcher's grants travel with the context
    // so bindings and introspection see one authority state.
    ctx.set_capabilities(grants.clone());
    install_script_bindings(&ctx, grants, script_args);
    // `Some(0)` never reaches here: the caller refuses it so both
    // surfaces share one rule about explicit zero.
    match depth_limit {
        None => ctx.set_depth_ceiling(zio_core::harness::DEFAULT_RUN_DEPTH),
        Some(n) => ctx.set_depth_ceiling(n),
    }
    if let Some(steps) = step_limit {
        ctx.set_step_ceiling(steps);
    }
    if let Some(ms) = timeout_ms {
        ctx.set_deadline(std::time::Duration::from_millis(ms));
    }
    // A script `load`s siblings by relative path for the same reason an
    // application does: the file it was handed may be anywhere, and the
    // files it ships with are next to it.
    if let Some(parent) = Path::new(path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        *ctx.source_dir.borrow_mut() = Some(parent.to_path_buf());
    }
    zio_core::bytecode::run_source(&*ctx, &name, &source)
}

/// A script's own directory is granted first, so a script sitting next to
/// its libraries can `require` them without any ambient configuration.
/// The context is shared so the native JS bindings (J00) can own it and
/// call back into the interpreter from inside a QuickJS callback.
fn script_ctx(
    path: &str,
    extra_roots: &[PathBuf],
    py: Option<foreign_require::PyGrant>,
    net: Option<zio_host::transport::NetPolicy>,
) -> Result<Rc<EvalContext>, EvalError> {
    let project = source_directory(Path::new(path));
    let (roots, graph) = language_parts(project, extra_roots)?;
    // ADR-091 §3.1 script-run assembly, injected at construction so the
    // module loader profile captures the same host the run-time face
    // exposes: the stream face (print/stdin/cwd) and the legacy text/
    // byte file face stay with the base host, so a script's current
    // grants and the loader's source reads are unchanged; the ADR-091
    // FS face (with-file / open-file / read-text / write-text / slurp /
    // spit aliases) delegates to the script-directory-authorized file
    // host — the same Authority openat descriptor boundary the mounts
    // use. The root-level HostIOHandler is installed below as the
    // effect dispatch's no-clause fallback; user handlers may
    // intercept, virtualize or forward, never bypass the host's
    // authority (the check lives inside the authorized host). A lean
    // build has no authorized file host: the FS face stays absent and
    // the first IO perform refuses typed (fail-closed).
    #[cfg(feature = "host-platform")]
    let ctx = {
        let script_dir = project.canonicalize().map_err(|error| {
            EvalError::custom(format!(
                "cannot resolve script authorization root {path}: {error}"
            ))
        })?;
        let files = zio_host::authority_file_host(&script_dir)?;
        // ADR-091 §3.3: the native async FSOpen backend over the SAME
        // authorized open boundary (the queue's workers call this host's
        // `open_file`, so the capability check only moved threads).
        // Constructed, never started — the pool's threads appear only
        // when a scheduler fiber actually opens a file, so a plain CLI
        // invocation that never parks on IO pays nothing.
        let async_fs = zio_host::disk::DiskQueue::new(
            Arc::clone(&files),
            zio_host::disk::DiskConfig::default(),
        )?;
        let ctx = zio_core::bootstrap::language_context_with_io_and_graph(
            roots,
            Arc::new(zio_core::hostio::ScopedFsHost::new(
                Arc::new(zio_core::io::StdIoHost),
                files,
            )),
            graph.clone(),
        )?;
        ctx.set_async_fs(async_fs);
        if let Some(net) = net {
            // ADR-091 §3.2: the native TCP substrate, over the endpoint
            // allowlist the launcher wrote. Constructed, never started —
            // the reactor thread appears only when a socket is actually
            // opened, so a run that never dials pays nothing.
            ctx.set_async_net(zio_host::transport::tcp::TcpNet::new(
                net,
                zio_host::transport::tcp::NetLimits::default(),
            ));
        }
        ctx
    };
    #[cfg(not(feature = "host-platform"))]
    let ctx = make_ctx((roots, graph.clone()))?;
    // ADR-091 §3.1 lazy-once assembly: the script run installs NOTHING
    // eagerly — a normal run must not pay the full-`zio.io` load it
    // never uses (measured ~49s per invocation under `--lib-dir`). The
    // ScopedFsHost composition above is the whole startup IO face; the
    // dispatch's no-clause fallback assembles the root handler once, on
    // the first unmatched real IO op, only when the authoritative
    // `zio.io` module is already loaded. No loadable library → the
    // first IO `perform` refuses typed (fail-closed); a broken library
    // or a failed handler assembly surfaces as a real error.
    let ctx = Rc::new(ctx);
    // ADR-087 D4.3/D6: the same lock the graph came from arms the
    // native runtime path for scoped foreign module requires.
    if let Some(graph) = &graph {
        foreign_require::install(&ctx, graph, py);
    }
    #[cfg(feature = "js-engine")]
    zio_js::interop::register(Rc::clone(&ctx));
    Ok(ctx)
}

// ── Script grants ───────────────────────────────────────────────

/// Parse a comma-separated `--grant` value into the session capability
/// set (ADR-084 decision 1: `CapabilitySet` is the only grant
/// mechanism — there is no parallel script flag).
///
/// The default script surface stays capability-free — that contract is
/// what lets a reviewer read `zio script.zio` as "this can print and
/// compute, nothing else" — so every bit here exists only because the
/// launcher named it. An unknown name is a launcher mistake, not a
/// silently ignored one: the run refuses before the script executes
/// (decision 4), rather than leaving the script to discover the missing
/// capability at the call site.
fn parse_script_grants(spec: &str) -> Result<CapabilitySet, EvalError> {
    let mut grants = CapabilitySet::empty();
    for name in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match Capability::from_script_grant(name) {
            Some(bit) => grants = grants.union(&CapabilitySet::with(bit)),
            None => {
                return Err(EvalError::custom(format!(
                    "invalid-input: unknown --grant {name} (known: argv, exit, js, net)"
                )));
            }
        }
    }
    Ok(grants)
}

/// Parse a launcher-written network endpoint grant.
///
/// The grant names a DIRECTION and an ENDPOINT: `connect=HOST:PORT`,
/// `listen=HOST:PORT`, `accept=HOST:PORT`. The endpoint is an IP
/// literal — a NAME is refused, because the allowlist grants
/// endpoints, and a name can mean a different address tomorrow than
/// it means today. `*` stands for "any address" or "any port", and it
/// is only in force because the launcher wrote it down.
///
/// The default is DENY-ALL: a script that names no grant reaches no
/// endpoint, whatever else it was granted.
fn parse_net_grants(
    spec: &str,
    policy: &mut zio_host::transport::NetPolicy,
) -> Result<(), EvalError> {
    for grant in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        policy.grant_spec(grant)?;
    }
    Ok(())
}

/// Install `host/argv` and `host/exit` on the script context.
///
/// ADR-084 decisions 2/3: capability-gated names are ALWAYS bound. The
/// grant decides whether the call succeeds, not whether the name
/// exists, so an ungranted invocation is a typed `capability-denied` at
/// the call site — never `symbol not found`. The names mirror the
/// `--app` host surface (`contribs/native/host`) so a script promoted
/// to an application keeps its vocabulary.
fn install_script_bindings(ctx: &EvalContext, grants: &CapabilitySet, script_args: &[String]) {
    let argv_granted = grants.contains(Capability::Argv);
    let argv: Vec<String> = script_args.to_vec();
    base_env(ctx).set_fn(
        "host/argv".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("host/argv", move |args, _| {
            if !argv_granted {
                return Err(EvalError::capability_denied(Capability::Argv.name()));
            }
            if !args.is_empty() {
                return Err(EvalError::wrong_arg_count(0, args.len()));
            }
            Ok(Value::Vector(Arc::new(
                argv.iter().map(|arg| Value::String(arg.into())).collect(),
            )))
        }))),
    );

    let exit_granted = grants.contains(Capability::Exit);
    base_env(ctx).set_fn(
        "host/exit".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("host/exit", move |args, _| {
            if !exit_granted {
                return Err(EvalError::capability_denied(Capability::Exit.name()));
            }
            if args.len() != 1 {
                return Err(EvalError::wrong_arg_count(1, args.len()));
            }
            let code = match &args[0] {
                Value::Integer(n) => *n,
                other => {
                    return Err(EvalError::type_error("integer", other.value_type()));
                }
            };
            // Terminate the process itself rather than unwind:
            // the interpreter has no "stop everything cleanly"
            // path, and `std::process::exit` skips destructors
            // exactly like a C `exit(3)` — buffered stdout has
            // been flushed by every print before this call.
            std::process::exit(i32::try_from(code).unwrap_or(1).clamp(0, 255));
        }))),
    );
}

// ── Bounded candidate runner ────────────────────────────────────

/// A run of code the host did not write.
///
/// The ceiling is the host's, not the program's: `0` is refused rather
/// than treated as "unbounded", because the one caller who would pass
/// `0` is the caller who is about to run a candidate that loops.
struct BoundedRun {
    entry: Option<String>,
    step_limit: u64,
    timeout_ms: u64,
    depth_limit: Option<u64>,
    source_name: String,
}

impl BoundedRun {
    /// The ceiling this run arms: the caller's, or the harness default
    /// when none was named. An explicit `0` is refused rather than
    /// treated as "unbounded", mirroring `step_limit`: the caller who
    /// passes `0` is the caller about to run a candidate that recurses
    /// without stopping.
    fn depth_limit(&self) -> Result<u64, EvalError> {
        match self.depth_limit {
            None => Ok(zio_core::harness::DEFAULT_RUN_DEPTH),
            Some(0) => Err(EvalError::custom(
                "invalid-input: --depth-limit must be greater than zero",
            )),
            Some(n) => Ok(n),
        }
    }

    fn step_limit(&self) -> Result<u64, EvalError> {
        if self.step_limit == 0 {
            return Err(EvalError::custom(
                "invalid-input: --step-limit must be greater than zero",
            ));
        }
        Ok(self.step_limit)
    }
}

/// A fresh context for the candidate: language, no application.
///
/// Look up a top-level binding in the context's environment.
fn lookup(ctx: &EvalContext, name: &str) -> Result<Value, EvalError> {
    ctx.env
        .get_fn(name)
        .or_else(|| ctx.env.get(name))
        .ok_or_else(|| EvalError::custom(format!("entry not found: {name}")))
}

/// Call `entry` with no arguments, or with the framed request when the
/// caller asked for one.
///
/// `apply` alone can return a `TailCall` — an entry whose body ends in
/// a call is the normal case, not an error — so the dispatch goes
/// through the trampoline (`call_value`) instead of `into_value`'s
/// panic.
fn call_entry(ctx: &EvalContext, entry: &str, argument: Option<Value>) -> Result<Value, EvalError> {
    let function = lookup(ctx, entry)?;
    let args = match argument {
        Some(value) => vec![value],
        None => Vec::new(),
    };
    zio_core::bytecode::call_value(function, args, ctx)
}

/// Run a candidate and report what actually happened.
///
/// The status is computed here from the real outcome — a refusal and a
/// failure are different facts, and letting the program name its own
/// status would let a failed run report itself as a clean one.
fn run_bounded(run: &BoundedRun, source: &str) -> Value {
    let limit = match run.step_limit() {
        Ok(limit) => limit,
        Err(error) => return envelope("refused", Value::Nil, "", false, &error.to_string(), 0),
    };
    let started = std::time::Instant::now();
    // The candidate prints into this host, not onto the real stdout: the
    // envelope carries the output, and the framed stream stays one
    // NDJSON frame a worker can parse.
    let printed = Arc::new(CapturingIoHost::new());
    let outcome = (|| -> Result<Value, EvalError> {
        let depth_limit = run.depth_limit()?;
        let io: Arc<dyn zio_core::io::IoHost> = printed.clone();
        let ctx = language_context_with_io(ModuleRoots::empty(), io)?;
        ctx.set_step_ceiling(limit);
        ctx.set_depth_ceiling(depth_limit);
        if run.timeout_ms > 0 {
            ctx.set_deadline(std::time::Duration::from_millis(run.timeout_ms));
        }
        zio_core::bytecode::run_source(&ctx, &run.source_name, source)?;
        let value = match &run.entry {
            Some(entry) => call_entry(&ctx, entry, None)?,
            None => Value::Nil,
        };
        // A program that stopped because it ran out of steps did not
        // finish, however happy the result value looks.
        if ctx.steps_spent() >= limit {
            return Err(EvalError::custom("execution stopped: step ceiling reached"));
        }
        if started.elapsed() >= std::time::Duration::from_millis(run.timeout_ms) {
            return Err(EvalError::custom(
                "timeout: candidate exceeded its deadline",
            ));
        }
        Ok(value)
    })();
    const OUTPUT_CAP: usize = 64 * 1024;
    let text = printed.text();
    let (output, truncated) = if text.len() > OUTPUT_CAP {
        let mut cut = OUTPUT_CAP;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        (text[..cut].to_string(), true)
    } else {
        (text, false)
    };
    match outcome {
        Ok(value) => envelope("completed", value, &output, truncated, "", 0),
        Err(error) => {
            let message = error.to_string();
            let status = if message.contains("step ceiling") || message.contains("timeout") {
                "failed"
            } else if message.starts_with("invalid-input:")
                || message.starts_with("capability-denied:")
            {
                "refused"
            } else {
                "failed"
            };
            envelope(status, Value::Nil, &output, truncated, &message, 0)
        }
    }
}

/// The machine-readable result envelope. Keyed maps, so a consumer does
/// not have to know a positional order to read a failure.
fn envelope(
    status: &str,
    result: Value,
    output: &str,
    truncated: bool,
    error: &str,
    steps: u64,
) -> Value {
    let mut entries: Vec<(&str, Value)> = vec![
        ("status", Value::String(status.into())),
        ("result", result),
        ("output", Value::String(output.into())),
        ("output-truncated", Value::Boolean(truncated)),
        ("error", Value::String(error.into())),
        ("steps", Value::Integer(steps as i64)),
    ];
    let mut map = zio_core::im::HashMap::new();
    for (key, value) in entries.drain(..) {
        map.insert(Value::Keyword(key.into()), value);
    }
    Value::Map(Arc::new(map))
}

/// Print one envelope as a single NDJSON line, so a supervisor reading
/// the child's stdout never has to guess where a record ends.
fn emit_framed(value: &Value) {
    // A frame consumer parses NDJSON with a strict JSON parser, so the
    // envelope ships as real JSON — the Zio map printer's `:keyword`
    // spelling is not a frame. The envelope is strings, integers and nil
    // by construction; the fallback turns a serialization surprise into
    // a failed frame rather than a line no consumer can read.
    match zio_core::builtins::json::to_json(value) {
        Ok(json) => println!("{json}"),
        Err(_) => println!(
            r#"{{"status":"failed","result":null,"output":"","output-truncated":false,"error":"result not representable as JSON","steps":0}}"#
        ),
    }
}

// ── Application launch ──────────────────────────────────────────

/// How an installed application is invoked.
///
/// The launcher decides this, not the application source. An app that
/// could name its own store root, its own tensor backend, or its own
/// read roots would be an app that grants itself the authority the host
/// exists to withhold — so every value here arrives as a flag and is
/// handed over as one keyword map.
#[derive(Default)]
struct AppLaunch {
    entry_path: Option<String>,
    app_root: Option<PathBuf>,
    /// Package roots the application resolves `require` against, in
    /// launcher order. A language whose built-in packages and an
    /// application's own packages live in different trees needs both
    /// granted, and a single share would force vendoring one tree into
    /// the other. Each entry is a module root and a read root, exactly
    /// as the single-share form was.
    app_share: Vec<PathBuf>,
    resource_root: Option<PathBuf>,
    /// The directory an application serves its UI assets from.
    web_root: Option<PathBuf>,
    tensor_backend: Option<PathBuf>,
    tensor_python: Option<PathBuf>,
    /// The Python interpreter and NDJSON bridge behind the `py/` family.
    /// Launcher decisions, the same shape as the tensor backend grants:
    /// the application names neither.
    py_python: Option<PathBuf>,
    py_bridge: Option<PathBuf>,
    /// The isolated worker script and the interpreter that execs it.
    /// Both are launcher decisions: the application names neither.
    worker_script: Option<PathBuf>,
    worker_python: Option<PathBuf>,
    /// Extra read-only directories the jail mounts for the worker.
    /// `/usr` and the interpreter's tree are not derivable from any other
    /// flag, and the jail refuses to start without declared mounts.
    worker_mounts: Vec<PathBuf>,
    data_root: Option<PathBuf>,
    bind: Option<String>,
    workers: Option<i64>,
    /// Environment names the application may read. Declared by the
    /// launcher, like every other grant: an app that could name its own
    /// secrets would be reading whatever the process happens to hold.
    env_names: Vec<String>,
    /// Executables granted as sidecars (external agent adapters). They
    /// run without the jail; only launcher-named paths start.
    sidecars: Vec<PathBuf>,
    /// The endpoint allowlist for the native socket substrate. The
    /// launcher writes it down; the application names neither the
    /// endpoints nor the fact that a socket substrate exists. The
    /// default is DENY-ALL: no grant, no endpoint.
    net: zio_host::transport::NetPolicy,
    /// Extra key/value pairs the launcher wants in the config map.
    extra: Vec<(String, String)>,
}

impl AppLaunch {
    /// The keyword map the entry function receives.
    ///
    /// Absent values are omitted rather than sent as nil: an app that
    /// reads `(get config :bind)` and finds a nil is different from one
    /// that finds the key missing, and only the second can tell that
    /// nobody decided.
    fn config(&self, argv: &[String]) -> Value {
        let mut map = zio_core::im::HashMap::new();
        let mut put = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                map.insert(Value::Keyword(key.into()), Value::String(value.into()));
            }
        };
        put(
            "app-root",
            self.app_root.as_ref().map(|p| p.display().to_string()),
        );
        // `:app-share` stays the first share as a plain string because
        // consumers (groiz's launcher plumbing) read it as one; the full
        // ordered grant is `:app-shares`. A single-share launcher sees
        // both spellings carry the same root.
        put(
            "app-share",
            self.app_share.first().map(|p| p.display().to_string()),
        );
        put(
            "resource-root",
            self.resource_root.as_ref().map(|p| p.display().to_string()),
        );
        put(
            "web-root",
            self.web_root.as_ref().map(|p| p.display().to_string()),
        );
        put(
            "tensor-backend",
            self.tensor_backend
                .as_ref()
                .map(|p| p.display().to_string()),
        );
        put(
            "tensor-python",
            self.tensor_python.as_ref().map(|p| p.display().to_string()),
        );
        put(
            "py-python",
            self.py_python.as_ref().map(|p| p.display().to_string()),
        );
        put(
            "py-bridge",
            self.py_bridge.as_ref().map(|p| p.display().to_string()),
        );
        put(
            "worker-script",
            self.worker_script.as_ref().map(|p| p.display().to_string()),
        );
        put(
            "worker-python",
            self.worker_python.as_ref().map(|p| p.display().to_string()),
        );
        put(
            "root",
            self.data_root.as_ref().map(|p| p.display().to_string()),
        );
        // The staging root is derived here rather than named by a fourth
        // flag: it must be a write root, and the launcher granted exactly
        // one write root.
        put(
            "worker-scratch",
            self.data_root
                .as_ref()
                .map(|root| root.join("worker-scratch").display().to_string()),
        );
        put("bind", self.bind.clone());
        // Inserted after the last `put`: the closure holds `map` mutably.
        if !self.worker_mounts.is_empty() {
            map.insert(
                Value::Keyword("worker-mounts".into()),
                string_vector(
                    &self
                        .worker_mounts
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>(),
                ),
            );
        }
        // The full ordered share grant, for launchers that re-issue zio
        // invocations (staged candidates): a config that carried only the
        // single-share spelling would silently drop every root after the
        // first when replayed.
        if !self.app_share.is_empty() {
            map.insert(
                Value::Keyword("app-shares".into()),
                string_vector(
                    &self
                        .app_share
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>(),
                ),
            );
        }
        if let Some(workers) = self.workers {
            map.insert(Value::Keyword("workers".into()), Value::Integer(workers));
        }
        for (key, value) in &self.extra {
            map.insert(Value::Keyword(key.into()), Value::String(value.into()));
        }
        map.insert(Value::Keyword("argv".into()), string_vector(argv));
        Value::Map(Arc::new(map))
    }

    /// The store root, if the launcher named one.
    fn data_root(&self) -> Option<&Path> {
        self.data_root.as_deref()
    }
}

fn string_vector(values: &[String]) -> Value {
    Value::Vector(Arc::new(
        values.iter().map(|v| Value::String(v.into())).collect(),
    ))
}

/// Build the context an application runs in: language, plus exactly the
/// capabilities the launcher granted.
///
/// The roots handed to `HostPolicy` are canonicalized inside `install`,
/// so a symlink pointing out of the store is refused at the moment it
/// is used rather than trusted because it looked local at startup.
fn app_context(
    launch: &AppLaunch,
    extra_roots: &[PathBuf],
    entry: &Path,
    graph: Option<Rc<PackageGraph>>,
) -> Result<EvalContext, EvalError> {
    let mut roots = extra_roots.to_vec();
    if graph.is_some() {
        roots.push(source_directory(entry).to_path_buf());
    }
    for share in &launch.app_share {
        roots.push(share.clone());
    }
    if let Some(app_root) = &launch.app_root {
        roots.push(app_root.clone());
    }
    if let Some(data_root) = launch.data_root() {
        roots.push(data_root.to_path_buf());
    }
    // Installed applications receive only launcher roots, never ZIO_PATH.

    // The host platform is an engine family, not the language surface: a
    // binary built without it refuses the app path instead of running the
    // application with a silently reduced capability set.
    #[cfg(not(feature = "host-platform"))]
    let ctx: EvalContext = {
        let _ = (roots, graph);
        return Err(EvalError::custom(
            "capability-denied: --app requires a zio build with the host-platform feature",
        ));
    };

    #[cfg(feature = "host-platform")]
    let ctx = {
        let mut policy = zio_host::HostPolicy {
            argv: std::env::args().skip(1).collect(),
            network: true,
            process: true,
            // P7-a：应用面授予受限实验会话（host/experiment-*）。用户
            // 代码只在 runner 子进程求值（ADR-048 决定 5）；普通脚本
            // 模式不授——experiments 缺省 false，调用即 capability 错误。
            experiments: true,
            tensor: launch.tensor_backend.is_some(),
            stdio: true,
            // The endpoint allowlist the launcher wrote. The coarse
            // `network` bit above opens the socket door; this says
            // which doors, and it is deny-all until a --grant-net names
            // an endpoint.
            net: launch.net.clone(),
            ..Default::default()
        };
        if let Some(data_root) = launch.data_root() {
            policy.write_roots.push(data_root.to_path_buf());
            policy.read_roots.push(data_root.to_path_buf());
        }
        if let Some(app_root) = &launch.app_root {
            policy.read_roots.push(app_root.clone());
        }
        for share in &launch.app_share {
            policy.read_roots.push(share.clone());
        }
        // The UI tree may sit beside the share rather than inside it, so it
        // is granted on its own.
        if let Some(web_root) = &launch.web_root {
            policy.read_roots.push(web_root.clone());
        }
        // The worker's interpreter and script must be readable by the service
        // to be mounted into the jail, and /usr is what any interpreter links
        // against after pivot_root. These are launcher-decided grants, like
        // the tensor backend: the config map cannot widen them.
        policy.read_roots.push(PathBuf::from("/usr"));
        for mount in &launch.worker_mounts {
            policy.read_roots.push(mount.clone());
        }
        // The tensor backend and its interpreter are granted as fixed paths,
        // and only here. The application passes a config map, but the map
        // cannot widen what was granted: see `tensor::config`.
        if let Some(backend) = &launch.tensor_backend {
            policy.trusted_tensor_backend = Some(backend.clone());
        }
        if let Some(python) = &launch.tensor_python {
            policy.trusted_tensor_python = Some(python.clone());
        }
        // Only the environment names the launcher declares are visible; every
        // other read is refused by the host, so the application cannot widen
        // its own view of the process environment.
        for name in &launch.env_names {
            policy.environment.insert(name.clone());
        }
        // Sidecar grants are exact executable paths the launcher named; the
        // application's own config cannot add to this list.
        policy.sidecars = launch.sidecars.clone();
        // ADR-091 §3 on the application face: the stream IO host serves the
        // same granted roots the host natives do, addressed by absolute
        // mount point. Without this an app's `with-file` was refused while
        // `slurp` worked, because the default context carried the std host
        // only. Mount-only routing makes a path outside every grant a typed
        // refusal instead of a silent in-memory write.
        let mounts = zio_host::external_mounts(&policy)?;
        let files = Arc::new(zio_core::vfs::VfsHost::new_mount_only(mounts)?);
        let ctx = zio_core::bootstrap::language_context_with_io_and_graph(
            ModuleRoots::new(roots)?,
            Arc::new(zio_core::hostio::ScopedFsHost::new(
                Arc::new(zio_core::io::StdIoHost),
                files.clone(),
            )),
            graph,
        )?;
        ctx.set_async_fs(zio_host::disk::DiskQueue::new(
            files,
            zio_host::disk::DiskConfig::default(),
        )?);
        zio_host::install(&ctx, policy)?;
        ctx
    };

    // The py/ family is its own engine grant, independent of the host
    // platform: naming both the interpreter and the bridge installs the
    // sidecar surface; naming neither leaves py/ unbound (fail-closed).
    // A half grant is a launcher mistake, not a default to guess.
    #[cfg(feature = "py-bridge")]
    {
        if launch.py_python.is_some() != launch.py_bridge.is_some() {
            return Err(EvalError::custom(
                "invalid-input: --app-py-python and --app-py-bridge must be granted together",
            ));
        }
        if let (Some(python), Some(bridge)) = (&launch.py_python, &launch.py_bridge) {
            zio_py::install(&ctx, zio_py::PyPolicy::new(python.clone(), bridge.clone()));
        }
    }
    #[cfg(not(feature = "py-bridge"))]
    {
        let _ = (&launch.py_python, &launch.py_bridge);
    }
    Ok(ctx)
}

/// Load the application source and call its declared entry function.
///
/// The entry name is part of the contract between the launcher and the
/// app, so it is passed rather than discovered. An app that ran itself
/// on load would run on a `require` from anywhere.
fn run_app(
    launch: &AppLaunch,
    argv: &[String],
    extra_roots: &[PathBuf],
    grants: &CapabilitySet,
) -> Result<Value, EvalError> {
    let path = launch
        .entry_path
        .as_ref()
        .ok_or_else(|| EvalError::custom("invalid-input: --app requires a path"))?;
    let entry_path = Path::new(path);
    // §11.4-1: an app-kind .zioge container starts from the deliverable —
    // no source tree, no web root on disk; content and static resources
    // serve through the container's own resource region (host/resource-*).
    if entry_path.extension().and_then(|e| e.to_str()) == Some("zioge") {
        let ctx = app_context(launch, extra_roots, entry_path, None)?;
        return run_app_image(launch, entry_path, argv, ctx);
    }
    let project = launch
        .app_root
        .as_deref()
        .unwrap_or_else(|| source_directory(entry_path));
    let graph = project_graph(project)?;
    let ctx = Rc::new(app_context(
        launch,
        extra_roots,
        entry_path,
        Some(graph.clone()),
    )?);
    // Only the explicitly granted `JsEngine` bit crosses into the source
    // application: the script-face grants (argv, exit, net) belong to the
    // script surface, and an application host grants its own. The bit is
    // set before the source runs, because the grant is what the foreign
    // loader re-checks at the require.
    if grants.contains(Capability::JsEngine) {
        ctx.set_capabilities(CapabilitySet::with(Capability::JsEngine));
        // The engine is registered only when the grant is there: an
        // application that was not granted the JS face never sees its
        // entry symbols.
        #[cfg(feature = "js-engine")]
        zio_js::interop::register(Rc::clone(&ctx));
    }
    let py = launch
        .py_python
        .as_ref()
        .zip(launch.py_bridge.as_ref())
        .map(|(python, bridge)| foreign_require::PyGrant {
            python: python.clone(),
            bridge: bridge.clone(),
        });
    foreign_require::install(&ctx, &graph, py);
    let source = std::fs::read_to_string(path)
        .map_err(|error| EvalError::custom(format!("cannot read {path}: {error}")))?;
    // Through the same entry point a script uses, so an app is compiled
    // and executed on the same path as everything else. Calling the
    // interpreter directly here is also what made a large application
    // overflow the stack where the identical program run as a script
    // did not.
    //
    // `source_dir` is set first: an application `load`s its siblings by
    // relative path, and an installed one is launched from wherever the
    // user happens to be.
    if let Some(parent) = Path::new(path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        *ctx.source_dir.borrow_mut() = Some(parent.to_path_buf());
    }
    if std::env::var_os("ZIO_DEBUG_SOURCE_DIR").is_some() {
        eprintln!(
            "[debug] app {path} source_dir {:?}",
            ctx.source_dir.borrow()
        );
    }
    zio_core::bytecode::run_source(&*ctx, path, &source)?;

    let entry = std::env::var("ZIO_APP_ENTRY").map_err(|_| {
        EvalError::custom(
            "invalid-input: ZIO_APP_ENTRY must name the entry function an --app invocation calls",
        )
    })?;
    let function = ctx
        .env
        .get_fn(&entry)
        .or_else(|| ctx.env.get(&entry))
        .ok_or_else(|| EvalError::custom(format!("application does not define {entry}")))?;
    let args = vec![string_vector(argv), launch.config(argv)];
    // Same trampoline as `call_entry`: an entry body ending in a call
    // surfaces as TailCall, and into_value would panic on the normal case.
    zio_core::bytecode::call_value(function, args, &*ctx)
}

/// ADR-045 §11.4-1: start an app-kind `.zioge` from the deliverable.
/// The container's graph restores through the ordinary image path, the
/// host natives arm exactly as the `--app` source path does (same
/// policy), and the manifest's entry runs with `[argv config]` — the
/// same calling contract the source path uses.
fn run_app_image(
    launch: &AppLaunch,
    path: &Path,
    argv: &[String],
    ctx: EvalContext,
) -> Result<Value, EvalError> {
    use zio_core::image::{ImageLimits, restore};
    use zio_zioge as zioge;
    let bytes = std::fs::read(path)
        .map_err(|error| EvalError::custom(format!("cannot read {}: {error}", path.display())))?;
    let product = zioge::open_zioge(bytes, &ImageLimits::default(), "--app container")
        .map_err(|error| EvalError::custom(format!("--app image: {error}")))?;
    if product.manifest.kind != zioge::ImageKind::App {
        return Err(EvalError::custom(format!(
            "invalid-input: --app requires an app-kind container, this manifest declares {:?}",
            product.manifest.kind
        )));
    }
    let entry_name = product
        .manifest
        .entry
        .clone()
        .or_else(|| std::env::var("ZIO_APP_ENTRY").ok())
        .ok_or_else(|| {
            EvalError::custom(
                "invalid-input: the container declares no :entry and ZIO_APP_ENTRY is unset",
            )
        })?;
    // A container image is a frozen deliverable: it has no module root to
    // load from, so the source-dir hint stays unset and the module roots
    // are exactly the launcher's (app-root / share / data-root).
    let roots = restore::restore_image(&ctx, &product.graph, &ImageLimits::default())
        .map_err(|error| EvalError::custom(format!("--app image restore: {error}")))?;
    for (index, value) in roots.iter().enumerate() {
        let name = product
            .graph
            .root_names
            .get(index)
            .cloned()
            .unwrap_or_else(|| format!("root-{index}"));
        // ADR-087 D1: a callable root binds in the function namespace so
        // the entry lookup below resolves it there first; value roots
        // keep the value slot legacy images stored them in. One root,
        // one slot.
        if matches!(
            value,
            Value::Function(_) | Value::NativeFunction(_) | Value::Macro(_)
        ) {
            ctx.env.set_fn(name, value.clone());
        } else {
            ctx.env.set(name, value.clone());
        }
    }
    // Application resources serve from the container itself (§11.4-1):
    // content JSON and static assets read through host/resource-*.
    zio_host::install_image_resources(&ctx, product)?;
    // A launcher-selected entry prefers the Lisp-2 function namespace,
    // while preserving the explicit CLI contract for callable value-slot
    // entries stored in existing applications and images.
    let function = ctx
        .env
        .get_fn(&entry_name)
        .or_else(|| ctx.env.get(&entry_name))
        .ok_or_else(|| {
            EvalError::custom(format!(
                "--app image: the restored environment does not define {entry_name}"
            ))
        })?;
    let args = vec![string_vector(argv), launch.config(argv)];
    zio_core::bytecode::call_value(function, args, &ctx)
}

// ── REPL ────────────────────────────────────────────────────────

fn run_repl() {
    let ctx = match repl_ctx_rc() {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    println!("Zio REPL");
    println!("Press Ctrl+D or type (exit) to quit");

    // ADR-053 REPL history: *3 ← *2 ← *1 ← last value on success; *e
    // records the latest error message. Lisp-1 naming — CL's `*`/`+`/`/`
    // spellings are arithmetic natives here, so the Clojure precedent
    // (*1 *2 *3 *e) carries the feature. Slots start as nil.
    for name in ["*1", "*2", "*3", "*e"] {
        ctx.env.set(name.into(), Value::Nil);
    }

    let mut expr_counter = 0u64;
    loop {
        print!("zio> ");
        io::stdout().flush().unwrap();

        let mut input = String::new();
        match io::stdin().read_line(&mut input) {
            Ok(0) => {
                println!();
                break;
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("Error reading input: {e}");
                break;
            }
        }

        let input = input.trim();
        if input.is_empty() || input == "(exit)" {
            break;
        }

        // ADR-098 decision 3: a bare module form in ordinary REPL input
        // is refused, and the session goes on unchanged. A module is a
        // file; a persistent session loads one by an explicit file
        // require, so the declaration cannot switch the session's
        // environment. Quoted data (`'(module …)`) is not a module
        // form and prints as the data it is.
        if let Ok(forms) = zio_core::reader::reader::read_program(input) {
            if forms.iter().any(source_unit::is_module_form) {
                let message = "invalid-form: a module declaration belongs to a file; \
                               require the module file instead";
                ctx.env.set("*e".into(), Value::String(message.into()));
                eprintln!("Error: {message}");
                continue;
            }
        }

        expr_counter += 1;
        let name = format!("repl:{}", expr_counter);

        // ADR-021: the REPL loads through the same compiled path as
        // scripts — per-form compile→VM — so what you build here is what
        // your program runs. Parse errors surface from the reader inside
        // run_source; defs land in the ambient env across inputs.
        match zio_core::bytecode::run_source(&*ctx, &name, input) {
            Ok(val) => {
                // Successful evaluation shifts the value history; an
                // error never shifts, it only refreshes *e.
                let one = ctx.env.get("*1").unwrap_or(Value::Nil);
                let two = ctx.env.get("*2").unwrap_or(Value::Nil);
                ctx.env.set("*3".into(), two);
                ctx.env.set("*2".into(), one);
                ctx.env.set("*1".into(), val.clone());
                // Pretty-print compound values for readability
                match &val {
                    Value::List(_) | Value::Vector(_) | Value::Map(_) => {
                        let mut output = String::new();
                        let _ = val.pretty_print(&mut output, 0);
                        println!("{output}");
                    }
                    _ => println!("{val}"),
                }
            }
            Err(e) => {
                ctx.env
                    .set("*e".into(), Value::String(format!("{e}").into()));
                eprintln!("Error: {e}");
            }
        }
    }
}

// ── Entry point ─────────────────────────────────────────────────

const USAGE: &str = "Usage: zio [--lib-dir DIR]... [--entry NAME] [--step-limit N] \
[--timeout-ms N] [--emit-framed] [script.zio|-]\n\
       zio --app PATH --app-root DIR [--app-share DIR]... [--app-resource-root DIR]\n\
       \x20        [--app-web-root DIR] [--app-tensor-backend FILE] [--app-tensor-python FILE]\n\
       \x20        [--app-py-python FILE] [--app-py-bridge FILE]\n\
       \x20        [--app-root-dir DIR] [--app-bind ADDR] [--app-workers N] [--app-env NAME]... [--app-sidecar FILE]...\n\
       \x20        [--args ARG]...\n\
       zio pkg init|check|add|remove|update|install|list|pack|verify|search  (usage below)\n\
       zio add|remove|upgrade|install|list|verify|search|init|pack|check\n\
       \x20        top-level shorthand for `zio pkg <command>` (`zio install NAME` = add;\n\
       \x20        `-g`/`--global` manages $ZIO_HOME/global.zio on add/remove/install/upgrade/list)\n\
       zio mcp [ARGS]...    launch the locked mcp pack (stdio passthrough)\n\
       zio version [--json]\n\
       zio self-build [--verify] [--out-dir DIR]\n\
       zio image save PROGRAM.zio -o IMAGE [--root NAME]...\n\
       zio image inspect IMAGE\n\
       zio image run IMAGE [--eval EXPR] [--grant-dir DIR]...\n\
       zio compile PROGRAM.zio -o OUT\n\
       zio build INPUT --target native|browser|wasm-wasi -o APP [--entry NAME] [--module PATH=PATH]...\n\
       \n\
       --entry NAME     call NAME after the source loads, with no arguments (bounded mode)\n\
       --step-limit N   stop after N evaluator steps (opt-in on plain scripts; required with --entry/--emit-framed)\n\
       --timeout-ms N   wall-clock ceiling in ms (opt-in on plain scripts; default 30000 in bounded mode)\n\
       --depth-limit N  max recursion depth (default 100000; 0 is refused)\n\
       --emit-framed    print one NDJSON result envelope instead of the value\n\
       --args ARG       pass ARG to the application entry (repeatable)\n\
       --grant LIST     comma-separated host capabilities for a script run\n\
       \x20                (--grant argv: (host/argv) reads the args after '--';\n\
       \x20                 --grant exit: (host/exit n) terminates with code n;\n\
       \x20                 --grant js: vendored foreign requires run (#js\"pkg\",\n\
       \x20                 ADR-087 D4.3/D6); default: no grants — host/argv,\n\
       \x20                 host/exit and foreign requires refuse with\n\
       \x20                 capability-denied)\n\
       \x20                 --grant js also arms an --app source launch (same\n\
       \x20                 lock, same vendored bytes); the script-face grants\n\
       \x20                 (argv, exit, net) are not handed to an application\n\
       \x20                 --py-python PATH --py-bridge PATH: the launcher grant that\n\
       \x20                 arms pure-Python package requires (#py\"pkg\"); the lock pins\n\
       \x20                 the vendored tree and zio-py.json declares its module and\n\
       \x20                 exports; the interpreter runs -I -S with only that tree\n\
       \x20                --grant-net connect=HOST:PORT,listen=HOST:PORT,accept=HOST:PORT:\n\
       \x20                 the endpoint allowlist for the native TCP substrate;\n\
       \x20                 HOST and PORT are IP literals or *; default: no grant,\n\
       \x20                 no endpoint is reachable in any direction\n\
       '-- ARGS'        script arguments, readable through (host/argv)\n\
       ZIO_APP_ENTRY    the entry function an --app invocation calls (required)\n\
       '-'              read the source from stdin\n";

/// `zio version [--json]` — this binary's build provenance.
fn run_version(args: &[String]) {
    let info = build_info::current();
    if args.iter().any(|arg| arg == "--json") {
        println!("{}", info.to_json());
    } else {
        println!("{info}");
    }
}

/// Build canonical compiler stages and exercise the latest portable compiler.
fn run_self_build(output_dir: &Path, verify: bool) -> Result<(), EvalError> {
    use zio_core::bytecode;
    let ctx = language_context(ModuleRoots::empty())?;
    let build = bytecode::self_build(&ctx)?;
    if build.normalized.len() != 3 || build.modules.len() != 3 {
        return Err(EvalError::custom("self-build did not produce stages 1/2/3"));
    }
    std::fs::create_dir_all(output_dir)
        .map_err(|e| EvalError::custom(format!("create {}: {e}", output_dir.display())))?;
    println!("Stage 0: interpreted Zio frontend -> Stage 1");
    let mut bytes = Vec::with_capacity(3);
    for (index, normalized) in build.normalized.iter().enumerate() {
        let path = output_dir.join(format!("stage-{}.json", index + 1));
        std::fs::write(&path, normalized.as_bytes())
            .map_err(|e| EvalError::custom(format!("write {}: {e}", path.display())))?;
        let stored = std::fs::read(&path)
            .map_err(|e| EvalError::custom(format!("read {}: {e}", path.display())))?;
        if stored != normalized.as_bytes() {
            return Err(EvalError::custom(format!(
                "canonical stage changed after writing {}",
                path.display()
            )));
        }
        println!(
            "Stage {}: {} ({} bytes)",
            index + 1,
            path.display(),
            stored.len()
        );
        bytes.push(stored);
    }
    let equal = bytes[0] == bytes[1] && bytes[1] == bytes[2];
    println!("Stage 1/2/3 canonical bytes equal: {equal}");
    if !build.equal || !equal {
        return Err(EvalError::custom("self-build canonical stages differ"));
    }
    if !verify {
        return Ok(());
    }
    let mut final_ctx = None;
    for (index, stored) in bytes.iter().enumerate() {
        let stage_ctx = language_context(ModuleRoots::empty())?;
        let portable = bytecode::deserialize_module_bytes(stored)?;
        bytecode::install_compiled_compiler(&stage_ctx, &portable)?;
        for name in ["zi-read", "zi-expand", "zi-apply", "zio--compile"] {
            // The frontend installs into the private compiler env (WP-02).
            // B5 (ADR-044): defun helpers land in the function slot — head
            // order with the value slot as the pre-flip fallback.
            if !matches!(stage_ctx.compiler_env.get_fn(name)
                .or_else(|| stage_ctx.compiler_env.get(name)),
                Some(Value::Function(function)) if function.compiled.is_some())
            {
                return Err(EvalError::custom(format!(
                    "stage {} did not install compiled {name}",
                    index + 1
                )));
            }
            println!("Stage {} entry: {name} (compiled)", index + 1);
        }
        final_ctx = Some(stage_ctx);
    }
    let final_ctx =
        final_ctx.ok_or_else(|| EvalError::custom("self-build has no final compiler"))?;
    let answer = "(defun total (xs) (loop ((i 0) (acc 0)) (if (= i (count xs)) acc (recur (+ i 1) (+ acc (nth xs i)))))) (defun adder (k) (fn (x) (+ x k))) {:sum (total [1 2 3 4]) :closure (call (adder 10) 5)}";
    let module = bytecode::compile_source(&final_ctx, "self-build-answer.zio", answer)?;
    let value = bytecode::execute_module(&final_ctx, &module)?;
    let Value::Map(values) = value else {
        return Err(EvalError::custom("self-build known answer is not a map"));
    };
    if values.get(&Value::Keyword("sum".into())) != Some(&Value::Integer(10))
        || values.get(&Value::Keyword("closure".into())) != Some(&Value::Integer(15))
    {
        return Err(EvalError::custom("self-build known answer differs"));
    }
    println!("Known answer: sum=10 closure=15");
    println!("Self-build verified: fresh compiled frontend + exact file bytes");
    Ok(())
}

/// `zio [--flags] [script]` — flags may precede the script path.
fn main() {
    // Run the CLI (including bundled apps such as `zio-lsp`, `zio compile`,
    // and self-hosted compiler stages) on a 64 MiB stack so unoptimized debug
    // builds never hit the OS 8 MiB main-thread limit.
    match std::thread::Builder::new()
        .name("zio-main".to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(run_main)
    {
        Ok(handle) => {
            if let Err(payload) = handle.join() {
                std::panic::resume_unwind(payload);
            }
        }
        Err(_) => run_main(),
    }
}

fn run_main() {
    // A bundled application runs its payload; a plain runtime continues.
    if let Some(result) = bundle::maybe_run_bundled() {
        if let Err(error) = result {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--version") {
        println!("{}", build_info::current());
        return;
    }
    if args.first().is_some_and(|arg| arg == "pkg") {
        if let Err(error) = pkg::run(&args[1..]) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    // Top-level package verbs: `zio add/install/…` are shorthand for
    // the matching `zio pkg …` command. Returns false on a first word
    // that is not a pkg verb, so the script runner below is untouched.
    if args.first().is_some_and(|arg| arg == "check")
        && args[1..]
            .iter()
            .any(|a| a == "--json" || a.ends_with(".zio"))
    {
        std::process::exit(test_runner::run_check(&args[1..]));
    }
    match pkg::run_top_level(&args) {
        Ok(true) => return,
        Ok(false) => {}
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
    }
    if args.first().is_some_and(|arg| arg == "mcp") {
        if let Err(error) = pkg::run_mcp(&args[1..]) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "version") {
        run_version(&args[1..]);
        return;
    }
    if args.first().is_some_and(|arg| arg == "build") {
        if let Err(error) = bundle::run_build(&args[1..]) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "test") {
        std::process::exit(test_runner::run_test(&args[1..]));
    }
    if args.first().is_some_and(|arg| arg == "fmt") {
        if let Err(error) = commands::run_fmt(&args[1..]) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "lsp") {
        std::process::exit(commands::run_lsp(&args[1..]));
    }
    if args.first().is_some_and(|arg| arg == "image") {
        if let Err(error) = commands::run_image(&args[1..]) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "compile") {
        if let Err(error) = commands::run_compile(&args[1..]) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "self-build") {
        let default_dir = Path::new("target/zio-self-build");
        let (verify, output_dir) = match &args[1..] {
            [] => (false, default_dir),
            [flag] if flag == "--verify" => (true, default_dir),
            [flag, path] if flag == "--out-dir" => (false, Path::new(path)),
            [verify, flag, path] if verify == "--verify" && flag == "--out-dir" => {
                (true, Path::new(path))
            }
            [flag, path, verify] if flag == "--out-dir" && verify == "--verify" => {
                (true, Path::new(path))
            }
            _ => {
                eprintln!("Usage: zio self-build [--verify] [--out-dir DIR]");
                std::process::exit(2);
            }
        };
        if let Err(error) = run_self_build(output_dir, verify) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    let mut extra_roots: Vec<PathBuf> = Vec::new();
    let mut script: Option<String> = None;
    let mut grants = CapabilitySet::empty();
    // Everything after `--` belongs to the script: the `--` itself is
    // consumed here so the flag loop cannot eat a script argument that
    // happens to look like a zio flag. Before the `--`, `--` is just
    // another token position — the script path may never be named `--`
    // (that spelling is stdin's), so there is no ambiguity.
    let mut script_args: Vec<String> = Vec::new();
    let mut args_only = false;
    let mut bounded = BoundedRun {
        entry: None,
        step_limit: 0,
        timeout_ms: 30_000,
        depth_limit: None,
        source_name: "candidate.zio".to_string(),
    };
    let mut step_limit_explicit: Option<u64> = None;
    let mut timeout_explicit: Option<u64> = None;
    let mut framed = false;
    let mut launch = AppLaunch::default();
    let mut app_argv: Vec<String> = Vec::new();
    // The Python package grant is the launcher's, and the launcher is this
    // flag loop: naming both paths arms the `#py"…"` require face, naming
    // neither leaves it absent. A manifest, a lock entry or application
    // data can never add one.
    let mut py_python: Option<PathBuf> = None;
    let mut py_bridge: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        if args_only {
            script_args.push(args[i].clone());
            i += 1;
            continue;
        }
        // Parse `--name VALUE` and bare tokens against one cursor. The
        // value sits at a known index, so an arm that reads it does not
        // also have to move the cursor — the two used to move
        // independently, and the script path was silently eaten whenever
        // a flag preceded it.
        let flag = args[i].clone();
        let value_index = i + 1;
        let value = || -> String {
            match args.get(value_index) {
                Some(found) => found.clone(),
                None => {
                    eprintln!("{flag} needs a value\n{USAGE}");
                    std::process::exit(2);
                }
            }
        };
        let path = || -> PathBuf { PathBuf::from(value()) };
        let number = |name: &str| -> i64 {
            match value().parse::<i64>() {
                Ok(parsed) => parsed,
                Err(_) => {
                    eprintln!("{name} needs an integer\n{USAGE}");
                    std::process::exit(2);
                }
            }
        };
        // Every flag here takes a value except `--emit-framed` (a bare
        // marker) and `--` itself (the argv boundary, not a flag with
        // a value — the token after it belongs to the script).
        let takes_value = flag.starts_with("--") && flag != "--emit-framed" && flag != "--";

        match flag.as_str() {
            "--app" => launch.entry_path = Some(value()),
            "--app-root" => launch.app_root = Some(path()),
            "--app-share" => launch.app_share.push(path()),
            "--app-resource-root" => launch.resource_root = Some(path()),
            "--app-web-root" => launch.web_root = Some(path()),
            "--app-tensor-backend" => launch.tensor_backend = Some(path()),
            "--app-tensor-python" => launch.tensor_python = Some(path()),
            "--app-py-python" => launch.py_python = Some(path()),
            "--app-py-bridge" => launch.py_bridge = Some(path()),
            "--app-worker-script" => launch.worker_script = Some(path()),
            "--app-worker-python" => launch.worker_python = Some(path()),
            "--app-worker-mount" => launch.worker_mounts.push(path()),
            "--app-root-dir" => launch.data_root = Some(path()),
            "--app-bind" => launch.bind = Some(value()),
            "--app-workers" => launch.workers = Some(number("--app-workers")),
            "--app-env" => launch.env_names.push(value()),
            "--app-sidecar" => launch.sidecars.push(path()),
            "--args" => app_argv.push(value()),
            "--py-python" => py_python = Some(path()),
            "--py-bridge" => py_bridge = Some(path()),
            "--lib-dir" => extra_roots.push(PathBuf::from(value())),
            "--entry" => bounded.entry = Some(value()),
            "--step-limit" => {
                let n = number("--step-limit").max(0) as u64;
                bounded.step_limit = n;
                step_limit_explicit = Some(n);
            }
            "--timeout-ms" => {
                let ms = number("--timeout-ms").max(0) as u64;
                bounded.timeout_ms = ms;
                timeout_explicit = Some(ms);
            }
            "--depth-limit" => bounded.depth_limit = Some(number("--depth-limit").max(0) as u64),
            "--emit-framed" => framed = true,
            "--grant" => {
                grants = match parse_script_grants(&value()) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        eprintln!("Error: {error}\n{USAGE}");
                        std::process::exit(2);
                    }
                };
            }
            "--grant-net" => {
                if let Err(error) = parse_net_grants(&value(), &mut launch.net) {
                    eprintln!("Error: {error}\n{USAGE}");
                    std::process::exit(2);
                }
            }
            "--" => args_only = true,
            other if other.starts_with("--") => {
                eprintln!("unknown option: {other}\n{USAGE}");
                std::process::exit(2);
            }
            other => {
                if script.is_some() {
                    eprintln!("unexpected argument: {other}\n{USAGE}");
                    std::process::exit(2);
                }
                script = Some(other.to_string());
            }
        }

        // A flag with a value consumed two tokens; anything else one.
        i += if takes_value { 2 } else { 1 };
    }
    let py_grant = match (py_python, py_bridge) {
        (Some(python), Some(bridge)) => Some(foreign_require::PyGrant { python, bridge }),
        (None, None) => None,
        _ => {
            eprintln!(
                "invalid-input: --py-python and --py-bridge must be granted together\n{USAGE}"
            );
            std::process::exit(2);
        }
    };
    // Two modes that must never inherit a script grant: the app launcher
    // has its own `--app-py-*` pair, and a bounded run deliberately grants
    // nothing. Refusing beats leaving a flag that silently does nothing.
    if launch.entry_path.is_some() && py_grant.is_some() {
        eprintln!(
            "invalid-input: --py-python/--py-bridge arm the script face; an --app launch \
             uses --app-py-python/--app-py-bridge\n{USAGE}"
        );
        std::process::exit(2);
    }
    if (bounded.entry.is_some() || framed) && py_grant.is_some() {
        eprintln!("invalid-input: a bounded run grants no host capabilities\n{USAGE}");
        std::process::exit(2);
    }
    // Application launch and bounded execution are both different modes,
    // not flags on the script path: one grants host capabilities and the
    // other deliberately grants none, so neither may silently fall
    // through to the plain script runner.
    if launch.entry_path.is_some() {
        let value = run_app(&launch, &app_argv, &extra_roots, &grants);
        // The run is over: the Python trees it staged go now, on every
        // exit path — a successful launch and a failed one alike.
        #[cfg(feature = "py-bridge")]
        foreign_require::cleanup_staging();
        match value {
            Ok(value) if value != Value::Nil => println!("{value}"),
            Ok(_) => {}
            Err(error) => {
                eprintln!("Error: {error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if bounded.entry.is_some() || framed {
        if bounded.step_limit == 0 {
            eprintln!("invalid-input: --step-limit is required for a bounded run\n{USAGE}");
            std::process::exit(2);
        }
        let (source, name) = match script.as_deref() {
            Some("-") | None => {
                let mut source = String::new();
                if let Err(error) = io::stdin().read_to_string(&mut source) {
                    eprintln!("cannot read stdin: {error}");
                    std::process::exit(1);
                }
                (source, "candidate.zio".to_string())
            }
            Some(path) => {
                bounded.source_name = path.to_string();
                match std::fs::read_to_string(path) {
                    Ok(source) => (source, path.to_string()),
                    Err(error) => {
                        eprintln!("cannot read {path}: {error}");
                        std::process::exit(1);
                    }
                }
            }
        };
        bounded.source_name = name;
        let result = run_bounded(&bounded, &source);
        emit_framed(&result);
        // A refused or failed run exits nonzero so a supervisor that
        // only checks the status code still notices.
        let failed = matches!(&result, Value::Map(map) if matches!(
            map.get(&Value::Keyword("status".into())),
            Some(Value::String(text)) if text == "failed" || text == "refused"));
        std::process::exit(i32::from(failed));
    }

    let Some(path) = script else {
        run_repl();
        return;
    };

    // An explicit `--depth-limit 0` is refused on the plain path too:
    // one rule for both surfaces, no surprise unbounded run.
    if let Some(0) = bounded.depth_limit {
        eprintln!("Error: invalid-input: --depth-limit must be greater than zero");
        std::process::exit(2);
    }
    if let Some(0) = step_limit_explicit {
        eprintln!("Error: invalid-input: --step-limit must be greater than zero");
        std::process::exit(2);
    }
    if let Some(0) = timeout_explicit {
        eprintln!("Error: invalid-input: --timeout-ms must be greater than zero");
        std::process::exit(2);
    }
    let result = run_script(
        &path,
        &extra_roots,
        bounded.depth_limit,
        step_limit_explicit,
        timeout_explicit,
        &grants,
        py_grant,
        &script_args,
        launch.net.clone(),
    );
    // The run is over: the staged Python trees it created can go.
    #[cfg(feature = "py-bridge")]
    foreign_require::cleanup_staging();

    match result {
        Ok(val) => {
            // ADR-050 §7: the exit display comes from the real return
            // protocol — a register still holding >1 values renders
            // "v1; v2; …" instead of the bare primary.
            let text = zio_core::mvalues::exit_display(&val);
            if val != Value::Nil || text != "nil" {
                println!("{text}");
            }
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}
