//! `zio image` and `zio compile`: save, inspect and run a still image,
//! and compile a program to a portable module. Entry parsing is shared
//! by both save and run paths, and both build their context through the
//! same helpers as the script runner — there is no second context
//! assembly for artifacts.
//!
//! Restoring is authority-gated: the host states its file grants before
//! any resource is created, the image's resource requirements are checked
//! against what the target context actually holds, and the restored
//! context's I/O is the granted host — never the source-tree one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
// The plain run path is lean-build only; default builds run through the
// lifecycle module.
#[cfg(not(feature = "host-platform"))]
use std::sync::Arc;

#[cfg(not(feature = "host-platform"))]
use zio_core::bootstrap::ModuleRoots;
#[cfg(not(feature = "host-platform"))]
use zio_core::bootstrap::language_context_with_io;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
#[cfg(not(feature = "host-platform"))]
use zio_core::image::restore;
use zio_core::image::{ImageLimits, save, wire};
use zio_core::io::IoHost;
use zio_core::value::Value;
use zio_zioge as zioge;

pub const IMAGE_USAGE: &str = "Usage: zio image save PROGRAM.zio -o IMAGE [--root NAME]... [--kind app --entry NAME] [--resource NAME=PATH]...\n                  [--feature NAME]... [--target TRIPLE]\n                  [--provenance-source-revision REV] [--provenance-build-ref REF] [--provenance-built-at TIME]\n       zio image inspect IMAGE\n       zio image check IMAGE --bindings ENV [--env NAME]... [--grant-dir DIR]...\n       zio image prepare IMAGE --bindings ENV [--prepare-root DIR] [--authorize-destructive]\n       zio image run IMAGE [--bindings ENV] [--eval EXPR] [--grant-dir DIR]... [--env NAME]...\n       zio image convert LEGACY -o OUT.zioge\n       zio compile PROGRAM.zio -o OUT\n\
       \n\
       save      evaluate PROGRAM and write a still image; roots default to the\n\
       \x20        program result (name root-0); --root NAME stores the binding NAME;\n\
       \x20        --feature/--target declare what the runner must have (a runner\n\
       \x20        lacking them refuses to open); --provenance-* record the explicit\n\
       \x20        build inputs\n       inspect   print header, roots, modules and required capabilities (no restore)\n       check     resolve every external contract against its binding and verify\n\
       \x20        read-only; never modifies external data; reports per resource\n       prepare   the only phase that expands, creates, imports or migrates; prints\n\
       \x20        the operation plan; destructive actions need --authorize-destructive\n       run       verify preconditions (read-only), restore, execute recovery hooks\n\
       \x20        (depends+order, step budget), then evaluate --eval (default: the\n\
       \x20        first root, or the app entry); run never downloads or migrates\n       convert   one-time explicit legacy zio-image → zioge repack; parses\n\
       \x20        and validates in isolation, never evaluates or grants\n       compile   compile PROGRAM to a portable module at -o\n";

/// Entry for both subcommands; unknown subcommands are a usage error.
pub fn run_image(argv: &[String]) -> Result<(), EvalError> {
    let Some(sub) = argv.first().map(String::as_str) else {
        return Err(usage());
    };
    match sub {
        "save" => save_command(&argv[1..]),
        "inspect" => inspect_command(&argv[1..]),
        "check" => image_check(&argv[1..]),
        "prepare" => image_prepare(&argv[1..]),
        "run" => image_run(&argv[1..]),
        "convert" => convert_command(&argv[1..]),
        _ => Err(usage()),
    }
}

fn usage() -> EvalError {
    EvalError::invalid_form(IMAGE_USAGE.to_string())
}

#[cfg(feature = "host-platform")]
fn image_check(argv: &[String]) -> Result<(), EvalError> {
    crate::image_lifecycle::check_command(argv)
}

#[cfg(not(feature = "host-platform"))]
fn image_check(_argv: &[String]) -> Result<(), EvalError> {
    Err(EvalError::custom(
        "capability-denied: image check requires a zio build with the host-platform feature",
    ))
}

#[cfg(feature = "host-platform")]
fn image_prepare(argv: &[String]) -> Result<(), EvalError> {
    crate::image_lifecycle::prepare_command(argv)
}

