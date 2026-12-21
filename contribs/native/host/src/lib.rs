//! Generic native mechanisms. Authority is supplied by the embedding process,
//! never inferred from source, manifests, serialized handles or application data.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use zio_core::bootstrap::base_env;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::{NativeFn, Value};

pub mod disk;
pub mod execution;
pub mod experiments;
pub mod providers;
pub mod runner;
pub mod storage;
pub mod teach;
pub mod tensor;
pub mod transport;
pub mod values;

// P2-b（ADR-046 外部挂载）：授权目录 → VFS 外部挂载的适配入口。
pub use disk::DiskConfig;
pub use disk::DiskQueue;
pub use storage::authority_file_host;
pub use storage::external_mounts;

#[derive(Clone, Debug, Default)]
pub struct HostPolicy {
    pub read_roots: Vec<PathBuf>,
    pub write_roots: Vec<PathBuf>,
    pub environment: BTreeSet<String>,
    pub argv: Vec<String>,
    pub network: bool,
    /// ADR-091 §3.2: the endpoint allowlist the launcher wrote for the
    /// native socket substrate. `network` opens the socket door; this
    /// says which doors. Default is deny-all, so the capability bit
    /// alone authorizes NO endpoint — a program can never widen this.
    pub net: crate::transport::NetPolicy,
    pub process: bool,
    /// P7-a 受限实验会话面（host/experiment-*，ADR-048 决定 5）。缺省
    /// false（fail-closed）：用户代码只在 runner 子进程求值，未授予即
    /// capability 拒绝；只有 launcher 显式授予（--app 接线）才可用。
    pub experiments: bool,
    pub tensor: bool,
    pub stdio: bool,
    /// Fixed installed backend authority; source configuration cannot replace it.
    pub trusted_tensor_backend: Option<PathBuf>,
    pub trusted_tensor_python: Option<PathBuf>,
    /// Executables the launcher named explicitly as sidecars (external
    /// agent CLIs, ACP agents). They run without the jail — an external
    /// agent needs its own runtime and home — but still under setpgid,
    /// rlimits and the frame contract. Only listed paths start.
    pub sidecars: Vec<PathBuf>,
}

impl HostPolicy {
    pub fn read_path(&self, path: impl AsRef<Path>) -> Result<PathBuf, EvalError> {
        let path = path.as_ref();
        let canonical = path.canonicalize().map_err(|error| {
            EvalError::custom(format!("artifact-unavailable: {}: {error}", path.display()))
        })?;
        if self
            .read_roots
            .iter()
            .chain(&self.write_roots)
            .any(|root| canonical.starts_with(root))
        {
            Ok(canonical)
        } else {
            Err(EvalError::custom(format!(
                "capability-denied: read {}",
                path.display()
            )))
        }
    }

    pub fn write_path(&self, path: impl AsRef<Path>) -> Result<PathBuf, EvalError> {
        let original = path.as_ref();
        let absolute = if original.is_absolute() {
            original.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|error| EvalError::custom(format!("backend-failed: cwd: {error}")))?
                .join(original)
        };
        let mut ancestor = absolute.as_path();
        let mut suffix = Vec::new();
        let canonical = loop {
            match ancestor.canonicalize() {
                Ok(path) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let name = ancestor.file_name().ok_or_else(|| {
                        EvalError::custom(format!(
                            "invalid-input: write path {}",
                            original.display()
                        ))
                    })?;
                    if ancestor
                        .components()
                        .next_back()
                        .is_some_and(|part| !matches!(part, Component::Normal(_)))
                    {
                        return Err(EvalError::custom(
                            "capability-denied: unresolved parent component",
                        ));
                    }
                    suffix.push(name.to_os_string());
                    ancestor = ancestor.parent().ok_or_else(|| {
                        EvalError::custom("invalid-input: write path has no parent")
                    })?;
                }
                Err(error) => {
                    return Err(EvalError::custom(format!(
                        "backend-failed: {}: {error}",
                        ancestor.display()
                    )));
                }
            }
        };
        let mut resolved = canonical;
        for name in suffix.into_iter().rev() {
            resolved.push(name);
        }
        if self
            .write_roots
            .iter()
            .any(|root| resolved.starts_with(root))
        {
            Ok(resolved)
        } else {
            Err(EvalError::custom(format!(
                "capability-denied: write {}",
                original.display()
            )))
        }
    }

    /// Capture canonical roots before handing policy to a source execution.
    pub fn canonicalized(mut self) -> Result<Self, EvalError> {
        // A granted root may be named through a symlink (/tmp is one into
        // /private/tmp on macOS). Requests may arrive in either spelling,
        // and both name the same directory, so the canonical form joins
        // the grant instead of replacing it: dropping the granted spelling
        // would refuse paths the launcher did authorize. The descriptor
        // walk at entry time — not this spelling bookkeeping — is what
        // stops a path from escaping a root.
        let mut canonical_read = Vec::new();
        for root in self.read_roots.iter() {
            canonical_read.push(root.canonicalize().map_err(|error| {
                EvalError::custom(format!(
                    "invalid-input: capability root {}: {error}",
                    root.display()
                ))
            })?);
        }
        let mut canonical_write = Vec::new();
        for root in self.write_roots.iter() {
            canonical_write.push(root.canonicalize().map_err(|error| {
                EvalError::custom(format!(
                    "invalid-input: capability root {}: {error}",
                    root.display()
                ))
            })?);
        }
        for root in self.read_roots.iter().chain(self.write_roots.iter()) {
            if !root.is_dir() {
                return Err(EvalError::custom(format!(
                    "invalid-input: capability root is not a directory: {}",
                    root.display()
                )));
            }
        }
        let add_read: Vec<PathBuf> = canonical_read
            .into_iter()
            .filter(|c| !self.read_roots.contains(c))
            .collect();
        self.read_roots.extend(add_read);
        let add_write: Vec<PathBuf> = canonical_write
            .into_iter()
            .filter(|c| !self.write_roots.contains(c))
            .collect();
        self.write_roots.extend(add_write);
        Ok(self)
    }
}

