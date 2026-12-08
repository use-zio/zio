//! Image lifecycle commands (P4, ADR-045 决定 8 / ADR-046 决定 6/7).
//!
//! - `zio image check` — explicit permission to connect and read: every
//!   external contract entry is resolved against its deployment binding,
//!   verified read-only, and reported per resource (ready / skipped /
//!   failed with the provider's category). External data is never
//!   modified; archive staging is removed before exit.
//! - `zio image prepare` — the only phase that downloads, expands,
//!   creates or imports. The operation plan prints first; non-destructive
//!   actions execute; destructive actions (migrating non-empty schema,
//!   resetting a corrupt library) are listed and refused without
//!   `--authorize-destructive`. Re-running a satisfied prepare is a
//!   no-op, and its result is verified with the P3 checker.
//! - `zio image run` — the check's read-only pre-validation, then
//!   restore, recovery hooks (depends+order, step budget, failure =
//!   readiness failure with reverse cleanup) and the entry. Run never
//!   prepares: a missing required resource fails closed.
//!
//! Discipline shared by all three: secret plaintext, env values and
//! database credentials never reach stdout, stderr or readiness output —
//! the provider layer enforces it and this module only ever prints safe
//! identifiers (logical ids, kinds, mount points, fingerprints, sqlite
//! paths).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zio_core::bindings::{Binding, Bindings, Provider, parse_bindings, validate_bindings};
use zio_core::error::EvalError;
use zio_core::image::zioge::{ExternalEntry, ExternalKind, ImageKind, ZiogeProduct};
use zio_core::image::{ImageLimits, restore, zioge};
use zio_core::io::IoHost;
use zio_core::value::Value;

use crate::commands::{GrantIoHost, IMAGE_USAGE};

/// Step budget per lifecycle phase (each hook, then the entry), counted
/// from what the run has already spent. Hooks are container source
/// executed under host authorization: without a ceiling a looping hook
/// hangs the launcher. The wall-clock deadline stays a host-side concern
/// (the evaluator's deadline API is crate-internal); the step ceiling is
/// the delivered budget and is documented as such.
const PHASE_STEP_BUDGET: u64 = 1_000_000;

const KNOWN_CATEGORIES: &[&str] = &[
    "missing-required-resource",
    "capability-denied",
    "invalid-input",
    "artifact-unavailable",
    "archive-verification-failed",
    "public-key-verification-failed",
    "connection-failed",
    "schema-incompatible",
    "missing-dataset",
    "snapshot-mismatch",
    "backend-failed",
];

/// Extract the provider's error category (`category: detail` format) so
/// a failed item names its family, not just its message.
fn category_of(message: &str) -> &str {
    let prefix = message.split(':').next().unwrap_or("").trim();
    if KNOWN_CATEGORIES.contains(&prefix) {
        prefix
    } else {
        "lifecycle-failed"
    }
}

// ── Shared parsing ───────────────────────────────────────────────

struct LifecycleArgs {
    image: String,
    bindings: Option<String>,
    envs: Vec<String>,
    grant_dirs: Vec<PathBuf>,
    eval: Option<String>,
    prepare_root: Option<PathBuf>,
    authorize_destructive: bool,
}

fn parse_lifecycle(argv: &[String], command: &str) -> Result<LifecycleArgs, EvalError> {
    let mut args = LifecycleArgs {
        image: String::new(),
        bindings: None,
        envs: Vec::new(),
        grant_dirs: Vec::new(),
        eval: None,
        prepare_root: None,
        authorize_destructive: false,
    };
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "--bindings" => {
                index += 1;
                args.bindings = Some(
                    argv.get(index)
                        .ok_or_else(|| EvalError::invalid_form("image: --bindings needs a file"))?
                        .clone(),
                );
            }
            "--eval" => {
                index += 1;
                args.eval = Some(
                    argv.get(index)
                        .ok_or_else(|| {
                            EvalError::invalid_form("image: --eval needs an expression")
                        })?
                        .clone(),
                );
            }
            "--env" => {
                index += 1;
                args.envs.push(
                    argv.get(index)
                        .ok_or_else(|| {
                            EvalError::invalid_form("image: --env needs a variable name")
                        })?
                        .clone(),
                );
            }
            "--grant-dir" => {
                index += 1;
                let dir = argv.get(index).ok_or_else(|| {
                    EvalError::invalid_form("image: --grant-dir needs a directory")
                })?;
                let canonical = std::fs::canonicalize(dir)
                    .map_err(|error| EvalError::custom(format!("cannot grant {dir}: {error}")))?;
                args.grant_dirs.push(canonical);
            }
            "--prepare-root" => {
                index += 1;
                args.prepare_root = Some(PathBuf::from(argv.get(index).ok_or_else(|| {
                    EvalError::invalid_form("image prepare: --prepare-root needs a directory")
                })?));
            }
            "--authorize-destructive" => args.authorize_destructive = true,
            other if args.image.is_empty() && !other.starts_with('-') => {
                args.image = other.to_string();
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "image {command}: unexpected argument {other:?}"
                )));
            }
        }
        index += 1;
    }
    if args.image.is_empty() {
        return Err(EvalError::invalid_form(format!(
            "image {command}: IMAGE is required\n{IMAGE_USAGE}"
        )));
    }
    Ok(args)
}

/// Open the image: only zioge containers participate in the lifecycle.
/// A legacy zio-image v1 text is refused with the one-time conversion
/// pointer (ADR-045 决定 7) — the lifecycle never implicitly reads it.
fn open_product(bytes: Vec<u8>, what: &str) -> Result<ZiogeProduct, EvalError> {
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err(EvalError::custom(format!(
            "{what}: not a zioge container; legacy zio-image v1 images are not read \
             implicitly — convert once with `zio image convert OLD -o NEW.zioge`"
        )));
    }
    zioge::open_zioge(bytes, &ImageLimits::default(), what)
        .map_err(|error| EvalError::custom(format!("{what}: {error}")))
}

/// Parse and validate the deployment bindings against the manifest's
/// contract entries. Bindings are mandatory once the image declares any
/// external entry (fail-closed); a bindings file may bind a subset only
/// when the unbound entries are optional.
fn load_bindings(
    args: &LifecycleArgs,
    entries: &[ExternalEntry],
    what: &str,
) -> Result<Bindings, EvalError> {
    let Some(bindings_path) = &args.bindings else {
        if entries.is_empty() {
            return Ok(Bindings::default());
        }
        return Err(EvalError::custom(format!(
            "{what}: the image declares {} external contract(s); provide --bindings ENV \
             naming where each one comes from",
            entries.len()
        )));
    };
    let text = std::fs::read_to_string(bindings_path)
        .map_err(|error| EvalError::custom(format!("cannot read {bindings_path}: {error}")))?;
    let bindings = parse_bindings(&text, &format!("bindings {bindings_path}"))?;
    validate_bindings(&bindings, entries, &format!("bindings {bindings_path}"))?;
    Ok(bindings)
}

// ── Resolution (check + run pre-validation) ──────────────────────

/// One resolved resource, kept in manifest order so cleanup runs in
/// reverse. Only what this process created lives here — existing
/// persistent data is never in scope for cleanup.
enum Resolved {
    Archive {
        id: String,
        prepared: zio_host::providers::PreparedArchive,
    },
    Env {
        id: String,
        value: zio_host::providers::EnvValue,
    },
    Opaque {
        id: String,
        handle: Value,
    },
    Database {
        id: String,
        state: zio_host::providers::database::DatabaseState,
    },
}

impl Resolved {
    fn id(&self) -> &str {
        match self {
            Resolved::Archive { id, .. }
            | Resolved::Env { id, .. }
            | Resolved::Opaque { id, .. }
            | Resolved::Database { id, .. } => id,
        }
    }
}

/// Reverse-order cleanup of everything this invocation created: staging
/// removal for archives (each was unpacked into a private temporary
/// directory). Existing persistent data is untouched.
fn cleanup_resolved(resolved: &[Resolved]) {
    for record in resolved.iter().rev() {
        if let Resolved::Archive { prepared, .. } = record {
            prepared.remove();
        }
    }
}