#[cfg(not(feature = "host-platform"))]
fn image_prepare(_argv: &[String]) -> Result<(), EvalError> {
    Err(EvalError::custom(
        "capability-denied: image prepare requires a zio build with the host-platform feature",
    ))
}

#[cfg(feature = "host-platform")]
fn image_run(argv: &[String]) -> Result<(), EvalError> {
    crate::image_lifecycle::run_command(argv)
}

#[cfg(not(feature = "host-platform"))]
fn image_run(argv: &[String]) -> Result<(), EvalError> {
    run_command(argv)
}

struct SaveArgs {
    program: String,
    output: PathBuf,
    roots: Vec<String>,
    /// ADR-045: `--kind app --entry NAME` stamps the manifest with the
    /// application entry (the launcher calls it with [argv config]).
    kind: Option<zioge::ImageKind>,
    entry: Option<String>,
    /// `--resource NAME=PATH` rides the file into the container's
    /// application-resource region (name rules per archive).
    resources: Vec<(String, PathBuf)>,
    /// `--feature NAME` (repeatable) and `--target TRIPLE` declare what
    /// the runner must have; open refuses a runner lacking either.
    features: Vec<String>,
    target: Option<String>,
    /// `--provenance-*` record the explicit build inputs (zioge.org
    /// `:source-revision :build-ref :built-at`); nothing else stamps them.
    provenance: BTreeMap<String, String>,
    /// ADR-080 `--strip-doc`: drop the documentation text from the
    /// artifact. The documentation slots stay, so a restored definition
    /// reports `:missing` (stripped) and never `:unknown`.
    strip_doc: bool,
}

/// The value after a save flag (`--feature NAME`): a missing one is a
/// named usage error.
fn flag_value(argv: &[String], index: usize, flag: &str) -> Result<String, EvalError> {
    argv.get(index)
        .cloned()
        .ok_or_else(|| EvalError::invalid_form(format!("image save: {flag} needs a value")))
}

fn parse_save(argv: &[String]) -> Result<SaveArgs, EvalError> {
    let mut program = None;
    let mut output = None;
    let mut roots = Vec::new();
    let mut kind_flag: Option<zioge::ImageKind> = None;
    let mut entry_flag: Option<String> = None;
    let mut resources: Vec<(String, PathBuf)> = Vec::new();
    let mut features = Vec::new();
    let mut target: Option<String> = None;
    let mut provenance = BTreeMap::new();
    let mut strip_doc = false;
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "-o" => {
                index += 1;
                output = Some(PathBuf::from(argv.get(index).ok_or_else(|| {
                    EvalError::invalid_form("image save: -o needs a path")
                })?));
            }
            "--root" => {
                index += 1;
                roots.push(
                    argv.get(index)
                        .ok_or_else(|| EvalError::invalid_form("image save: --root needs a name"))?
                        .clone(),
                );
            }
            "--kind" => {
                index += 1;
                let value = argv
                    .get(index)
                    .ok_or_else(|| EvalError::invalid_form("image save: --kind needs a value"))?;
                let kind = match value.as_str() {
                    "env" => zioge::ImageKind::Env,
                    "app" => zioge::ImageKind::App,
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "image save: --kind must be env or app, got {other:?}"
                        )));
                    }
                };
                kind_flag = Some(kind);
            }
            "--entry" => {
                index += 1;
                entry_flag = Some(
                    argv.get(index)
                        .ok_or_else(|| EvalError::invalid_form("image save: --entry needs a name"))?
                        .clone(),
                );
            }
            "--strip-doc" => {
                strip_doc = true;
            }
            "--resource" => {
                index += 1;
                let spec = argv.get(index).ok_or_else(|| {
                    EvalError::invalid_form("image save: --resource needs NAME=PATH")
                })?;
                let (name, path) = spec.split_once('=').ok_or_else(|| {
                    EvalError::invalid_form(format!(
                        "image save: --resource must be NAME=PATH, got {spec:?}"
                    ))
                })?;
                resources.push((name.to_string(), PathBuf::from(path)));
            }
            "--feature" => {
                index += 1;
                features.push(flag_value(argv, index, "--feature")?);
            }
            "--target" => {
                index += 1;
                target = Some(flag_value(argv, index, "--target")?);
            }
            // zioge.org provenance fields: one explicit build input each.
            "--provenance-source-revision" => {
                index += 1;
                provenance.insert(
                    "source-revision".into(),
                    flag_value(argv, index, "--provenance-source-revision")?,
                );
            }
            "--provenance-build-ref" => {
                index += 1;
                provenance.insert(
                    "build-ref".into(),
                    flag_value(argv, index, "--provenance-build-ref")?,
                );
            }
            "--provenance-built-at" => {
                index += 1;
                provenance.insert(
                    "built-at".into(),
                    flag_value(argv, index, "--provenance-built-at")?,
                );
            }
            other if program.is_none() => program = Some(other.to_string()),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "image save: unexpected argument {other:?}"
                )));
            }
        }
        index += 1;
    }
    // An app manifest requires an entry; an env manifest takes none.
    let kind = kind_flag.unwrap_or(zioge::ImageKind::Env);
    let entry = match (&kind, &entry_flag) {
        (zioge::ImageKind::App, Some(name)) => Some(name.clone()),
        (zioge::ImageKind::App, None) => {
            return Err(EvalError::invalid_form(
                "image save: --kind app requires --entry NAME",
            ));
        }
        (zioge::ImageKind::Env, Some(_)) => {
            return Err(EvalError::invalid_form(
                "image save: --entry belongs to --kind app",
            ));
        }
        (zioge::ImageKind::Env, None) => None,
    };
    Ok(SaveArgs {
        program: program
            .ok_or_else(|| EvalError::invalid_form("image save: PROGRAM is required"))?,
        output: output
            .ok_or_else(|| EvalError::invalid_form("image save: -o IMAGE is required"))?,
        roots,
        kind: Some(kind),
        entry,
        resources,
        features,
        target,
        provenance,
        strip_doc,
    })
}