/// ADR-045/§11.4-1: an app-kind `.zioge` container rides its application
/// resources in the container itself; these natives read them back.
/// The reader is the opened container — every read re-verifies the
/// archive's per-entry digests (fail-closed on tamper), and the name
/// surface comes from the manifest's own contents list.
pub fn install_image_resources(
    ctx: &EvalContext,
    reader: zio_zioge::ZiogeProduct,
) -> Result<(), EvalError> {
    use std::sync::Mutex;
    let names: Vec<String> = reader
        .manifest
        .contents
        .iter()
        .map(|entry| entry.path.clone())
        .collect();
    let reader = Arc::new(Mutex::new(reader.archive));
    base_env(ctx).set_fn(
        "host/resource-names".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("host/resource-names", {
            let names = names.clone();
            move |args, _| {
                values::arity(&args, 0)?;
                Ok(Value::Vector(Arc::new(
                    names
                        .iter()
                        .map(|n| Value::String((n.clone()).into()))
                        .collect(),
                )))
            }
        }))),
    );
    base_env(ctx).set_fn(
        "host/resource-read".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("host/resource-read", {
            let reader = Arc::clone(&reader);
            move |args, _| {
                values::arity(&args, 1)?;
                let name = values::string(&args[0])?;
                let mut reader = reader
                    .lock()
                    .map_err(|_| EvalError::custom("resource reader poisoned"))?;
                let bytes = reader
                    .read(name, "host/resource-read")
                    .map_err(|error| EvalError::custom(format!("resource-read: {error}")))?;
                Ok(Value::String(
                    (String::from_utf8_lossy(&bytes).into_owned()).into(),
                ))
            }
        }))),
    );
    base_env(ctx).set_fn(
        "host/resource-bytes".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("host/resource-bytes", {
            let reader = Arc::clone(&reader);
            move |args, _| {
                values::arity(&args, 1)?;
                let name = values::string(&args[0])?;
                let mut reader = reader
                    .lock()
                    .map_err(|_| EvalError::custom("resource reader poisoned"))?;
                let bytes = reader
                    .read(name, "host/resource-bytes")
                    .map_err(|error| EvalError::custom(format!("resource-read: {error}")))?;
                Ok(storage::buffer(bytes))
            }
        }))),
    );
    Ok(())
}

pub fn install(ctx: &EvalContext, policy: HostPolicy) -> Result<(), EvalError> {
    let policy = policy.canonicalized()?;
    storage::install(ctx, &policy);
    transport::install(ctx, &policy);
    tensor::install(ctx, &policy);
    // The experiment natives arm only when the launcher granted the
    // experiments capability; absent the grant every binding refuses
    // (fail-closed) and no runner process is ever spawned.
    experiments::install(ctx, &policy);
    // The bounded runner grants nothing; it is the one primitive that
    // must be present even when every capability flag is false, because
    // its whole job is to run code with no capabilities at all.
    execution::install(ctx, &policy);
    // The teaching port arms only when the launcher granted its
    // environment name; absent that grant this is a no-op.
    teach::install(ctx, &policy);
    install_rs_aliases(ctx);
    Ok(())
}

/// The `rs/` family names what these surfaces already are: Rust packages
/// compiled into the engine and surfaced to Zio as natives. Each alias
/// rebinds the exact implementation of its `host/` name — same policy
/// checks, same capability enforcement, same diagnostics (errors report
/// the original symbol, keeping one vocabulary). Aliases install only
/// for natives that exist in this build, so a policy that omits a
/// module leaves its `rs/` name unbound instead of lying about it.
fn install_rs_aliases(ctx: &EvalContext) {
    for (alias, target) in [
        ("rs/http-request", "host/http-request"),
        ("rs/db-open", "host/db-open"),
        ("rs/db-query", "host/db-query"),
        ("rs/db-execute", "host/db-execute"),
        ("rs/db-transaction", "host/db-transaction"),
        ("rs/db-close", "host/db-close"),
        ("rs/read-bytes", "host/read-bytes"),
        ("rs/write-atomic", "host/write-atomic"),
        ("rs/mkdir", "host/mkdir"),
        ("rs/list-dir", "host/list-dir"),
        ("rs/remove", "host/remove"),
        ("rs/getenv", "host/getenv"),
        ("rs/tensor-start", "host/tensor-start"),
        ("rs/tensor-call", "host/tensor-call"),
        ("rs/tensor-close", "host/tensor-close"),
    ] {
        if let Some(native) = base_env(ctx).get_fn(target) {
            base_env(ctx).set_fn(alias.into(), native);
        }
    }
}