/// One contract entry's read-only outcome. Resolution continues past a
/// failed entry so the report can name every failed resource at once.
enum Outcome {
    Ready,
    /// The provider's typed error text (it starts with its category).
    Failed(String),
}

/// The check's read-only resolution: resolve every contract entry
/// against its binding without changing any external data. Archive
/// resources unpack into a private temporary staging that the caller
/// cleans; databases connect read-only and close. Required entries
/// without bindings fail here; optional unbound entries are simply
/// absent from the results (the callers report them as skipped).
#[cfg(feature = "host-platform")]
fn resolve_all(
    args: &LifecycleArgs,
    entries: &[ExternalEntry],
    bindings: &Bindings,
    what: &str,
) -> (Vec<Resolved>, Vec<(String, &'static str, Outcome)>) {
    let policy = zio_host::HostPolicy {
        read_roots: args.grant_dirs.clone(),
        environment: args.envs.iter().cloned().collect::<BTreeSet<_>>(),
        ..Default::default()
    };
    let resolver = match zio_host::providers::ExternalResolver::new(&policy) {
        Ok(resolver) => resolver,
        Err(error) => {
            // The authorization framework itself is unusable (a granted
            // root vanished, say): every required entry fails with it.
            return (
                Vec::new(),
                entries
                    .iter()
                    .filter(|entry| entry.required)
                    .map(|entry| {
                        (
                            entry.id.clone(),
                            entry.kind.as_str(),
                            Outcome::Failed(error.to_string()),
                        )
                    })
                    .collect(),
            );
        }
    };
    let mut resolved = Vec::with_capacity(entries.len());
    let mut results = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(binding) = bindings.get(&entry.id) else {
            if entry.required {
                results.push((
                    entry.id.clone(),
                    entry.kind.as_str(),
                    Outcome::Failed(format!(
                        "missing-required-resource: {what}: external resource {:?} is required \
                         but the bindings file has no binding for it",
                        entry.id
                    )),
                ));
            }
            continue; // optional and unbound: skipped, not failed
        };
        match resolver.resolve(entry, binding, what) {
            Ok(zio_host::providers::Resolved::Env(value)) => {
                resolved.push(Resolved::Env {
                    id: entry.id.clone(),
                    value,
                });
                results.push((entry.id.clone(), "env", Outcome::Ready));
            }
            Ok(zio_host::providers::Resolved::Secret(handle)) => {
                resolved.push(Resolved::Opaque {
                    id: entry.id.clone(),
                    handle,
                });
                results.push((entry.id.clone(), "secret", Outcome::Ready));
            }
            Ok(zio_host::providers::Resolved::PublicKey(handle)) => {
                resolved.push(Resolved::Opaque {
                    id: entry.id.clone(),
                    handle,
                });
                results.push((entry.id.clone(), "public-key", Outcome::Ready));
            }
            Ok(zio_host::providers::Resolved::Archive(prepared)) => {
                resolved.push(Resolved::Archive {
                    id: entry.id.clone(),
                    prepared,
                });
                results.push((entry.id.clone(), "archive", Outcome::Ready));
            }
            Ok(zio_host::providers::Resolved::Database(target)) => {
                match zio_host::providers::database::check_database(&target, entry, what) {
                    Ok(state) => {
                        resolved.push(Resolved::Database {
                            id: entry.id.clone(),
                            state,
                        });
                        results.push((entry.id.clone(), "database", Outcome::Ready));
                    }
                    Err(error) => results.push((
                        entry.id.clone(),
                        "database",
                        Outcome::Failed(error.to_string()),
                    )),
                }
            }
            Err(error) => results.push((
                entry.id.clone(),
                entry.kind.as_str(),
                Outcome::Failed(error.to_string()),
            )),
        }
    }
    (resolved, results)
}