fn save_command(argv: &[String]) -> Result<(), EvalError> {
    let args = parse_save(argv)?;
    let source = std::fs::read_to_string(&args.program)
        .map_err(|error| EvalError::custom(format!("cannot read {}: {error}", args.program)))?;
    let ctx = script_context(&args.program)?;
    let result = zio_core::bytecode::run_source(&ctx, &args.program, &source)?;
    let roots: Vec<(String, Value)> = if args.roots.is_empty() {
        vec![("root-0".to_string(), result)]
    } else {
        args.roots
            .iter()
            .map(|name| {
                // ADR-087 D1: a defun name lives in the function slot, so
                // a named function root is fetched from there when the
                // name has no owned value. The value probe keeps its
                // priority — a name bound in both slots saves the value,
                // the existing selection principle — and the function
                // probe is OWN scope only: an inherited prelude binding
                // or macro is never captured as an application root.
                ctx.env
                    .get_owned(name)
                    .or_else(|| ctx.env.get_fn_owned(name))
                    .map(|value| (name.clone(), value))
                    .ok_or_else(|| {
                        EvalError::invalid_form(format!("image save: no binding named {name:?}"))
                    })
            })
            .collect::<Result<_, _>>()?
    };
    // `--kind app --entry NAME` stamps an entry the launcher calls as a
    // function with [argv config]. Validating at save names the missing
    // or non-function entry here instead of at every later launch: the
    // name must resolve in this program's own scopes (function slot
    // first; a callable value-slot binding keeps the pre-D1 reading),
    // and a macro is refused — a macro is not a function value an entry
    // call can run.
    if let Some(entry) = &args.entry {
        let callable = ctx
            .env
            .get_fn_owned(entry)
            .or_else(|| ctx.env.get_owned(entry))
            .ok_or_else(|| {
                EvalError::invalid_form(format!(
                    "image save: --entry {entry:?} names no function in the program"
                ))
            })?;
        match callable {
            Value::Function(_) | Value::NativeFunction(_) => {}
            Value::Macro(_) => {
                return Err(EvalError::invalid_form(format!(
                    "image save: --entry {entry:?} is a macro, not a function"
                )));
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "image save: --entry {entry:?} is a {}, not a function",
                    other.value_type()
                )));
            }
        }
    }
    let is_legacy = args
        .output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e == "zio-image");
    if is_legacy {
        if !args.features.is_empty() || args.target.is_some() || !args.provenance.is_empty() {
            return Err(EvalError::invalid_form(
                "image save: --feature/--target/--provenance-* record manifest fields; .zio-image has no manifest (write .zioge)",
            ));
        }
        // The old extension remains writable only as the conversion
        // boundary: the graph is exactly what `zio image convert` reads.
        // The container is legacy; the graph inside it keeps the current
        // graph version, so a converted product is a repack and never a
        // reinterpretation of an older graph.
        let image =
            save::save_named_image_with(&ctx, &roots, &ImageLimits::default(), args.strip_doc)?;
        let canonical = image.canonical()?;
        std::fs::write(&args.output, canonical.as_bytes()).map_err(|error| {
            EvalError::custom(format!("cannot write {}: {error}", args.output.display()))
        })?;
        println!(
            "saved {} ({} bytes, {} roots, {} nodes)",
            args.output.display(),
            canonical.len(),
            image.roots.len(),
            image.nodes.len()
        );
        println!(
            "note: .zio-image is the legacy conversion boundary; convert once with `zio image convert` to run it"
        );
        return Ok(());
    }
    let mut extra_entries = Vec::new();
    for (name, path) in &args.resources {
        let bytes = std::fs::read(path).map_err(|error| {
            EvalError::custom(format!(
                "image save: cannot read resource {}: {error}",
                path.display()
            ))
        })?;
        extra_entries.push(zio_core::archive::ArchiveEntry::new(name.clone(), bytes));
    }
    let spec = zioge::SaveSpec {
        kind: args.kind,
        entry: args.entry.clone(),
        features: args.features,
        target: args.target,
        provenance: if args.provenance.is_empty() {
            None
        } else {
            Some(zioge::ZData::Map(
                args.provenance
                    .iter()
                    .map(|(key, value)| (key.clone(), zioge::ZData::Str(value.clone())))
                    .collect(),
            ))
        },
        external: Vec::new(),
        hooks: Vec::new(),
        extra_entries,
        // ADR-080 `--strip-doc`: the artifact keeps the documentation
        // slots but not their text.
        strip_doc: args.strip_doc,
    };
    let bytes = zioge::save_zioge(&ctx, &roots, &ImageLimits::default(), &spec)?;
    std::fs::write(&args.output, &bytes).map_err(|error| {
        EvalError::custom(format!("cannot write {}: {error}", args.output.display()))
    })?;
    println!(
        "saved {} ({} bytes, {} roots)",
        args.output.display(),
        bytes.len(),
        roots.len()
    );
    Ok(())
}

