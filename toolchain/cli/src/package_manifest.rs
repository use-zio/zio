//! Bootstrap the package manifest validator with no project module roots.

use std::path::Path;
use std::{fs, sync::Arc};

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode::run_source;
use zio_core::reader::reader::read_package_manifest;
use zio_core::syntax::SyntaxNode;
use zio_core::value::Value;

use crate::package_target::{CapabilityName, IOProfile, TargetDeclaration};

// Directly include the canonical Zio manifest validator from toolchain/pkg/src.
const VALIDATOR: &str = include_str!("../../pkg/src/manifest.zio");

pub(crate) fn check(args: &[String]) -> Result<(), String> {
    let given = match args {
        [] => "package.zio",
        [path] => path,
        _ => return Err("usage: zio pkg check [path]".to_string()),
    };
    // A directory names the package: check its package.zio. The file
    // form stays accepted for callers that already resolved the path.
    let given_path = Path::new(given);
    let path = if given_path.is_dir() {
        given_path.join("package.zio")
    } else {
        given_path.to_path_buf()
    };
    let manifest = validate(&path)?;
    let name = string_field(&manifest, "name")?;
    println!("package ok: {name}");
    Ok(())
}

/// Parse `package.zio` at `path` with the Zio validator and return the
/// normalized declaration tree. The validator only reads syntax; no
/// package code runs and no module root is mounted.
pub(crate) fn validate(path: &Path) -> Result<Value, String> {
    let label = path.display().to_string();
    let source =
        fs::read_to_string(path).map_err(|error| format!("cannot read {label}: {error}"))?;
    let ctx = language_context(ModuleRoots::empty()).map_err(|error| error.to_string())?;
    ctx.set_depth_ceiling(zio_core::harness::DEFAULT_RUN_DEPTH);
    run_source(&ctx, "toolchain/pkg/src/manifest.zio", VALIDATOR)
        .map_err(|error| error.to_string())?;
    let source_id = ctx.source_map.register(label.clone(), source.clone());
    let forms = read_package_manifest(&source, source_id)
        .map_err(|error| error.into_eval(&label).to_string())?;
    let nodes = forms
        .iter()
        .map(|form| SyntaxNode::from_sexp(form).to_value());
    ctx.env.set(
        "manifest-nodes".into(),
        Value::Vector(Arc::new(nodes.collect())),
    );
    ctx.env
        .set("manifest-name".into(), Value::String(label.clone().into()));
    let manifest = run_source(
        &ctx,
        "pkg check",
        "(package-manifest-parse manifest-nodes manifest-name)",
    )
    .map_err(|error| error.to_string())?;
    check_targets(&label, &manifest)?;
    Ok(manifest)
}

fn field<'a>(node: &'a Value, key: &str) -> Result<&'a Value, String> {
    if let Value::Map(map) = node
        && let Some(value) = map.get(&Value::Keyword(key.into()))
    {
        return Ok(value);
    }
    Err(format!("package manifest validator returned no :{key}"))
}

fn string_field<'a>(node: &'a Value, key: &str) -> Result<&'a str, String> {
    match field(node, key)? {
        Value::String(text) => Ok(text),
        _ => Err(format!(
            "package manifest validator returned non-string :{key}"
        )),
    }
}

fn vector_field<'a>(node: &'a Value, key: &str) -> Result<&'a zio_core::im::Vector<Value>, String> {
    match field(node, key)? {
        Value::Vector(items) => Ok(items),
        _ => Err(format!(
            "package manifest validator returned non-vector :{key}"
        )),
    }
}

fn argument(node: &Value) -> Result<&str, String> {
    match vector_field(node, "arguments")?.front() {
        Some(Value::String(value)) => Ok(value),
        _ => Err("package manifest validator returned no declaration argument".into()),
    }
}

fn diagnostic(path: &str, node: &Value, message: &str) -> String {
    let coordinate = |key| match field(node, "span").and_then(|span| field(span, key)) {
        Ok(Value::Integer(value)) => *value,
        _ => 1,
    };
    format!(
        "{path}:{}:{}: {message}",
        coordinate("line"),
        coordinate("col")
    )
}

fn check_targets(path: &str, manifest: &Value) -> Result<(), String> {
    for target in vector_field(manifest, "children")? {
        if string_field(target, "declaration")? != "target" {
            continue;
        }
        let name = argument(target)?;
        IOProfile::from_target(name).map_err(|message| diagnostic(path, target, &message))?;
        let children = vector_field(target, "children")?;
        let mut profile = None;
        for child in children {
            if string_field(child, "declaration")? == "io" {
                if profile.is_some() {
                    return Err(diagnostic(path, child, "duplicate io declaration"));
                }
                profile = Some(
                    IOProfile::parse(argument(child)?)
                        .map_err(|message| diagnostic(path, child, &message))?,
                );
            }
        }
        let profile =
            profile.ok_or_else(|| diagnostic(path, target, "target requires an io declaration"))?;
        let mut declaration = TargetDeclaration::new(name, profile);
        for child in children {
            match string_field(child, "declaration")? {
                "feature" => declaration = declaration.with_feature(argument(child)?),
                "capability" => {
                    let cap = CapabilityName::parse(argument(child)?)
                        .map_err(|message| diagnostic(path, child, &message))?;
                    declaration = declaration.with_capability(cap);
                }
                _ => {}
            }
        }
        declaration.check().map_err(|messages| {
            messages
                .iter()
                .map(|message| diagnostic(path, target, message))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
    }
    Ok(())
}