/// The lean-build stub: an image without external contracts has nothing
/// to resolve; declared contracts need the trusted-host providers.
#[cfg(not(feature = "host-platform"))]
fn resolve_all(
    _args: &LifecycleArgs,
    entries: &[ExternalEntry],
    _bindings: &Bindings,
    what: &str,
) -> (Vec<Resolved>, Vec<(String, &'static str, Outcome)>) {
    let message = format!(
        "capability-denied: {what}: external contract resolution requires a zio build \
         with the host-platform feature"
    );
    let results = entries
        .iter()
        .filter(|entry| entry.required)
        .map(|entry| {
            (
                entry.id.clone(),
                entry.kind.as_str(),
                Outcome::Failed(message.clone()),
            )
        })
        .collect();
    (Vec::new(), results)
}

impl Resolved {
    /// Description for the report — safe identifiers only.
    fn describe(&self) -> String {
        match self {
            Resolved::Env { value, .. } => {
                // The injected variable name and observed type are safe
                // identifiers; the value is not printed.
                let type_text = match value.value {
                    Value::String(_) => "string",
                    Value::Integer(_) => "integer",
                    Value::Boolean(_) => "boolean",
                    _ => "value",
                };
                format!("name={} type={type_text}", value.name)
            }
            Resolved::Opaque { handle, .. } => {
                // The opaque handle prints as `#<secret {id}>` /
                // `#<public-key {id}>` — the safe identity only.
                format!("handle={handle}")
            }
            Resolved::Archive { prepared, .. } => {
                format!("mount={} verified", prepared.mount_point())
            }
            Resolved::Database { state, .. } => {
                // `connection` is a safe identity (sqlite path or
                // host:port/db); the check summary carries no credentials.
                format!(
                    "connection={} checks={}",
                    state.connection,
                    state.checks.len()
                )
            }
        }
    }
}

/// Report helper shared by check: prints one line per contract entry
/// and returns (ready, failed, skipped, first failure text).
fn report_entries(
    entries: &[ExternalEntry],
    resolved: &[Resolved],
    results: &[(String, &'static str, Outcome)],
) -> (usize, usize, usize, Option<String>) {
    let mut ready = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;
    let mut first_failure = None;
    for (id, kind, outcome) in results {
        match outcome {
            Outcome::Ready => {
                ready += 1;
                let record = resolved.iter().find(|r| r.id() == id).expect("resolved id");
                println!("ready {id} kind={kind} {}", record.describe());
            }
            Outcome::Failed(text) => {
                failed += 1;
                println!("failed {id} kind={kind} {text}");
                if first_failure.is_none() {
                    first_failure = Some(format!("{id} ({kind}): {}", category_of(text)));
                }
            }
        }
    }
    for entry in entries {
        let bound = results.iter().any(|(id, _, _)| id == &entry.id);
        if !bound {
            skipped += 1;
            println!(
                "skipped {} kind={} (optional, unbound)",
                entry.id,
                entry.kind.as_str()
            );
        }
    }
    (ready, failed, skipped, first_failure)
}

fn kind_name(kind: ImageKind) -> &'static str {
    if kind == ImageKind::App { "app" } else { "env" }
}

// ── check ────────────────────────────────────────────────────────

pub fn check_command(argv: &[String]) -> Result<(), EvalError> {
    let args = parse_lifecycle(argv, "check")?;
    let what = "image check";
    let bytes = std::fs::read(&args.image)
        .map_err(|error| EvalError::custom(format!("cannot read {}: {error}", args.image)))?;
    let product = open_product(bytes, what)?;
    let entries = product.manifest.external.clone().unwrap_or_default();
    let bindings = load_bindings(&args, &entries, what)?;

    println!(
        "image {} (zioge v{}, kind {}, runtime {})",
        args.image,
        zioge::ZIOGE_VERSION,
        kind_name(product.manifest.kind),
        product.manifest.runtime
    );
    if entries.is_empty() {
        println!("external contracts: none declared");
        println!("check ok: nothing to verify");
        return Ok(());
    }

    let (resolved, results) = resolve_all(&args, &entries, &bindings, what);
    let (ready, failed, skipped, first_failure) = report_entries(&entries, &resolved, &results);
    println!(
        "check: {ready} ready, {failed} failed, {skipped} skipped of {} resources",
        entries.len()
    );
    cleanup_resolved(&resolved);
    if failed > 0 {
        let detail = first_failure.expect("failed count > 0 implies a failure");
        return Err(EvalError::custom(format!(
            "check failed: {failed} of {} resources not ready (first failure: {detail})",
            entries.len()
        )));
    }
    Ok(())
}

// ── prepare ──────────────────────────────────────────────────────

/// What prepare will actually do, in a form both printable and
/// executable. SQL identifiers inside these actions were validated
/// against the injection-face rule when the plan was derived.
enum PrepAction {
    /// Informational only (bind-time resources, in-memory libraries).
    None,
    /// Expand the verified archive into the durable staging directory.
    ExpandArchive,
    /// Seed a fresh library: declared tables/columns, the version row,
    /// and marker rows — nothing else is fabricated.
    SqliteCreate {
        path: PathBuf,
        tables: Vec<(String, Vec<String>)>,
        version: Option<(String, String, String)>,
        markers: Vec<(String, String, String)>,
    },
    SqliteCreateTable {
        path: PathBuf,
        table: String,
        columns: Vec<String>,
    },
    SqliteAlterAddColumn {
        path: PathBuf,
        table: String,
        column: String,
    },
    SqliteCreateVersion {
        path: PathBuf,
        table: String,
        column: String,
        expected: String,
    },
    SqliteInsertMarker {
        path: PathBuf,
        table: String,
        column: String,
        value: String,
    },
    /// A destructive authorized reset: the existing file is not a
    /// usable SQLite database, so the deployment explicitly reclaims it
    /// with the declared schema.
    SqliteReset {
        path: PathBuf,
        tables: Vec<(String, Vec<String>)>,
        version: Option<(String, String, String)>,
        markers: Vec<(String, String, String)>,
    },
}

struct PrepItem {
    id: String,
    kind: &'static str,
    text: String,
    category: &'static str,
    destructive: bool,
    /// Actions with no provider-defined executable path in this
    /// delivery (schema version migration, exact-snapshot restore,
    /// business-row import) stay refused even with the authorization
    /// flag — honesty over pretense.
    executable: bool,
    action: PrepAction,
}

impl PrepItem {
    fn already(id: &str, kind: &'static str, text: String) -> Self {
        PrepItem {
            id: id.to_string(),
            kind,
            text: format!("already {text}"),
            category: "none",
            destructive: false,
            executable: false,
            action: PrepAction::None,
        }
    }
}

pub fn prepare_command(argv: &[String]) -> Result<(), EvalError> {
    let args = parse_lifecycle(argv, "prepare")?;
    let what = "image prepare";
    let bytes = std::fs::read(&args.image)
        .map_err(|error| EvalError::custom(format!("cannot read {}: {error}", args.image)))?;
    let product = open_product(bytes, what)?;
    let entries = product.manifest.external.clone().unwrap_or_default();
    let bindings = load_bindings(&args, &entries, what)?;

    println!(
        "image {} (zioge v{}, kind {}, runtime {})",
        args.image,
        zioge::ZIOGE_VERSION,
        kind_name(product.manifest.kind),
        product.manifest.runtime
    );
    if entries.is_empty() {
        println!("external contracts: none declared; nothing to prepare");
        return Ok(());
    }
    prepare_impl(args, entries, bindings, what)
}

#[cfg(feature = "host-platform")]
fn prepare_impl(
    args: LifecycleArgs,
    entries: Vec<ExternalEntry>,
    bindings: Bindings,
    what: &'static str,
) -> Result<(), EvalError> {
    let resolver = {
        let policy = zio_host::HostPolicy {
            read_roots: args.grant_dirs.clone(),
            environment: args.envs.iter().cloned().collect::<BTreeSet<_>>(),
            ..Default::default()
        };
        zio_host::providers::ExternalResolver::new(&policy)?
    };

    // The prepare root is explicit and travels in the output: it is the
    // deployment's durable artifact location. It is created only after
    // the plan's refusal gates pass, so a refused prepare leaves no
    // artifact tree behind.
    let image_path = PathBuf::from(&args.image);
    let stem = image_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_string());
    let prepare_root = args.prepare_root.clone().unwrap_or_else(|| {
        image_path
            .parent()
            .unwrap_or(Path::new("."))
            .join(format!("zio-prepare-{stem}"))
    });

    let mut plan: Vec<PrepItem> = Vec::new();
    for entry in &entries {
        let Some(binding) = bindings.get(&entry.id) else {
            if entry.required {
                return Err(EvalError::custom(format!(
                    "missing-required-resource: {what}: external resource {:?} is required \
                     but has no binding; prepare refuses to guess where it comes from",
                    entry.id
                )));
            }
            println!(
                "skipped {} kind={} (optional, unbound)",
                entry.id,
                entry.kind.as_str()
            );
            continue;
        };
        let item = match entry.kind {
            ExternalKind::Env | ExternalKind::Secret | ExternalKind::PublicKey => PrepItem {
                id: entry.id.clone(),
                kind: entry.kind.as_str(),
                text: format!(
                    "bind at run (provider {} {:?})",
                    binding.provider.as_str(),
                    binding.reference
                ),
                category: "bind-time",
                destructive: false,
                executable: false,
                action: PrepAction::None,
            },
            ExternalKind::Archive => {
                prepare_archive_plan(&resolver, entry, binding, &prepare_root, what)?
            }
            ExternalKind::Database => {
                for item in prepare_database_plan(entry, binding, what)? {
                    plan.push(item);
                }
                continue;
            }
        };
        plan.push(item);
    }

    for item in &plan {
        if item.text.starts_with("already") {
            println!("plan {} {}: {}", item.id, item.kind, item.text);
        } else {
            println!(
                "plan {} {}: {} [{}]",
                item.id, item.kind, item.text, item.category
            );
        }
    }

    let destructive: Vec<&PrepItem> = plan.iter().filter(|item| item.destructive).collect();
    if !destructive.is_empty() && !args.authorize_destructive {
        println!("refused: destructive actions need --authorize-destructive:");
        for item in &destructive {
            println!("  {} {}: {}", item.id, item.kind, item.text);
        }
        println!("no destructive action executed; external data unchanged");
        return Err(EvalError::custom(format!(
            "prepare failed: {} destructive action(s) refused without --authorize-destructive",
            destructive.len()
        )));
    }
    for item in plan
        .iter()
        .filter(|item| item.destructive && !item.executable)
    {
        println!(
            "refused {} {}: {} [{}]: no provider-defined path in this delivery; \
             migrate or restore out-of-band",
            item.id, item.kind, item.text, item.category
        );
    }
    if plan.iter().any(|item| item.destructive && !item.executable) {
        return Err(EvalError::custom(
            "prepare failed: destructive action(s) have no provider-defined path",
        ));
    }

    std::fs::create_dir_all(&prepare_root).map_err(|error| {
        EvalError::custom(format!(
            "backend-failed: {what}: create prepare root {}: {error}",
            prepare_root.display()
        ))
    })?;

    // Execution. Every action is a provider-defined mutation of this
    // deployment's own prepared artifacts — never of pre-existing
    // external data beyond the authorized destructive set.
    let mut executed = 0usize;
    let mut already = 0usize;
    for entry in &entries {
        let Some(binding) = bindings.get(&entry.id) else {
            continue;
        };
        let items: Vec<&PrepItem> = plan.iter().filter(|item| item.id == entry.id).collect();
        match entry.kind {
            ExternalKind::Archive => {
                let item = items.first().expect("archive plan item exists");
                if item.text.starts_with("already") {
                    already += 1;
                    println!(
                        "already {} archive: staged at {}",
                        entry.id,
                        staging_path(&prepare_root, &entry.id).display()
                    );
                } else {
                    let files = expand_archive(&resolver, entry, binding, &prepare_root, what)?;
                    executed += 1;
                    println!(
                        "execute {} archive: expanded {files} file(s) -> {}",
                        entry.id,
                        staging_path(&prepare_root, &entry.id).display()
                    );
                }
            }
            ExternalKind::Database => {
                let actions: Vec<&&PrepItem> = items
                    .iter()
                    .filter(|item| !matches!(item.action, PrepAction::None))
                    .collect();
                if actions.is_empty() {
                    already += 1;
                    continue;
                }
                // Files this prepare creates are its own temporary
                // artifacts: a failing action cleans them so a failed
                // prepare leaves no half-ready library behind.
                // Pre-existing files are never in cleanup scope.
                let created: Vec<PathBuf> = actions
                    .iter()
                    .filter_map(|action| match &action.action {
                        PrepAction::SqliteCreate { path, .. }
                        | PrepAction::SqliteReset { path, .. } => Some(path.clone()),
                        _ => None,
                    })
                    .filter(|path| !path.exists())
                    .collect();
                for item in actions {
                    if let Err(error) = execute_sqlite_action(item, what) {
                        for path in &created {
                            let _ = std::fs::remove_file(path);
                        }
                        return Err(error);
                    }
                    executed += 1;
                    println!(
                        "execute {} database: {} [{}]",
                        entry.id, item.text, item.category
                    );
                }
            }
            _ => {}
        }
    }

    // Self-verification with the P3 checker: a prepare that leaves the
    // bound resources not-ready is a failed prepare, not a claim.
    let mut verified = 0usize;
    for entry in &entries {
        if entry.kind != ExternalKind::Database {
            continue;
        }
        let Some(binding) = bindings.get(&entry.id) else {
            continue;
        };
        let target = zio_host::providers::database::bind_database(entry, binding, what)?;
        let state = zio_host::providers::database::check_database(&target, entry, what)?;
        verified += 1;
        println!(
            "verified {} database: {} check(s) passed",
            entry.id,
            state.checks.len()
        );
    }

    println!("prepare root: {}", prepare_root.display());
    println!(
        "prepared {}: {executed} executed, {already} already satisfied, {verified} database(s) verified",
        args.image
    );
    Ok(())
}

/// Lean-build stub: preparing real resources needs the trusted-host
/// providers; the command refuses instead of pretending.
#[cfg(not(feature = "host-platform"))]
fn prepare_impl(
    _args: LifecycleArgs,
    _entries: Vec<ExternalEntry>,
    _bindings: Bindings,
    what: &'static str,
) -> Result<(), EvalError> {
    Err(EvalError::custom(format!(
        "capability-denied: {what}: resource preparation requires a zio build with the \
         host-platform feature"
    )))
}

fn staging_path(prepare_root: &Path, id: &str) -> PathBuf {
    prepare_root.join(sanitize_id(id))
}

/// The archive plan: verify the source against the contract digest
/// (read-only) and report whether the durable staging is already in
/// place. Expansion happens in the execute phase.
#[cfg(feature = "host-platform")]
fn prepare_archive_plan(
    resolver: &zio_host::providers::ExternalResolver,
    entry: &ExternalEntry,
    binding: &Binding,
    prepare_root: &Path,
    what: &str,
) -> Result<PrepItem, EvalError> {
    let path = format!("{what}: external resource {:?}", entry.id);
    let sha256 = archive_contract_digest(entry, &path)?;
    let source = PathBuf::from(&binding.reference);
    let granted = resolver.granted_read_path(&source, &path)?;
    let actual = sha256_file(&granted).map_err(|error| {
        EvalError::custom(format!(
            "artifact-unavailable: {path}: {}: {error}",
            binding.reference
        ))
    })?;
    if actual != sha256 {
        return Err(EvalError::custom(format!(
            "archive-verification-failed: {path}: digest mismatch (contract {sha256}, actual {actual})"
        )));
    }
    let staging = staging_path(prepare_root, &entry.id);
    let record = read_prepare_record(prepare_root, &entry.id);
    let satisfied = record
        .as_ref()
        .is_some_and(|record| record.source_sha256 == sha256)
        && staging.is_dir();
    if satisfied {
        return Ok(PrepItem::already(
            &entry.id,
            "archive",
            format!("staged at {} (digest matches)", staging.display()),
        ));
    }
    Ok(PrepItem {
        id: entry.id.clone(),
        kind: "archive",
        text: format!(
            "expand {} -> {} (source digest {sha256})",
            binding.reference,
            staging.display()
        ),
        category: "expand",
        destructive: false,
        executable: true,
        action: PrepAction::ExpandArchive,
    })
}

/// Expand the verified archive into the durable staging directory with
/// the shared tar.gz defense line (budget = contract :max-bytes). A
/// previous staging is replaced: it is this deployment's own prepared
/// artifact, not external data.
#[cfg(feature = "host-platform")]
fn expand_archive(
    resolver: &zio_host::providers::ExternalResolver,
    entry: &ExternalEntry,
    binding: &Binding,
    prepare_root: &Path,
    what: &str,
) -> Result<usize, EvalError> {
    use zio_core::archive_tar::{GZIP_MAGIC, TarLimits, extract_tar_gz};

    let path = format!("{what}: external resource {:?}", entry.id);
    let sha256 = archive_contract_digest(entry, &path)?;
    let max_bytes = entry.int_field("max-bytes").ok_or_else(|| {
        EvalError::custom(format!(
            "invalid-input: {path}: archive contract requires :max-bytes"
        ))
    })?;
    if max_bytes <= 0 {
        return Err(EvalError::custom(format!(
            "invalid-input: {path}: :max-bytes must be positive"
        )));
    }
    let granted = resolver.granted_read_path(Path::new(&binding.reference), &path)?;
    {
        let mut file = std::fs::File::open(&granted).map_err(|error| {
            EvalError::custom(format!(
                "artifact-unavailable: {path}: {}: {error}",
                binding.reference
            ))
        })?;
        let mut magic = [0u8; 2];
        let read = std::io::Read::read(&mut file, &mut magic).map_err(|error| {
            EvalError::custom(format!(
                "artifact-unavailable: {path}: {}: {error}",
                binding.reference
            ))
        })?;
        if read < 2 || magic != GZIP_MAGIC {
            return Err(EvalError::custom(format!(
                "archive-verification-failed: {path}: file {} is not gzip",
                binding.reference
            )));
        }
        drop(file);
    }
    // Digest over the exact bytes that will be expanded.
    let actual = sha256_file(&granted).map_err(|error| {
        EvalError::custom(format!(
            "artifact-unavailable: {path}: {}: {error}",
            binding.reference
        ))
    })?;
    if actual != sha256 {
        return Err(EvalError::custom(format!(
            "archive-verification-failed: {path}: digest mismatch (contract {sha256}, actual {actual})"
        )));
    }

    let staging = staging_path(prepare_root, &entry.id);
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|error| {
            EvalError::custom(format!("backend-failed: {path}: clear staging: {error}"))
        })?;
    }
    std::fs::create_dir_all(&staging)
        .map_err(|error| EvalError::custom(format!("backend-failed: {path}: staging: {error}")))?;
    let result = {
        let mut file = std::fs::File::open(&granted).map_err(|error| {
            EvalError::custom(format!(
                "artifact-unavailable: {path}: {}: {error}",
                binding.reference
            ))
        })?;
        extract_tar_gz(
            &mut file,
            &staging,
            &|_: &Path| Ok(()),
            &TarLimits {
                max_total_bytes: max_bytes as u64,
                ..TarLimits::default()
            },
            &path,
        )
    };
    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(EvalError::custom(format!(
            "archive-verification-failed: {path}: {error}"
        )));
    }
    let files = count_files(&staging);
    write_prepare_record(
        prepare_root,
        &entry.id,
        &PrepareRecord {
            source_sha256: sha256,
            files,
        },
        what,
    )?;
    Ok(files)
}