/// The features this runner can vouch for (zioge.org 清单字段： the host
/// reports honestly what it lacks). They are cfg facts of this crate —
/// the engine families are its Cargo features, and zio-core compiles its
/// JIT in only on x86_64 unix — so the list lives here, not in the zioge
/// layer, and every door that knows the host passes it to
/// [`zioge::open_zioge_with_runner`].
pub(crate) fn current_runner_features() -> Vec<&'static str> {
    let mut features = zioge::current_runner_features();
    if cfg!(all(target_arch = "x86_64", unix)) {
        features.push("jit");
    }
    if cfg!(feature = "js-engine") {
        features.push("js-engine");
    }
    if cfg!(feature = "host-platform") {
        features.push("host-platform");
    }
    if cfg!(feature = "py-bridge") {
        features.push("py-bridge");
    }
    features
}

/// `zio image convert LEGACY -o OUT.zioge`: one-time explicit legacy
/// repack (ADR-045 决定 7). Isolated parse+validate+repack; nothing
/// evaluates and nothing is granted. Not a long-term fallback: legacy
/// images the runtime cannot convert are reported with the re-export
/// guidance.
fn convert_command(argv: &[String]) -> Result<(), EvalError> {
    let mut input: Option<String> = None;
    let mut output: Option<std::path::PathBuf> = None;
    let mut iter = argv.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-o" => {
                let value = iter
                    .next()
                    .ok_or_else(|| EvalError::invalid_form("image convert: -o requires a path"))?;
                output = Some(std::path::PathBuf::from(value));
            }
            other if input.is_none() && !other.starts_with('-') => {
                input = Some(other.to_string());
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "image convert: unexpected argument {other:?}"
                )));
            }
        }
    }
    let Some(input) = input else {
        return Err(EvalError::invalid_form(
            "image convert: LEGACY image path is required",
        ));
    };
    let Some(output) = output else {
        return Err(EvalError::invalid_form(
            "image convert: -o OUT.zioge is required",
        ));
    };
    let text = std::fs::read_to_string(&input)
        .map_err(|error| EvalError::custom(format!("cannot read {input}: {error}")))?;
    let bytes = zioge::convert_legacy(&text, &ImageLimits::default(), "image convert")?;
    std::fs::write(&output, &bytes).map_err(|error| {
        EvalError::custom(format!("cannot write {}: {error}", output.display()))
    })?;
    println!(
        "converted {} -> {} ({} bytes)",
        input,
        output.display(),
        bytes.len()
    );
    Ok(())
}

