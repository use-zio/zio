//! `zio build`: produce an application from source, a portable module
//! or an image. Native apps are one executable (runtime binary + JSON
//! payload + checksummed footer); browser apps are one HTML file (glue
//! URL + inline payload) with the same payload contract, run by the
//! wasm engine. Entry parsing, the module manifest and the payload
//! format are shared — the only difference is the shell around it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zio_core::bundle::{Bundle, BundlePack, BundlePackages, EntrySpec, browser_html};
use zio_core::error::EvalError;
use zio_core::module::{PackageGraph, Resolution, module_path_segments};

/// Startup hook: when this binary carries a bundle, run it. A plain
/// runtime returns None and the normal argument handling continues.
pub fn maybe_run_bundled() -> Option<Result<(), EvalError>> {
    let exe = std::env::current_exe().ok()?;
    let bytes = std::fs::read(&exe).ok()?;
    match zio_core::bundle::read_payload_bytes(&bytes) {
        Ok(Some(payload)) => Some(
            zio_core::bundle::run_payload_bytes(Arc::new(zio_core::io::StdIoHost), &payload).map(
                |value| {
                    if !value.is_empty() && value != "nil" {
                        println!("{value}");
                    }
                },
            ),
        ),
        Ok(None) => None,
        Err(error) => Some(Err(error)),
    }
}

pub const BUILD_USAGE: &str = "Usage: zio build INPUT --target {native|browser|wasm-wasi} -o APP [--entry NAME] [--module PATH=PATH]... [--glue URL] [--strip-doc]\n       (a bundled module is named by its /-path: --module app/util=app/util.zio)\n";

struct BuildArgs {
    input: PathBuf,
    output: PathBuf,
    target: String,
    entry: Option<String>,
    modules: Vec<(String, PathBuf)>,
    glue: String,
    /// ADR-080 `--strip-doc`: drop the documentation text from the
    /// artifact. The documentation slots stay, so a restored definition
    /// reports `:missing` (stripped) and never `:unknown`.
    strip_doc: bool,
}

fn parse_build(argv: &[String]) -> Result<BuildArgs, EvalError> {
    let mut input = None;
    let mut output = None;
    let mut target = None;
    let mut entry = None;
    let mut modules = Vec::new();
    let mut glue = "./zio.js".to_string();
    let mut strip_doc = false;
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "-o" => {
                index += 1;
                output =
                    Some(PathBuf::from(argv.get(index).ok_or_else(|| {
                        EvalError::invalid_form("build: -o needs a path")
                    })?));
            }
            "--target" => {
                index += 1;
                target = Some(
                    argv.get(index)
                        .ok_or_else(|| EvalError::invalid_form("build: --target needs a value"))?
                        .clone(),
                );
            }
            "--entry" => {
                index += 1;
                entry = Some(
                    argv.get(index)
                        .ok_or_else(|| EvalError::invalid_form("build: --entry needs a name"))?
                        .clone(),
                );
            }
            "--strip-doc" => {
                strip_doc = true;
            }
            "--glue" => {
                index += 1;
                glue = argv
                    .get(index)
                    .ok_or_else(|| EvalError::invalid_form("build: --glue needs a URL"))?
                    .clone();
            }
            "--module" => {
                index += 1;
                let spec = argv
                    .get(index)
                    .ok_or_else(|| EvalError::invalid_form("build: --module needs NAME=PATH"))?;
                let Some((name, path)) = spec.split_once('=') else {
                    return Err(EvalError::invalid_form(format!(
                        "build: --module expects NAME=PATH, got {spec:?}"
                    )));
                };
                modules.push((name.to_string(), PathBuf::from(path)));
            }
            other if input.is_none() => input = Some(PathBuf::from(other)),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "build: unexpected argument {other:?}"
                )));
            }
        }
        index += 1;
    }
    Ok(BuildArgs {
        input: input.ok_or_else(|| EvalError::invalid_form("build: INPUT is required"))?,
        output: output.ok_or_else(|| EvalError::invalid_form("build: -o APP is required"))?,
        target: target.ok_or_else(|| EvalError::invalid_form("build: --target is required"))?,
        entry,
        modules,
        glue,
        strip_doc,
    })
}