fn archive_contract_digest(entry: &ExternalEntry, what: &str) -> Result<String, EvalError> {
    let sha256 = entry.str_field("sha256").ok_or_else(|| {
        EvalError::custom(format!(
            "invalid-input: {what}: archive contract requires :sha256"
        ))
    })?;
    if sha256.len() != 64
        || !sha256
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err(EvalError::custom(format!(
            "invalid-input: {what}: :sha256 must be 64 lowercase hex characters"
        )));
    }
    Ok(sha256.to_string())
}

/// The durable-staging record: which source digest this staging came
/// from. Restricted data, one small file beside the staging directory —
/// how a repeated prepare recognizes "already satisfied" without
/// re-expanding.
struct PrepareRecord {
    source_sha256: String,
    files: usize,
}

fn record_path(prepare_root: &Path, id: &str) -> PathBuf {
    prepare_root.join(format!("{}.prepare", sanitize_id(id)))
}

fn read_prepare_record(prepare_root: &Path, id: &str) -> Option<PrepareRecord> {
    let text = std::fs::read_to_string(record_path(prepare_root, id)).ok()?;
    let data = zio_core::image::zioge::parse_zdata(&text, "prepare record").ok()?;
    let map = data.as_map()?;
    let source_sha256 = map.get("source-sha256")?.as_str()?.to_string();
    let files = map.get("files")?.as_int()? as usize;
    Some(PrepareRecord {
        source_sha256,
        files,
    })
}