fn inspect_command(argv: &[String]) -> Result<(), EvalError> {
    let path = argv
        .first()
        .ok_or_else(|| EvalError::invalid_form("image inspect: IMAGE is required"))?;
    let bytes = std::fs::read(path)
        .map_err(|error| EvalError::custom(format!("cannot read {path}: {error}")))?;
    // Metadata only — zioge containers print their manifest, legacy
    // graphs print their header; neither runs the restorer.
    if bytes.starts_with(b"PK\x03\x04") {
        let product = zioge::open_zioge_with_runner(
            bytes,
            &ImageLimits::default(),
            "image inspect",
            &current_runner_features(),
        )
        .map_err(|error| EvalError::custom(format!("image inspect: {error}")))?;
        let manifest = &product.manifest;
        println!("format: {} v{}", zioge::ZIOGE_FORMAT, zioge::ZIOGE_VERSION);
        println!(
            "kind: {}",
            if manifest.kind == zioge::ImageKind::Env {
                "env"
            } else {
                "app"
            }
        );
        if let Some(entry) = &manifest.entry {
            println!("entry: {entry}");
        }
        println!("runtime: {}", manifest.runtime);
        if !manifest.features.is_empty() {
            println!("features: {}", manifest.features.join(", "));
        }
        if let Some(target) = &manifest.target {
            println!("target: {target}");
        }
        if let Some(zioge::ZData::Map(provenance)) = &manifest.provenance {
            for (key, value) in provenance {
                println!("provenance {key}: {}", zioge::emit_zdata(value, 0));
            }
        }
        println!(
            "snapshot: {} nodes, sha256 {}",
            manifest.snapshot_nodes, manifest.snapshot_sha256
        );
        for entry in &manifest.contents {
            println!("content: {} ({} bytes)", entry.path, entry.size);
        }
        if manifest.external.is_some() {
            println!("external contracts: declared (see manifest.zio)");
        }
        if manifest.hooks.is_some() {
            println!("recovery hooks: declared (see manifest.zio)");
        }
        // Static graph metadata (no restore, no execution): the same
        // report surface the legacy inspect kept — roots, modules and
        // required capabilities — read from the parsed snapshot.
        let graph = &product.graph;
        for (index, id) in graph.roots.iter().enumerate() {
            let name = graph
                .root_names
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("root-{index}"));
            let kind = graph.nodes[*id].kind.clone();
            println!("root: {name} -> node {id} ({kind})");
        }
        for module in &graph.modules {
            let source = module.source.clone().unwrap_or_else(|| "<memory>".into());
            println!(
                "module: {} exports {} (source {source})",
                module.name,
                module.exports.len()
            );
        }
        if graph.resources.is_empty() {
            println!("required capabilities: none");
        } else {
            for resource in &graph.resources {
                println!("required capability: {} {}", resource.kind, resource.name);
            }
        }
        return Ok(());
    }
    // ADR-045 决定 7: the legacy container keeps no runtime track.
    // Metadata inspection of it is refused with the one-time conversion
    // pointer instead of being served. The graph inside is parsed first
    // so a malformed or unreadable file is refused on its own terms.
    let text = String::from_utf8(bytes)
        .map_err(|error| EvalError::custom(format!("image is not UTF-8: {error}")))?;
    let _ = wire::Image::parse(&text)?;
    Err(EvalError::custom(
        "image inspect: legacy zio-image graphs are no longer inspected; convert once with \
         `zio image convert OLD -o NEW.zioge` and inspect the zioge container",
    ))
}