fn module_source(
    name: &str,
    path: &Path,
) -> Result<(String, crate::source_unit::SourceFile), EvalError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| EvalError::custom(format!("cannot read {}: {error}", path.display())))?;
    let file = crate::source_unit::read(&text, name)?;
    let Some(decl) = file.module() else {
        return Err(EvalError::invalid_form(format!(
            "build: module {name:?} has no module header; a headerless file is a script, not an importable module"
        )));
    };
    if decl.path != name {
        return Err(EvalError::invalid_form(format!(
            "build: module {name:?} declares {:?}; a module file's header must name the path it is bundled under",
            decl.path
        )));
    }
    Ok((text, file))
}

/// Locate a built-in `std/*` module file for static `require`-closure tree-shaking.
/// Searches installed `share/zio/libs`, `ZIO_PATH` roots, and dev checkout `libs/`.
fn resolve_builtin_std(module_path: &str) -> Option<PathBuf> {
    let rest = module_path
        .strip_prefix("std/")
        .or_else(|| module_path.strip_prefix("std."))?;
    let rel: PathBuf = rest.split(['/', '.']).collect();
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let resolved_exe = exe.canonicalize().unwrap_or(exe);
        if let Some(prefix) = resolved_exe.parent().and_then(|p| p.parent()) {
            candidates.push(
                prefix
                    .join("share/zio/libs/std/src")
                    .join(&rel)
                    .with_extension("zio"),
            );
        }
    }
    if let Ok(zio_path) = std::env::var("ZIO_PATH") {
        for root in std::env::split_paths(&zio_path) {
            candidates.push(root.join("std/src").join(&rel).with_extension("zio"));
            candidates.push(root.join("libs/std/src").join(&rel).with_extension("zio"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("libs/std/src").join(&rel).with_extension("zio"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Resolve against the importing file's edges before deduplicating by identity.
/// Only project modules, reached `std/*` modules (tree-shaken), and reached
/// package sources enter the payload.
fn collect_dependencies(
    graph: &PackageGraph,
    explicit: &[(String, PathBuf)],
    modules: &mut BTreeMap<String, String>,
    mut pending: Vec<(PathBuf, crate::source_unit::SourceFile)>,
) -> Result<Option<BundlePackages>, EvalError> {
    let mut packages = BundlePackages {
        roots: graph.roots.clone(),
        packs: graph
            .packs
            .iter()
            .map(|(key, pack)| {
                (
                    key.clone(),
                    BundlePack {
                        package: pack.package.clone(),
                        major: pack.major,
                        sha256: pack.sha256.clone(),
                        deps: pack.deps.clone(),
                        modules: BTreeMap::new(),
                    },
                )
            })
            .collect(),
    };
    while let Some((source, file)) = pending.pop() {
        let label = source.to_string_lossy();
        for path in file.dependencies(&label)? {
            let resolution = graph.resolve(
                &path,
                Some(
                    source
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new(".")),
                ),
                file.module().is_some(),
                &zio_core::io::StdIoHost,
            )?;
            let (name, file_path, target) = match resolution {
                Resolution::Plain(_) => {
                    if modules.contains_key(&path) {
                        continue;
                    }
                    if let Some(std_file) = resolve_builtin_std(&path) {
                        (path.clone(), std_file, &mut *modules)
                    } else {
                        return Err(EvalError::invalid_form(format!(
                            "{label:?} requires {path}, which the bundle does not declare; add --module {path}=PATH"
                        )));
                    }
                }
                Resolution::Graph(resolved) => {
                    let id = resolved.identity;
                    let target = if id.sha256.is_empty() {
                        if let Some((_, path)) = explicit.iter().find(|(name, _)| name == &id.path)
                            && path.canonicalize().map_err(|error| {
                                EvalError::custom(format!("{}: {error}", path.display()))
                            })? != resolved.file
                        {
                            return Err(EvalError::invalid_form(format!(
                                "build: --module cannot override project module {} required by {label}",
                                id.path
                            )));
                        }
                        &mut *modules
                    } else {
                        let key = format!("{}@{}", id.package, id.major);
                        &mut packages
                            .packs
                            .get_mut(&key)
                            .ok_or_else(|| {
                                EvalError::custom(format!("build: missing locked package {key}"))
                            })?
                            .modules
                    };
                    (id.path, resolved.file, target)
                }
            };
            if target.contains_key(&name) {
                continue;
            }
            let (text, child) = module_source(&name, &file_path)?;
            target.insert(name, text);
            pending.push((file_path, child));
        }
    }
    Ok(graph.project_root.is_some().then_some(packages))
}

pub fn run_build(argv: &[String]) -> Result<(), EvalError> {
    let args = match parse_build(argv) {
        Ok(args) => args,
        Err(error) => {
            // The usage line travels with the failure: a build that
            // refuses a flag that only its usage text documents is a
            // build that leaves the caller guessing.
            eprint!("{BUILD_USAGE}");
            return Err(error);
        }
    };
    if args.target != "native" && args.target != "browser" && args.target != "wasm-wasi" {
        return Err(EvalError::invalid_form(format!(
            "build: unsupported target {:?}; expected native, browser or wasm-wasi",
            args.target
        )));
    }
    let input_name = args
        .input
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let input_text = || {
        std::fs::read_to_string(&args.input).map_err(|error| {
            EvalError::custom(format!("cannot read {}: {error}", args.input.display()))
        })
    };

    let mut modules = BTreeMap::new();
    let project = crate::source_directory(&args.input);
    let graph = if matches!(
        args.input.extension().and_then(|ext| ext.to_str()),
        Some("zio" | "zioc")
    ) || !args.modules.is_empty()
    {
        crate::project_graph(project)?
    } else {
        Default::default()
    };
    let mut pending = Vec::new();
    for (name, path) in &args.modules {
        if name.contains(':') || name.contains('.') {
            return Err(EvalError::invalid_form(format!(
                "build: --module name {name:?} is not a /-path; \
                 the keyword and dotted spellings are retired — write it as app/util"
            )));
        }
        if name.is_empty() || module_path_segments(name).join("/") != *name || name.contains('\\') {
            return Err(EvalError::invalid_form(format!(
                "build: invalid module path {name:?}"
            )));
        }
        if modules.contains_key(name) {
            return Err(EvalError::invalid_form(format!(
                "build: duplicate bundled module {name:?}"
            )));
        }
        if !matches!(
            graph.resolve(name, None, false, &zio_core::io::StdIoHost)?,
            Resolution::Plain(_)
        ) {
            return Err(EvalError::invalid_form(format!(
                "build: --module cannot override locked module {name}"
            )));
        }
        let (text, file) = module_source(name, path)?;
        pending.push((path.clone(), file));
        modules.insert(name.clone(), text);
    }

    let entry = match args.input.extension().and_then(|e| e.to_str()) {
        Some("zio") => {
            let text = input_text()?;
            let file = crate::source_unit::read(&text, &input_name)?;
            pending.push((args.input.clone(), file));
            EntrySpec::Source {
                name: input_name.clone(),
                text,
            }
        }
        Some("zioc" | "zbw") => {
            let raw = std::fs::read(&args.input).map_err(|error| {
                EvalError::custom(format!("cannot read {}: {error}", args.input.display()))
            })?;
            // Prove the module is portable here, not at first run (supports both ZBW1 and JSON).
            let module = zio_core::bytecode::deserialize_artifact_bytes(&raw)?;
            if let Some(source) = module.source_text() {
                pending.push((
                    args.input.clone(),
                    crate::source_unit::read(source, &input_name)?,
                ));
            }
            let text = if raw.starts_with(b"ZBW1") {
                let canonical = module.to_wire_json()?;
                if args.strip_doc {
                    zio_core::bytecode::strip_wire_docs(&canonical)?
                } else {
                    canonical
                }
            } else {
                let text = String::from_utf8(raw).map_err(|error| {
                    EvalError::custom(format!(
                        "{} is not valid UTF-8: {error}",
                        args.input.display()
                    ))
                })?;
                if args.strip_doc {
                    zio_core::bytecode::strip_wire_docs(&text)?
                } else {
                    text
                }
            };
            EntrySpec::Module {
                name: input_name.clone(),
                json: text,
            }
        }
        Some("zioge") => {
            // The bundle carries the zioge container bytes; the container
            // is validated here (manifest, digests, graph, runtime) so a
            // broken image refuses the build, not the first run.
            let bytes = std::fs::read(&args.input).map_err(|error| {
                EvalError::custom(format!("cannot read {}: {error}", args.input.display()))
            })?;
            zio_zioge::open_zioge(
                bytes.clone(),
                &zio_core::image::ImageLimits::default(),
                "build",
            )
            .map_err(|error| EvalError::custom(format!("build: {error}")))?;
            let entry = args.entry.clone().ok_or_else(|| {
                EvalError::invalid_form("build: an image entry needs --entry EXPRESSION")
            })?;
            EntrySpec::Image {
                name: input_name.clone(),
                zioge: zio_core::bundle::base64_encode(&bytes),
                json: None,
                entry,
            }
        }
        Some("zio-image") => {
            // The old name keeps only the conversion boundary (ADR-045
            // 决定 7): build never bundles a legacy graph.
            return Err(EvalError::custom(
                "build: legacy .zio-image input is no longer bundled; convert once with \
                 `zio image convert OLD -o NEW.zioge`, then build NEW.zioge",
            ));
        }
        other => {
            return Err(EvalError::invalid_form(format!(
                "build: unsupported input extension {other:?}; expected .zio, .zioc or .zioge"
            )));
        }
    };
    let packages = collect_dependencies(&graph, &args.modules, &mut modules, pending)?;

    // The payload carries the provenance of the build that produced it:
    // version, source ref and build time. The compile-time stamp wins
    // where the pipeline injected one; the rest is filled from the
    // working tree, and a field nobody can determine keeps the `dev`
    // placeholder rather than a fabricated value.
    let build = Some(crate::build_info::resolve_from_worktree(
        zio_core::build::BuildInfo::compiled(),
        &crate::build_info::repo_root(),
    ));

    let payload = Bundle {
        format: zio_core::bundle::BUNDLE_FORMAT.to_string(),
        version: zio_core::bundle::BUNDLE_VERSION,
        entry,
        modules,
        packages,
        build,
    }
    .encode()?;

    match args.target.as_str() {
        // The runtime template is this very binary: no rustc, no checkout
        // paths, nothing to rebuild per application.
        "native" => {
            let exe = std::env::current_exe().map_err(|error| {
                EvalError::custom(format!("cannot locate the runtime: {error}"))
            })?;
            let runtime = std::fs::read(&exe)
                .map_err(|error| EvalError::custom(format!("cannot read the runtime: {error}")))?;
            let base = if zio_core::bundle::read_payload_bytes(&runtime)?.is_some() {
                // Building from a bundled app would nest payloads; the
                // runtime base is this binary minus its own payload.
                runtime[..runtime.len() - zio_core::bundle::FOOTER_LEN].to_vec()
            } else {
                runtime
            };
            write_native_app(&base, &payload, &args.output)
        }
        "browser" => {
            let html = browser_html(&payload, &args.glue, &input_name);
            std::fs::write(&args.output, html.as_bytes()).map_err(|error| {
                EvalError::custom(format!("cannot write {}: {error}", args.output.display()))
            })?;
            println!(
                "built {} ({} bytes, payload {})",
                args.output.display(),
                html.len(),
                payload.len()
            );
            Ok(())
        }
        // WASI cannot read its own module, so the payload is compiled
        // into the runtime per application: one .wasm, no sidecar.
        "wasm-wasi" => write_wasi_app(&payload, &input_name, &args.output),
        _ => unreachable!("target was validated above"),
    }
}

/// Browser-only dependencies never make it into a WASI application:
/// they exist only in the engine's `wasm` feature.
fn refuse_browser_only(kind: &str, name: &str, text: &str, path: &str) -> Result<(), EvalError> {
    use zio_core::sexp::Sexp;
    let forms = zio_core::reader::reader::read_program(text)
        .map_err(|error| EvalError::custom(format!("cannot read {path}: {error}")))?;
    fn browser_symbol(head: &str) -> bool {
        matches!(
            head,
            "js/eval" | "js/global" | "js/prop" | "js/require" | "globalThis"
        )
    }
    fn scan(form: &Sexp, path: &str, kind: &str, name: &str) -> Result<(), EvalError> {
        match form {
            Sexp::List(items, _) => {
                if let Some(Sexp::Symbol(head, _)) = items.iter().next()
                    && browser_symbol(&head)
                {
                    return Err(EvalError::invalid_form(format!(
                        "{path} uses browser-only {head:?} ({kind} {name}); a WASI application cannot"
                    )));
                }
                for item in items.iter() {
                    scan(item, path, kind, name)?;
                }
                Ok(())
            }
            Sexp::Vector(items, _) | Sexp::Set(items, _) => {
                for item in items.iter() {
                    scan(item, path, kind, name)?;
                }
                Ok(())
            }
            Sexp::Map(entries, _) => {
                for (key, value) in entries.iter() {
                    scan(key, path, kind, name)?;
                    scan(value, path, kind, name)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    for form in &forms {
        scan(form, path, kind, name)?;
    }
    Ok(())
}

fn write_wasi_app(payload: &str, input_name: &str, output: &Path) -> Result<(), EvalError> {
    let bundle = Bundle::decode(payload)?;
    if let zio_core::bundle::EntrySpec::Source { text, .. } = &bundle.entry {
        refuse_browser_only("entry", input_name, text, input_name)?;
    }
    for (name, text) in &bundle.modules {
        refuse_browser_only("module", name, text, &format!("module {name}"))?;
    }
    if let Some(packages) = &bundle.packages {
        for pack in packages.packs.values() {
            for (name, text) in &pack.modules {
                refuse_browser_only("module", name, text, &format!("module {name}"))?;
            }
        }
    }
    let template = wasi_template()?;
    let bytes = inject_wasi_payload(&template, payload.as_bytes())?;
    std::fs::write(output, &bytes).map_err(|error| {
        EvalError::custom(format!("cannot write {}: {error}", output.display()))
    })?;
    println!(
        "built {} ({} bytes, payload {})",
        output.display(),
        bytes.len(),
        payload.len()
    );
    Ok(())
}

const WASI_TEMPLATE_REL: &str = "wasi/zio-wasi-template.wasm";
const WASI_PAYLOAD_SLOT: [u8; 24] = *b"ZIOPAYLD\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";

/// The WASI runtime template: shipped beside the installed binary
/// (`share/zio/wasi/`) or, in a checkout, built from `langs/wasi`.
/// An installed tree never invokes cargo; only a checkout falls back to it.
fn wasi_template() -> Result<Vec<u8>, EvalError> {
    let exe = std::env::current_exe()
        .map_err(|error| EvalError::custom(format!("cannot locate the runtime: {error}")))?;
    let mut candidates = Vec::new();
    if let Some(prefix) = exe.parent().and_then(Path::parent) {
        candidates.push(prefix.join("share/zio").join(WASI_TEMPLATE_REL));
    }
    if let Some(paths) = std::env::var_os("ZIO_PATH") {
        for root in std::env::split_paths(&paths) {
            candidates.push(root.join(WASI_TEMPLATE_REL));
        }
    }
    for candidate in &candidates {
        if candidate.is_file() {
            return std::fs::read(candidate).map_err(|error| {
                EvalError::custom(format!("cannot read {}: {error}", candidate.display()))
            });
        }
    }
    if let Some(root) = exe
        .ancestors()
        .skip(1)
        .take(4)
        .find(|dir| dir.join("langs/wasi/Cargo.toml").is_file())
    {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .current_dir(root)
            .args([
                "build",
                "--locked",
                "--release",
                "-p",
                "zio-wasi",
                "--target",
                "wasm32-wasip1",
            ])
            .status()
            .map_err(|error| {
                EvalError::custom(format!("cannot build the WASI runtime: {error}"))
            })?;
        if !status.success() {
            return Err(EvalError::custom(
                "the WASI runtime build failed; ensure the wasm32-wasip1 target is installed (rustup target add wasm32-wasip1)",
            ));
        }
        let built = root.join("target/wasm32-wasip1/release/zio-wasi.wasm");
        return std::fs::read(&built).map_err(|error| {
            EvalError::custom(format!("cannot read {}: {error}", built.display()))
        });
    }
    let looked = candidates
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(EvalError::custom(format!(
        "WASI runtime template not found (looked at {looked}); install zio with its share/zio/wasi resource"
    )))
}

fn wasm_leb_u32(bytes: &[u8], pos: &mut usize, what: &str) -> Result<u32, EvalError> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
        let byte = *bytes
            .get(*pos)
            .ok_or_else(|| EvalError::custom(format!("WASI runtime template: truncated {what}")))?;
        *pos += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(EvalError::custom(format!(
        "WASI runtime template: overlong {what}"
    )))
}

fn wasm_write_leb_u32(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn wasm_write_sleb_i32(out: &mut Vec<u8>, mut value: i32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
        if done {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn wasm_const_offset(bytes: &[u8], pos: &mut usize) -> Result<u32, EvalError> {
    if bytes.get(*pos) != Some(&0x41) {
        return Err(EvalError::custom(
            "WASI runtime template: unsupported data segment offset",
        ));
    }
    *pos += 1;
    let mut value = 0i32;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*pos).ok_or_else(|| {
            EvalError::custom("WASI runtime template: truncated data segment offset")
        })?;
        *pos += 1;
        value |= i32::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            if shift < 32 && byte & 0x40 != 0 {
                value |= -1 << shift;
            }
            break;
        }
        if shift >= 35 {
            return Err(EvalError::custom(
                "WASI runtime template: overlong data segment offset",
            ));
        }
    }
    if bytes.get(*pos) != Some(&0x0b) {
        return Err(EvalError::custom(
            "WASI runtime template: bad data segment offset expression",
        ));
    }
    *pos += 1;
    if value < 0 {
        return Err(EvalError::custom(
            "WASI runtime template: negative data segment offset",
        ));
    }
    Ok(value as u32)
}

/// Patch the template's fixed payload slot (offset, length, checksum) and
/// append the payload as a new active data segment above the template's
/// initial memory. The runtime reserves that region with a leaked
/// allocation from `__heap_base` before any other allocation, so the
/// allocator never hands the payload's bytes out.
fn inject_wasi_payload(template: &[u8], payload: &[u8]) -> Result<Vec<u8>, EvalError> {
    if template.len() < 8 || &template[..4] != b"\0asm" || template[4..8] != [1, 0, 0, 0] {
        return Err(EvalError::custom(
            "WASI runtime template is not a wasm module",
        ));
    }
    let mut sections: Vec<(u8, &[u8])> = Vec::new();
    let mut pos = 8;
    while pos < template.len() {
        let id = template[pos];
        pos += 1;
        let size = wasm_leb_u32(template, &mut pos, "section size")? as usize;
        let end = pos
            .checked_add(size)
            .filter(|end| *end <= template.len())
            .ok_or_else(|| EvalError::custom("WASI runtime template: section out of bounds"))?;
        sections.push((id, &template[pos..end]));
        pos = end;
    }
    let data_content = sections
        .iter()
        .find(|(id, _)| *id == 11)
        .map(|(_, content)| *content)
        .ok_or_else(|| EvalError::custom("WASI runtime template has no data section"))?;
    let memory_content = sections
        .iter()
        .find(|(id, _)| *id == 5)
        .map(|(_, content)| *content)
        .ok_or_else(|| EvalError::custom("WASI runtime template has no memory section"))?;

    let mut mem_cursor = 0;
    let memory_count = wasm_leb_u32(memory_content, &mut mem_cursor, "memory count")?;
    if memory_count != 1 {
        return Err(EvalError::custom(
            "WASI runtime template: expected one memory",
        ));
    }
    let memory_flags = wasm_leb_u32(memory_content, &mut mem_cursor, "memory flags")?;
    if memory_flags & !1 != 0 {
        return Err(EvalError::custom(
            "WASI runtime template: unsupported memory limits",
        ));
    }
    let template_min_pages = wasm_leb_u32(memory_content, &mut mem_cursor, "memory minimum")?;
    let max_pages = if memory_flags & 1 != 0 {
        Some(wasm_leb_u32(
            memory_content,
            &mut mem_cursor,
            "memory maximum",
        )?)
    } else {
        None
    };
    if mem_cursor != memory_content.len() {
        return Err(EvalError::custom(
            "WASI runtime template: trailing memory section bytes",
        ));
    }

    let mut cursor = 0;
    let segment_count = wasm_leb_u32(data_content, &mut cursor, "data segment count")?;
    let segments_start = cursor;
    let mut patched = data_content.to_vec();
    let mut slot_at = None;
    for _ in 0..segment_count {
        let flags = wasm_leb_u32(data_content, &mut cursor, "data segment flags")?;
        let len = match flags {
            0 => {
                let _ = wasm_const_offset(data_content, &mut cursor)?;
                wasm_leb_u32(data_content, &mut cursor, "data segment length")? as usize
            }
            1 => wasm_leb_u32(data_content, &mut cursor, "data segment length")? as usize,
            2 => {
                let memory = wasm_leb_u32(data_content, &mut cursor, "data segment memory")?;
                if memory != 0 {
                    return Err(EvalError::custom(
                        "WASI runtime template: data segment targets another memory",
                    ));
                }
                let _ = wasm_const_offset(data_content, &mut cursor)?;
                wasm_leb_u32(data_content, &mut cursor, "data segment length")? as usize
            }
            _ => {
                return Err(EvalError::custom(format!(
                    "WASI runtime template: unsupported data segment flags {flags}"
                )));
            }
        };
        let start = cursor;
        let end = start
            .checked_add(len)
            .filter(|end| *end <= data_content.len())
            .ok_or_else(|| {
                EvalError::custom("WASI runtime template: data segment out of bounds")
            })?;
        cursor = end;
        if let Some(found) = patched[start..end]
            .windows(WASI_PAYLOAD_SLOT.len())
            .position(|window| window == WASI_PAYLOAD_SLOT)
        {
            if slot_at.is_some() {
                return Err(EvalError::custom(
                    "WASI runtime template: duplicate payload slot",
                ));
            }
            slot_at = Some(start + found);
        }
    }
    if cursor != data_content.len() {
        return Err(EvalError::custom(
            "WASI runtime template: trailing data section bytes",
        ));
    }
    let slot_at =
        slot_at.ok_or_else(|| EvalError::custom("WASI runtime template: missing payload slot"))?;
    let payload_len =
        u32::try_from(payload.len()).map_err(|_| EvalError::custom("WASI payload is too large"))?;
    // wasm-ld's __heap_end marks the template's initial memory end: the
    // initial heap stops there and later growth starts at the module's
    // current memory end. Placing the payload one page above that end
    // puts it between the initial heap and the raised memory minimum; the
    // runtime verifies the invariant before decoding the payload.
    let initial_memory = u64::from(template_min_pages) * 65536;
    let offset = u32::try_from(initial_memory + 65536)
        .map_err(|_| EvalError::custom("WASI runtime template memory is too large"))?;
    if offset > i32::MAX as u32 {
        return Err(EvalError::custom(
            "WASI runtime template: data region exceeds wasm32 address space",
        ));
    }
    let end = offset
        .checked_add(payload_len)
        .ok_or_else(|| EvalError::custom("WASI payload is too large"))?;
    patched[slot_at + 8..slot_at + 12].copy_from_slice(&offset.to_le_bytes());
    patched[slot_at + 12..slot_at + 16].copy_from_slice(&payload_len.to_le_bytes());
    let checksum = zio_core::bundle::fnv1a(payload);
    patched[slot_at + 16..slot_at + 24].copy_from_slice(&checksum.to_le_bytes());
    let required_pages = end.div_ceil(65536);

    let min_pages = template_min_pages.max(required_pages);
    if max_pages.is_some_and(|max| max < min_pages) {
        return Err(EvalError::custom(
            "WASI payload exceeds the runtime template's memory limit",
        ));
    }
    let mut memory_out = Vec::new();
    wasm_write_leb_u32(&mut memory_out, 1);
    wasm_write_leb_u32(&mut memory_out, memory_flags);
    wasm_write_leb_u32(&mut memory_out, min_pages);
    if let Some(max) = max_pages {
        wasm_write_leb_u32(&mut memory_out, max);
    }

    let mut data_out = Vec::with_capacity(patched.len() + payload.len() + 16);
    wasm_write_leb_u32(&mut data_out, segment_count + 1);
    data_out.extend_from_slice(&patched[segments_start..]);
    wasm_write_leb_u32(&mut data_out, 0);
    data_out.push(0x41);
    wasm_write_sleb_i32(&mut data_out, offset as i32);
    data_out.push(0x0b);
    wasm_write_leb_u32(&mut data_out, payload_len);
    data_out.extend_from_slice(payload);

    let mut out = Vec::with_capacity(template.len() + payload.len() + 16);
    out.extend_from_slice(&template[..8]);
    for (id, content) in sections {
        let original = content;
        let content: &[u8] = match id {
            5 => &memory_out,
            11 => &data_out,
            _ => original,
        };
        out.push(id);
        wasm_write_leb_u32(&mut out, content.len() as u32);
        out.extend_from_slice(content);
    }
    Ok(out)
}

fn write_native_app(runtime: &[u8], payload: &str, output: &Path) -> Result<(), EvalError> {
    let bytes = zio_core::bundle::append_payload(runtime, payload);
    std::fs::write(output, &bytes).map_err(|error| {
        EvalError::custom(format!("cannot write {}: {error}", output.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(output)
            .map_err(|error| {
                EvalError::custom(format!("cannot stat {}: {error}", output.display()))
            })?
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(output, permissions).map_err(|error| {
            EvalError::custom(format!("cannot chmod {}: {error}", output.display()))
        })?;
    }
    println!(
        "built {} ({} bytes, payload {})",
        output.display(),
        bytes.len(),
        payload.len()
    );
    Ok(())
}