fn write_prepare_record(
    prepare_root: &Path,
    id: &str,
    record: &PrepareRecord,
    what: &str,
) -> Result<(), EvalError> {
    use zio_core::image::zioge::{ZData, emit_zdata};
    let mut map = std::collections::BTreeMap::new();
    map.insert("schema".to_string(), ZData::Int(1));
    map.insert(
        "source-sha256".to_string(),
        ZData::Str(record.source_sha256.clone()),
    );
    map.insert("files".to_string(), ZData::Int(record.files as i64));
    let text = format!(
        ";; zio image prepare record; do not edit.\n{}\n",
        emit_zdata(&ZData::Map(map), 0)
    );
    std::fs::write(record_path(prepare_root, id), text)
        .map_err(|error| EvalError::custom(format!("backend-failed: {what}: record: {error}")))
}

fn count_files(root: &Path) -> usize {
    let mut count = 0usize;
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() {
                count += count_files(&path);
            } else {
                count += 1;
            }
        }
    }
    count
}

fn sanitize_id(id: &str) -> String {
    let sanitized: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "resource".to_string()
    } else {
        sanitized
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|error| error.to_string())?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// The SQLite schema pieces a prepare plan derives from the contract:
/// the same shapes the provider's checker validates, re-derived here so
/// the plan can name the exact table, column or row it will create.
/// Every identifier passes the injection-face rule.
struct SqlitePlan {
    version: Option<(String, String, String)>,
    columns: Vec<(String, Vec<String>)>,
    markers: Vec<(String, String, String)>,
    row_datasets: Vec<(String, i64)>,
    snapshot_sha256: Option<String>,
}

fn sqlite_plan_from(entry: &ExternalEntry, what: &str) -> Result<SqlitePlan, EvalError> {
    use zio_core::image::zioge::ZData;
    use zio_host::providers::validate_sql_identifier;
    let path = format!("{what}: external resource {:?}", entry.id);
    let identifier = |name: &str, context: &str| -> Result<String, EvalError> {
        validate_sql_identifier(name).map_err(|_| {
            EvalError::custom(format!(
                "invalid-input: {path}: {context} {name:?} is not a plain SQL identifier"
            ))
        })?;
        Ok(name.to_string())
    };
    let mut plan = SqlitePlan {
        version: None,
        columns: Vec::new(),
        markers: Vec::new(),
        row_datasets: Vec::new(),
        snapshot_sha256: None,
    };
    let Some(schema) = entry.map_field("schema") else {
        return Ok(plan);
    };
    if let Some(value) = schema.get("version") {
        let map = value.as_map().ok_or_else(|| {
            EvalError::custom(format!(
                "invalid-input: {path}: :schema :version must be a keyword map"
            ))
        })?;
        let field = |name: &str| -> Result<String, EvalError> {
            map.get(name)
                .and_then(ZData::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :schema :version :{name} must be a string"
                    ))
                })
        };
        let table = identifier(&field("table")?, ":schema :version :table")?;
        let column = identifier(&field("column")?, ":schema :version :column")?;
        let expected = field("expected")?;
        plan.version = Some((table, column, expected));
    }
    if let Some(value) = schema.get("columns") {
        let map = value.as_map().ok_or_else(|| {
            EvalError::custom(format!(
                "invalid-input: {path}: :schema :columns must be a keyword map"
            ))
        })?;
        for (table, columns) in map {
            let table = identifier(table, ":schema :columns")?;
            let items = columns.as_vec().ok_or_else(|| {
                EvalError::custom(format!(
                    "invalid-input: {path}: :schema :columns :{table} must be a vector of strings"
                ))
            })?;
            let mut required = Vec::new();
            for item in items {
                let column = item.as_str().ok_or_else(|| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :schema :columns :{table} entries must be strings"
                    ))
                })?;
                required.push(identifier(column, ":schema :columns")?);
            }
            plan.columns.push((table, required));
        }
    }
    if let Some(value) = schema.get("snapshot") {
        let map = value.as_map().ok_or_else(|| {
            EvalError::custom(format!(
                "invalid-input: {path}: :schema :snapshot must be a keyword map"
            ))
        })?;
        let sha256 = map
            .get("sha256")
            .and_then(ZData::as_str)
            .ok_or_else(|| {
                EvalError::custom(format!(
                    "invalid-input: {path}: :schema :snapshot :sha256 must be a string"
                ))
            })?
            .to_string();
        plan.snapshot_sha256 = Some(sha256);
    }
    if let Some(items) = entry.vec_field("datasets") {
        for item in items {
            let map = item.as_map().ok_or_else(|| {
                EvalError::custom(format!(
                    "invalid-input: {path}: :datasets entries must be keyword maps"
                ))
            })?;
            let name = map
                .get("name")
                .and_then(ZData::as_str)
                .ok_or_else(|| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :datasets entries require a string :name"
                    ))
                })?
                .to_string();
            let name = identifier(&name, ":datasets")?;
            if let Some(rows) = map.get("rows") {
                let expected = rows.as_int().ok_or_else(|| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :datasets {name:?} :rows must be an integer"
                    ))
                })?;
                plan.row_datasets.push((name, expected));
            } else if let Some(marker) = map.get("marker") {
                let marker_map = marker.as_map().ok_or_else(|| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :datasets {name:?} :marker must be a keyword map"
                    ))
                })?;
                let column = marker_map
                    .get("column")
                    .and_then(ZData::as_str)
                    .ok_or_else(|| {
                        EvalError::custom(format!(
                            "invalid-input: {path}: :datasets {name:?} :marker :column must be a string"
                        ))
                    })?
                    .to_string();
                let column = identifier(&column, ":marker :column")?;
                let value = marker_map
                    .get("value")
                    .and_then(ZData::as_str)
                    .ok_or_else(|| {
                        EvalError::custom(format!(
                            "invalid-input: {path}: :datasets {name:?} :marker :value must be a string"
                        ))
                    })?
                    .to_string();
                // The seeded table must be able to hold its own marker:
                // a marker column outside the declared :columns would
                // fail only at execute time.
                let declared = plan
                    .columns
                    .iter()
                    .find(|(table, _)| *table == name)
                    .map(|(_, columns)| columns);
                if let Some(columns) = declared {
                    if !columns.iter().any(|present| present == &column) {
                        return Err(EvalError::custom(format!(
                            "invalid-input: {path}: :datasets {name:?} marker column {column:?} is not \
                             among the table's declared :schema :columns"
                        )));
                    }
                }
                plan.markers.push((name, column, value));
            }
        }
    }
    Ok(plan)
}

/// Seed statements for the declared schema: tables with their columns,
/// the version row, and marker rows. Business rows are never fabricated.
fn seed_statements(
    plan: &SqlitePlan,
) -> (
    Vec<(String, Vec<String>)>,
    Option<(String, String, String)>,
    Vec<(String, String, String)>,
) {
    let mut tables: Vec<(String, Vec<String>)> = Vec::new();
    for (table, columns) in &plan.columns {
        if !tables.iter().any(|(name, _)| name == table) {
            tables.push((table.clone(), columns.clone()));
        }
    }
    (tables, plan.version.clone(), plan.markers.clone())
}