/// Lean-build plain run (no host-platform): default builds run through
/// the lifecycle module; this keeps the reduced surface working without
/// pretending external contracts resolve.
#[cfg(not(feature = "host-platform"))]
struct RunArgs {
    image: String,
    eval_expr: Option<String>,
    grant_dirs: Vec<PathBuf>,
}

#[cfg(not(feature = "host-platform"))]
fn parse_run(argv: &[String]) -> Result<RunArgs, EvalError> {
    let mut image = None;
    let mut eval_expr = None;
    let mut grant_dirs = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "--eval" => {
                index += 1;
                eval_expr = Some(
                    argv.get(index)
                        .ok_or_else(|| {
                            EvalError::invalid_form("image run: --eval needs an expression")
                        })?
                        .clone(),
                );
            }
            "--grant-dir" => {
                index += 1;
                let dir = argv.get(index).ok_or_else(|| {
                    EvalError::invalid_form("image run: --grant-dir needs a directory")
                })?;
                let canonical = std::fs::canonicalize(dir)
                    .map_err(|error| EvalError::custom(format!("cannot grant {dir}: {error}")))?;
                grant_dirs.push(canonical);
            }
            other if image.is_none() => image = Some(other.to_string()),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "image run: unexpected argument {other:?}"
                )));
            }
        }
        index += 1;
    }
    Ok(RunArgs {
        image: image.ok_or_else(|| EvalError::invalid_form("image run: IMAGE is required"))?,
        eval_expr,
        grant_dirs,
    })
}

#[cfg(not(feature = "host-platform"))]
fn run_command(argv: &[String]) -> Result<(), EvalError> {
    let args = parse_run(argv)?;
    let bytes = std::fs::read(&args.image)
        .map_err(|error| EvalError::custom(format!("cannot read {}: {error}", args.image)))?;
    // Lean-build plain run: a ZIP container opens through the zioge
    // manifest chain; a UTF-8 JSON text is the legacy zio-image
    // container, which keeps exactly one door — `zio image convert`.
    let image = if bytes.starts_with(b"PK\x03\x04") {
        zioge::open_zioge_with_runner(
            bytes,
            &ImageLimits::default(),
            "image run",
            &current_runner_features(),
        )
        .map_err(|error| EvalError::custom(format!("image run: {error}")))?
        .graph
    } else {
        let text = String::from_utf8(bytes)
            .map_err(|error| EvalError::custom(format!("image is not UTF-8: {error}")))?;
        wire::Image::parse(&text)?
    };

    // Grants are stated before any resource exists: the restore context
    // gets the granted host, never the source-tree one.
    let io: Arc<dyn IoHost> = Arc::new(GrantIoHost {
        inner: zio_core::io::StdIoHost,
        roots: args.grant_dirs.clone(),
    });
    // Empty module roots: a restored image carries no source tree.
    let ctx = language_context_with_io(ModuleRoots::empty(), io)?;
    let roots = restore::restore_image(&ctx, &image, &ImageLimits::default())?;

    let names: Vec<String> = (0..roots.len())
        .map(|index| {
            image
                .root_names
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("root-{index}"))
        })
        .collect();
    for (name, value) in names.iter().zip(roots.iter()) {
        // ADR-087 D1: a callable root binds in the function namespace so
        // a call expression resolves it; value roots keep the value slot
        // the image stored them in. One root, one slot.
        if matches!(
            value,
            Value::Function(_) | Value::NativeFunction(_) | Value::Macro(_)
        ) {
            ctx.env.set_fn(name.clone(), value.clone());
        } else {
            ctx.env.set(name.clone(), value.clone());
        }
    }

    let expression = args
        .eval_expr
        .unwrap_or_else(|| names.first().cloned().unwrap_or_else(|| "nil".to_string()));
    let value = zio_core::bytecode::run_source(&ctx, &args.image, &expression)?;
    println!("{}", value);
    Ok(())
}