#[cfg(feature = "host-platform")]
fn prepare_database_plan(
    entry: &ExternalEntry,
    binding: &Binding,
    what: &str,
) -> Result<Vec<PrepItem>, EvalError> {
    use rusqlite::OpenFlags;

    let path = format!("{what}: external resource {:?}", entry.id);
    if binding.provider != Provider::Sqlite {
        return Err(EvalError::custom(format!(
            "invalid-input: {path}: contract driver sqlite does not match binding provider {:?}",
            binding.provider.as_str()
        )));
    }
    if binding.reference != ":memory:" && !Path::new(&binding.reference).is_absolute() {
        return Err(EvalError::custom(format!(
            "invalid-input: {path}: sqlite :ref must be an absolute library path or :memory:"
        )));
    }
    let plan = sqlite_plan_from(entry, what)?;
    let id = entry.id.clone();
    let target = binding.reference.clone();

    if target == ":memory:" {
        return Ok(vec![PrepItem {
            id,
            kind: "database",
            text: "in-memory target; nothing durable to prepare".to_string(),
            category: "bind-time",
            destructive: false,
            executable: false,
            action: PrepAction::None,
        }]);
    }
    let db_path = PathBuf::from(&target);

    if !db_path.exists() {
        let (tables, version, markers) = seed_statements(&plan);
        let schema_text = tables
            .iter()
            .map(|(table, columns)| format!("{table}({})", columns.join(", ")))
            .collect::<Vec<_>>()
            .join(", ");
        let mut items = vec![PrepItem {
            id: id.clone(),
            kind: "database",
            text: format!("create {target} (schema: {schema_text})"),
            category: "create",
            destructive: false,
            executable: true,
            action: PrepAction::SqliteCreate {
                path: db_path,
                tables,
                version,
                markers,
            },
        }];
        for (dataset, expected) in &plan.row_datasets {
            items.push(PrepItem {
                id: id.clone(),
                kind: "database",
                text: format!("import dataset {dataset:?} ({expected} rows)"),
                category: "import",
                destructive: false,
                // No seed source is declared; prepare never fabricates
                // business rows. The closing verification reports the
                // gap instead of pretending.
                executable: false,
                action: PrepAction::None,
            });
        }
        return Ok(items);
    }

    // Observe the existing library read-only; a file that is not a
    // usable SQLite database is the authorized-reset case.
    let observation = rusqlite::Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    );
    let invalid_library = match &observation {
        Err(_) => true,
        Ok(connection) => connection
            .query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| {
                row.get::<_, i64>(0)
            })
            .is_err(),
    };
    if invalid_library {
        let (tables, version, markers) = seed_statements(&plan);
        return Ok(vec![PrepItem {
            id,
            kind: "database",
            text: format!("reset {target} (existing file is not a usable SQLite database)"),
            category: "migrate",
            destructive: true,
            executable: true,
            action: PrepAction::SqliteReset {
                path: db_path,
                tables,
                version,
                markers,
            },
        }]);
    }
    let connection = observation.expect("observed usable library");
    let table_exists = |name: &str| -> Result<bool, EvalError> {
        let present: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [name],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| {
                EvalError::custom(format!("schema-incompatible: {path}: table check: {error}"))
            })?;
        Ok(present > 0)
    };
    let columns_of = |name: &str| -> Result<Vec<String>, EvalError> {
        let mut statement = connection
            .prepare(&format!("PRAGMA table_info(\"{name}\")"))
            .map_err(|error| {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: columns of {name:?}: {error}"
                ))
            })?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: columns of {name:?}: {error}"
                ))
            })?
            .filter_map(|row| row.ok())
            .collect();
        Ok(columns)
    };

    let mut items = Vec::new();
    for (table, columns) in &plan.columns {
        if !table_exists(table)? {
            if columns.is_empty() {
                return Err(EvalError::custom(format!(
                    "invalid-input: {path}: table {table:?} needs :schema :columns to seed a schema"
                )));
            }
            items.push(PrepItem {
                id: id.clone(),
                kind: "database",
                text: format!("create table {table} ({})", columns.join(", ")),
                category: "create",
                destructive: false,
                executable: true,
                action: PrepAction::SqliteCreateTable {
                    path: db_path.clone(),
                    table: table.clone(),
                    columns: columns.clone(),
                },
            });
        }
    }
    for (table, required) in &plan.columns {
        if !table_exists(table)? {
            continue; // reported above as a create action
        }
        let observed = columns_of(table)?;
        if observed.is_empty() {
            continue;
        }
        for column in required {
            if !observed.iter().any(|present| present == column) {
                items.push(PrepItem {
                    id: id.clone(),
                    kind: "database",
                    text: format!("alter table {table} add column {column}"),
                    category: "migrate",
                    destructive: true,
                    executable: true,
                    action: PrepAction::SqliteAlterAddColumn {
                        path: db_path.clone(),
                        table: table.clone(),
                        column: column.clone(),
                    },
                });
            }
        }
    }
    if let Some((table, column, expected)) = &plan.version {
        if table_exists(table)? {
            let observed: Option<String> = connection
                .query_row(
                    &format!("SELECT \"{column}\" FROM \"{table}\" LIMIT 1"),
                    [],
                    |row| {
                        row.get::<_, rusqlite::types::Value>(0)
                            .map(|value| match value {
                                rusqlite::types::Value::Text(text) => text,
                                rusqlite::types::Value::Integer(number) => number.to_string(),
                                rusqlite::types::Value::Real(number) => number.to_string(),
                                _ => String::new(),
                            })
                    },
                )
                .ok();
            match observed {
                Some(text) if text == *expected => {}
                Some(text) => items.push(PrepItem {
                    id: id.clone(),
                    kind: "database",
                    text: format!(
                        "migrate schema version {text:?} -> {expected:?} in {table}.{column}"
                    ),
                    category: "migrate",
                    destructive: true,
                    // Writing a version number does not migrate a
                    // schema; prepare does not lie about that.
                    executable: false,
                    action: PrepAction::None,
                }),
                None => items.push(PrepItem {
                    id: id.clone(),
                    kind: "database",
                    text: format!("record schema version {expected:?} in {table}.{column}"),
                    category: "migrate",
                    destructive: true,
                    executable: false,
                    action: PrepAction::None,
                }),
            }
        } else {
            items.push(PrepItem {
                id: id.clone(),
                kind: "database",
                text: format!("create version table {table} ({column}={expected:?})"),
                category: "create",
                destructive: false,
                executable: true,
                action: PrepAction::SqliteCreateVersion {
                    path: db_path.clone(),
                    table: table.clone(),
                    column: column.clone(),
                    expected: expected.clone(),
                },
            });
        }
    }
    for (dataset, column, value) in &plan.markers {
        if !table_exists(dataset)? {
            continue; // created above; the marker inserts with the seed
        }
        let present: i64 = connection
            .query_row(
                &format!("SELECT COUNT(*) FROM \"{dataset}\" WHERE \"{column}\" = ?1"),
                [value],
                |row| row.get(0),
            )
            .unwrap_or(0);
        if present == 0 {
            items.push(PrepItem {
                id: id.clone(),
                kind: "database",
                text: format!("insert marker row {dataset}.{column} = {value:?}"),
                category: "import",
                destructive: false,
                executable: true,
                action: PrepAction::SqliteInsertMarker {
                    path: db_path.clone(),
                    table: dataset.clone(),
                    column: column.clone(),
                    value: value.clone(),
                },
            });
        }
    }
    for (dataset, expected) in &plan.row_datasets {
        if !table_exists(dataset)? {
            continue;
        }
        let observed: i64 = connection
            .query_row(&format!("SELECT COUNT(*) FROM \"{dataset}\""), [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap_or(0);
        if observed != *expected {
            items.push(PrepItem {
                id: id.clone(),
                kind: "database",
                text: format!(
                    "import dataset {dataset:?} ({observed} rows observed, contract requires {expected})"
                ),
                category: "import",
                destructive: false,
                executable: false,
                action: PrepAction::None,
            });
        }
    }
    if let Some(expected) = &plan.snapshot_sha256 {
        let actual = sha256_file(&db_path).ok();
        if actual.as_deref() != Some(expected.as_str()) {
            items.push(PrepItem {
                id: id.clone(),
                kind: "database",
                text: format!("restore snapshot {expected} into {target}"),
                category: "import",
                destructive: true,
                // The snapshot artifact itself is not named anywhere in
                // this delivery; prepare refuses instead of guessing.
                executable: false,
                action: PrepAction::None,
            });
        }
    }
    if items.is_empty() {
        items.push(PrepItem::already(
            &id,
            "database",
            format!("satisfied ({target})"),
        ));
    }
    Ok(items)
}

/// Execute one authorized SQLite action. This is prepare's only write
/// path — the deployment's own seed or authorized reset, never an
/// implicit overwrite of business data.
#[cfg(feature = "host-platform")]
fn execute_sqlite_action(item: &PrepItem, what: &str) -> Result<(), EvalError> {
    use rusqlite::Connection;

    let open = |path: &Path| -> Result<Connection, EvalError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                EvalError::custom(format!(
                    "backend-failed: {what}: {}: {error}",
                    path.display()
                ))
            })?;
        }
        Connection::open(path).map_err(|error| {
            EvalError::custom(format!(
                "backend-failed: {what}: {}: {error}",
                path.display()
            ))
        })
    };
    let close = |connection: Connection| -> Result<(), EvalError> {
        connection.close().map_err(|(_, error)| {
            EvalError::custom(format!("backend-failed: {what}: close: {error}"))
        })
    };
    match &item.action {
        PrepAction::SqliteCreate {
            path,
            tables,
            version,
            markers,
        }
        | PrepAction::SqliteReset {
            path,
            tables,
            version,
            markers,
        } => {
            if matches!(item.action, PrepAction::SqliteReset { .. }) && path.exists() {
                std::fs::remove_file(path).map_err(|error| {
                    EvalError::custom(format!(
                        "backend-failed: {what}: reset {}: {error}",
                        path.display()
                    ))
                })?;
            }
            let connection = open(path)?;
            for (table, columns) in tables {
                let column_list = columns
                    .iter()
                    .map(|column| format!("\"{column}\" TEXT"))
                    .collect::<Vec<_>>()
                    .join(", ");
                connection
                    .execute(
                        &format!("CREATE TABLE IF NOT EXISTS \"{table}\" ({column_list})"),
                        [],
                    )
                    .map_err(|error| {
                        EvalError::custom(format!(
                            "backend-failed: {what}: create {table}: {error}"
                        ))
                    })?;
            }
            if let Some((table, column, expected)) = version {
                connection
                    .execute(
                        &format!("CREATE TABLE IF NOT EXISTS \"{table}\" (\"{column}\" TEXT)"),
                        [],
                    )
                    .map_err(|error| {
                        EvalError::custom(format!(
                            "backend-failed: {what}: create {table}: {error}"
                        ))
                    })?;
                connection
                    .execute(
                        &format!("INSERT INTO \"{table}\" (\"{column}\") VALUES (?1)"),
                        [expected],
                    )
                    .map_err(|error| {
                        EvalError::custom(format!("backend-failed: {what}: seed version: {error}"))
                    })?;
            }
            for (table, column, value) in markers {
                connection
                    .execute(
                        &format!("INSERT INTO \"{table}\" (\"{column}\") VALUES (?1)"),
                        [value],
                    )
                    .map_err(|error| {
                        EvalError::custom(format!(
                            "backend-failed: {what}: insert marker {table}.{column}: {error}"
                        ))
                    })?;
            }
            close(connection)
        }
        PrepAction::SqliteCreateTable {
            path,
            table,
            columns,
        } => {
            let connection = open(path)?;
            let column_list = columns
                .iter()
                .map(|column| format!("\"{column}\" TEXT"))
                .collect::<Vec<_>>()
                .join(", ");
            connection
                .execute(
                    &format!("CREATE TABLE IF NOT EXISTS \"{table}\" ({column_list})"),
                    [],
                )
                .map_err(|error| {
                    EvalError::custom(format!("backend-failed: {what}: create {table}: {error}"))
                })?;
            close(connection)
        }
        PrepAction::SqliteAlterAddColumn {
            path,
            table,
            column,
        } => {
            let connection = open(path)?;
            connection
                .execute(
                    &format!("ALTER TABLE \"{table}\" ADD COLUMN \"{column}\" TEXT"),
                    [],
                )
                .map_err(|error| {
                    EvalError::custom(format!("backend-failed: {what}: alter {table}: {error}"))
                })?;
            close(connection)
        }
        PrepAction::SqliteCreateVersion {
            path,
            table,
            column,
            expected,
        } => {
            let connection = open(path)?;
            connection
                .execute(
                    &format!("CREATE TABLE IF NOT EXISTS \"{table}\" (\"{column}\" TEXT)"),
                    [],
                )
                .map_err(|error| {
                    EvalError::custom(format!("backend-failed: {what}: create {table}: {error}"))
                })?;
            connection
                .execute(
                    &format!("INSERT INTO \"{table}\" (\"{column}\") VALUES (?1)"),
                    [expected],
                )
                .map_err(|error| {
                    EvalError::custom(format!("backend-failed: {what}: seed version: {error}"))
                })?;
            close(connection)
        }
        PrepAction::SqliteInsertMarker {
            path,
            table,
            column,
            value,
        } => {
            let connection = open(path)?;
            connection
                .execute(
                    &format!("INSERT INTO \"{table}\" (\"{column}\") VALUES (?1)"),
                    [value],
                )
                .map_err(|error| {
                    EvalError::custom(format!(
                        "backend-failed: {what}: insert marker {table}.{column}: {error}"
                    ))
                })?;
            close(connection)
        }
        PrepAction::ExpandArchive => {
            // Archive expansion is executed through expand_archive in
            // the archive branch; this arm only keeps the match total.
            Ok(())
        }
        PrepAction::None => Ok(()),
    }
}