/// Shared context assembly for artifact commands: same language
/// bootstrap as the script runner, module roots taken from the program's
/// directory plus ZIO_PATH.
fn script_context(program: &str) -> Result<EvalContext, EvalError> {
    let project = crate::source_directory(Path::new(program));
    let ctx = crate::make_ctx(crate::language_parts(project, &[])?)?;
    *ctx.source_dir.borrow_mut() = Some(project.to_path_buf());
    Ok(ctx)
}

/// `zio compile PROGRAM -o OUT`: compile a program to a portable module
/// artifact. No user program is compiled with rustc; the Zio compiler
/// produces the module and the runtime executes it.
pub fn run_compile(argv: &[String]) -> Result<(), EvalError> {
    let mut program = None;
    let mut output = None;
    let mut format: Option<String> = None;
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "-o" => {
                index += 1;
                output =
                    Some(PathBuf::from(argv.get(index).ok_or_else(|| {
                        EvalError::invalid_form("compile: -o needs a path")
                    })?));
            }
            "--format" => {
                index += 1;
                let value = argv.get(index).ok_or_else(|| {
                    EvalError::invalid_form("compile: --format needs `json` or `bin`")
                })?;
                if value != "json" && value != "bin" {
                    return Err(EvalError::invalid_form(format!(
                        "compile: unsupported --format {value:?} (expected `json` or `bin`)"
                    )));
                }
                format = Some(value.clone());
            }
            other if program.is_none() => program = Some(other.to_string()),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "compile: unexpected argument {other:?}"
                )));
            }
        }
        index += 1;
    }
    let program = program.ok_or_else(|| EvalError::invalid_form("compile: PROGRAM is required"))?;
    let output = output.ok_or_else(|| EvalError::invalid_form("compile: -o OUT is required"))?;
    let use_bin = match format.as_deref() {
        Some("bin") => true,
        Some("json") => false,
        _ => output.extension().and_then(|e| e.to_str()) == Some("zbw"),
    };
    let ctx = script_context(&program)?;
    let module = zio_core::bytecode::compile_source(
        &ctx,
        &program,
        &std::fs::read_to_string(&program)
            .map_err(|error| EvalError::custom(format!("cannot read {program}: {error}")))?,
    )?;
    let bytes: Vec<u8> = if use_bin {
        zio_core::bytecode::serialize_module_bin(&module)?
    } else {
        zio_core::bytecode::serialize_module(&module)?.into_bytes()
    };
    std::fs::write(&output, &bytes).map_err(|error| {
        EvalError::custom(format!("cannot write {}: {error}", output.display()))
    })?;
    println!(
        "compiled {} -> {} ({} bytes{})",
        program,
        output.display(),
        bytes.len(),
        if use_bin { ", ZBW1" } else { "" }
    );
    Ok(())
}

/// The restored context's I/O: stdio passes through, but every file
/// operation must land inside a granted directory. A canary outside a
/// grant is refused — restore inherits no authority of its own.
pub(crate) struct GrantIoHost {
    pub(crate) inner: zio_core::io::StdIoHost,
    pub(crate) roots: Vec<PathBuf>,
}

impl GrantIoHost {
    fn check(&self, path: &str) -> Result<PathBuf, EvalError> {
        let canonical = std::fs::canonicalize(path)
            .map_err(|error| EvalError::custom(format!("cannot resolve {path}: {error}")))?;
        if self.roots.iter().any(|root| canonical.starts_with(root)) {
            return Ok(canonical);
        }
        Err(EvalError::custom(format!(
            "file access denied: {path} is outside every granted root"
        )))
    }
}

impl IoHost for GrantIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.inner.print(msg)
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.inner.println(msg)
    }

    fn read_line(&self) -> Result<String, EvalError> {
        self.inner.read_line()
    }

    fn read_stdin_bytes(&self, n: usize) -> Result<String, EvalError> {
        self.inner.read_stdin_bytes(n)
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        self.inner.current_dir()
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        std::fs::read_to_string(self.check(path)?)
            .map_err(|error| EvalError::custom(format!("cannot read {path}: {error}")))
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        std::fs::write(self.check(path)?, data)
            .map_err(|error| EvalError::custom(format!("cannot write {path}: {error}")))
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self.check(path)?.exists())
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        Ok(self.check(path)?.to_string_lossy().into_owned())
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        Ok(std::fs::metadata(self.check(path)?)
            .map_err(|error| EvalError::custom(format!("cannot inspect {path}: {error}")))?
            .is_dir())
    }
}

// ── zio fmt ───────────────────────────────────────────────────────

const FMT_USAGE: &str = "Usage: zio fmt [--write] [--check] [FILE]...\n\
       \x20        --write   write the formatted source back to each file\n\
       \x20        --check   report files that are not formatted, exit 1 if any\n\
       \x20        with no FILE, read the source from stdin and write it to stdout\n";

/// Format Zio source, one file or stdin, and report what changed.
///
/// The default is stdout, because a formatter is a tool whose author
/// runs it on files under version control: rewriting the tree by
/// default would turn a typo into a diff nobody asked for. `--write`
/// and `--check` are the two explicit directions.
pub fn run_fmt(argv: &[String]) -> Result<(), EvalError> {
    let mut write = false;
    let mut check = false;
    let mut files: Vec<String> = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "--write" | "-w" => write = true,
            "--check" => check = true,
            "--help" | "-h" => {
                print!("{FMT_USAGE}");
                return Ok(());
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(EvalError::invalid_form(format!(
                    "fmt: unknown option {other}"
                )));
            }
            other => files.push(other.to_string()),
        }
        index += 1;
    }
    if write && check {
        return Err(EvalError::invalid_form(
            "fmt: --write and --check are different directions; pick one",
        ));
    }

    if files.is_empty() {
        let mut source = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut source)
            .map_err(|e| EvalError::custom(format!("fmt: cannot read stdin: {e}")))?;
        let formatted = zio_core::fmt::format_source(&source)?;
        if check {
            if formatted != source {
                println!("stdin is not formatted");
                std::process::exit(1);
            }
            return Ok(());
        }
        print!("{formatted}");
        return Ok(());
    }

    let mut unformatted = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file)
            .map_err(|e| EvalError::custom(format!("fmt: cannot read {file}: {e}")))?;
        let formatted = zio_core::fmt::format_source(&source)?;
        if check {
            if formatted != source {
                unformatted.push(file.clone());
            }
            continue;
        }
        if write {
            if formatted != source {
                std::fs::write(file, &formatted)
                    .map_err(|e| EvalError::custom(format!("fmt: cannot write {file}: {e}")))?;
                println!("formatted {file}");
            }
        } else {
            print!("{formatted}");
        }
    }
    if check && !unformatted.is_empty() {
        for file in &unformatted {
            println!("would reformat {file}");
        }
        std::process::exit(1);
    }
    Ok(())
}

// ── zio lsp ───────────────────────────────────────────────────────

const LSP_USAGE: &str = "Usage: zio lsp\n\
       \x20        start the independently installed zio-lsp (--stdio)\n";

/// Start the language server installed beside this `zio`, or on PATH.
///
/// The language server is a separate artifact with its own release
/// cadence: `zio lsp` execs `zio-lsp` from the same directory when it is
/// there, otherwise lets the platform resolve it. Editors may start
/// `zio-lsp` directly — both paths run the same server.
pub fn run_lsp(argv: &[String]) -> i32 {
    if argv.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{LSP_USAGE}");
        return 0;
    }
    let current = std::env::current_exe()
        .map_err(|error| EvalError::custom(format!("lsp: cannot locate this binary: {error}")))
        .and_then(|exe| {
            let dir = exe.parent().ok_or_else(|| {
                EvalError::custom("lsp: this binary has no directory to look beside")
            })?;
            let suffix = if cfg!(windows) { ".exe" } else { "" };
            let sibling = dir.join(format!("zio-lsp{suffix}"));
            if sibling.is_file() {
                Ok(sibling)
            } else {
                // Without a sibling, let the platform resolve it: an
                // install that puts both binaries on PATH still works.
                Ok(std::path::PathBuf::from(format!("zio-lsp{suffix}")))
            }
        });
    let server = match current {
        Ok(server) => server,
        Err(error) => {
            eprintln!("Error: {error}");
            return 1;
        }
    };
    match std::process::Command::new(&server).args(argv).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!(
                "Error: cannot start the language server at {}: {error}",
                server.display()
            );
            1
        }
    }
}