// ── run ──────────────────────────────────────────────────────────

/// File access for a lifecycle run: the granted roots keep the existing
/// canary discipline, and the resolved archive resources answer at
/// their contract mount points. Mounts add routes; they never relax the
/// grant boundary — an ungranted host path is still refused by name.
struct MountedGrantHost {
    inner: GrantIoHost,
    mounts: Vec<(String, Arc<dyn IoHost>)>,
}

impl MountedGrantHost {
    /// Longest-prefix, segment-boundary routing (the same rule the VFS
    /// mount router keeps): `/res` does not capture `/resx`.
    fn route(&self, path: &str) -> Option<(Arc<dyn IoHost>, String)> {
        if !path.starts_with('/') {
            return None;
        }
        let mut best: Option<(usize, Arc<dyn IoHost>, String)> = None;
        for (point, host) in &self.mounts {
            let rest = if point == "/" {
                path.strip_prefix('/')?
            } else if path == point {
                ""
            } else {
                let rest = path.strip_prefix(point)?;
                if !rest.starts_with('/') {
                    continue;
                }
                rest.strip_prefix('/').unwrap_or(rest)
            };
            let better = best
                .as_ref()
                .is_none_or(|(length, _, _)| point.len() > *length);
            if better {
                best = Some((point.len(), Arc::clone(host), rest.to_string()));
            }
        }
        best.map(|(_, host, rest)| (host, rest))
    }
}

impl IoHost for MountedGrantHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.inner.print(msg)
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.inner.println(msg)
    }

    fn read_line(&self) -> Result<String, EvalError> {
        self.inner.read_line()
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        self.inner.current_dir()
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        match self.route(path) {
            Some((host, rest)) => host.read_file(&rest),
            None => self.inner.read_file(path),
        }
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        match self.route(path) {
            Some((host, rest)) => host.write_file(&rest, data),
            None => self.inner.write_file(path, data),
        }
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        match self.route(path) {
            Some((host, rest)) => host.file_exists(&rest),
            None => self.inner.file_exists(path),
        }
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        match self.route(path) {
            Some((host, rest)) => host.canonicalize_path(&rest),
            None => self.inner.canonicalize_path(path),
        }
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        match self.route(path) {
            Some((host, rest)) => host.is_directory(&rest),
            None => self.inner.is_directory(path),
        }
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        match self.route(path) {
            Some((host, rest)) => host.read_file_bytes(&rest),
            None => self.inner.read_file_bytes(path),
        }
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        match self.route(path) {
            Some((host, rest)) => host.write_file_bytes(&rest, data),
            None => self.inner.write_file_bytes(path, data),
        }
    }
}

/// Hooks in execution order: dependencies first, then the lowest
/// `(order, path)` among the satisfied. The graph was validated acyclic
/// at parse time; this selection is the deterministic schedule.
fn hook_schedule(hooks: &[zio_core::image::zioge::HookEntry]) -> Vec<usize> {
    let mut done: Vec<&str> = Vec::with_capacity(hooks.len());
    let mut pending: Vec<usize> = (0..hooks.len()).collect();
    let mut schedule = Vec::with_capacity(hooks.len());
    while !pending.is_empty() {
        let mut best: Option<usize> = None;
        for &index in &pending {
            let hook = &hooks[index];
            if !hook
                .depends
                .iter()
                .all(|dependency| done.contains(&dependency.as_str()))
            {
                continue;
            }
            best = Some(match best {
                None => index,
                Some(current) => {
                    let a = (&hooks[current].order, &hooks[current].path);
                    let b = (&hook.order, &hook.path);
                    if b < a { index } else { current }
                }
            });
        }
        let Some(next) = best else {
            // Unreachable for validated hooks (acyclic, dependencies
            // declared); refuse rather than loop forever if a future
            // regression ever slips one through.
            return Vec::new();
        };
        done.push(&hooks[next].path);
        pending.retain(|&index| index != next);
        schedule.push(next);
    }
    schedule
}

pub fn run_command(argv: &[String]) -> Result<(), EvalError> {
    let args = parse_lifecycle(argv, "run")?;
    let what = "image run";
    let bytes = std::fs::read(&args.image)
        .map_err(|error| EvalError::custom(format!("cannot read {}: {error}", args.image)))?;
    let mut product = open_product(bytes, what)?;
    let manifest = &product.manifest;
    let entries = manifest.external.clone().unwrap_or_default();
    let bindings = load_bindings(&args, &entries, what)?;

    // Pre-validation is the check's read-only path: resolve and verify
    // everything declared, but perform none of prepare's actions. A
    // missing required resource fails closed — run never creates,
    // downloads or migrates (contract-pinned).
    let (resolved, results) = resolve_all(&args, &entries, &bindings, what);
    let mut first_failure = None;
    for (id, kind, outcome) in &results {
        if let Outcome::Failed(text) = outcome {
            println!("failed {id} kind={kind} {text}");
            first_failure = first_failure
                .clone()
                .or_else(|| Some(format!("{id} ({kind}): {}", category_of(text))));
        }
    }
    if let Some(detail) = first_failure {
        cleanup_resolved(&resolved);
        return Err(EvalError::custom(format!(
            "image run failed: preconditions not ready (first failure: {detail}); \
             run does not prepare — use `zio image prepare` for the mutable phase"
        )));
    }

    // Grants are stated before any resource exists: the restore context
    // gets the granted host plus the resolved archive mounts, never the
    // source-tree one.
    let mut mounts: Vec<(String, Arc<dyn IoHost>)> = Vec::new();
    for record in &resolved {
        if let Resolved::Archive { prepared, .. } = record {
            mounts.push((
                prepared.mount_point().to_string(),
                prepared.mount.host.clone(),
            ));
        }
    }
    let grant_host = GrantIoHost {
        inner: zio_core::io::StdIoHost,
        roots: args.grant_dirs.clone(),
    };
    let io: Arc<dyn IoHost> = if mounts.is_empty() {
        Arc::new(grant_host)
    } else {
        Arc::new(MountedGrantHost {
            inner: grant_host,
            mounts,
        })
    };
    let ctx = zio_core::bootstrap::language_context_with_io(
        zio_core::bootstrap::ModuleRoots::empty(),
        io,
    )?;
    let limits = ImageLimits::default();

    let result = (|| -> Result<Value, EvalError> {
        let roots = restore::restore_image(&ctx, &product.graph, &limits)
            .map_err(|error| EvalError::custom(format!("image run: {error}")))?;
        let names: Vec<String> = (0..roots.len())
            .map(|index| {
                product
                    .graph
                    .root_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("root-{index}"))
            })
            .collect();
        for (name, value) in names.iter().zip(roots.iter()) {
            if ctx.env.get(name).is_some() || ctx.env.get_fn_owned(name).is_some() {
                return Err(EvalError::custom(format!(
                    "image run: root name {name:?} collides with an existing binding"
                )));
            }
            // ADR-087 D1: a callable root binds in the function namespace
            // so the app entry call `(entry)` resolves it there; value
            // roots keep the value slot the image stored them in. One
            // root, one slot.
            if matches!(
                value,
                Value::Function(_) | Value::NativeFunction(_) | Value::Macro(_)
            ) {
                ctx.env.set_fn(name.clone(), value.clone());
            } else {
                ctx.env.set(name.clone(), value.clone());
            }
        }
        // Env bindings inject under the contract's declared variable
        // name (ADR-046 决定 5 白名单注入): the whitelist is what the
        // launcher granted, and the value arrives as an ordinary binding.
        for record in &resolved {
            if let Resolved::Env { value, .. } = record {
                if ctx.env.get(&value.name).is_some() {
                    return Err(EvalError::custom(format!(
                        "image run: injected variable name {:?} collides with an existing binding",
                        value.name
                    )));
                }
                ctx.env.set(value.name.clone(), value.value.clone());
            }
        }

        // Recovery hooks (P4): container Zio source executed in
        // depends+order with a per-hook step budget. Failure is a
        // readiness failure — the entry never runs.
        let hooks = manifest.hooks.clone().unwrap_or_default();
        for index in hook_schedule(&hooks) {
            let hook = &hooks[index];
            let source_bytes = product.archive.read(&hook.path, what).map_err(|error| {
                EvalError::custom(format!(
                    "image run: hook {}: cannot read its container entry: {error}",
                    hook.path
                ))
            })?;
            let digest = zio_core::archive::sha256_hex(&source_bytes);
            if digest != hook.sha256 {
                return Err(EvalError::custom(format!(
                    "image run: hook {}: container entry digest mismatch (manifest {}, actual {digest})",
                    hook.path, hook.sha256
                )));
            }
            let source = String::from_utf8(source_bytes).map_err(|_| {
                EvalError::custom(format!(
                    "image run: hook {} is not valid UTF-8 Zio source",
                    hook.path
                ))
            })?;
            let ceiling = ctx.steps_spent().saturating_add(PHASE_STEP_BUDGET);
            ctx.set_step_ceiling(ceiling);
            if let Err(error) = zio_core::bootstrap::eval_source(&ctx, &hook.path, &source) {
                return Err(EvalError::custom(format!(
                    "image run: readiness failed: hook {} failed: {error}",
                    hook.path
                )));
            }
        }

        // Entry selection: an explicit --eval wins; an app kind runs its
        // declared entry (a call with no arguments, the same shape the
        // launcher's --entry NAME keeps); an env image without roots has
        // no entry and says so instead of pretending.
        let expression = match (&args.eval, manifest.kind, manifest.entry.as_ref()) {
            (Some(expr), _, _) => expr.clone(),
            (None, ImageKind::App, Some(entry)) => format!("({entry})"),
            (None, ImageKind::Env, _) if !names.is_empty() => {
                names.first().expect("non-empty").clone()
            }
            (None, ImageKind::Env, _) => {
                return Err(EvalError::custom(
                    "image run: this env image has no entry (no roots); \
                     provide --eval or a host interface",
                ));
            }
            (None, ImageKind::App, None) => {
                // parse_manifest rejects kind "app" without :entry; this
                // arm only keeps the match total for that invariant.
                return Err(EvalError::custom("image run: app image declares no entry"));
            }
        };
        let ceiling = ctx.steps_spent().saturating_add(PHASE_STEP_BUDGET);
        ctx.set_step_ceiling(ceiling);
        zio_core::bootstrap::eval_source(&ctx, &args.image, &expression)
    })();

    // Cleanup runs whatever the outcome: this run's staging directories
    // are ephemeral. The resolved records' Drop also removes them, so a
    // panic path does not leak either.
    cleanup_resolved(&resolved);
    let value = result?;
    println!("{value}");
    Ok(())
}
