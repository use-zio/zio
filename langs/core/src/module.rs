use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::span::SourceId;
use crate::value::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;
/// ADR-087 D5.3: the unique identity of a loaded module —
/// (package, major, sha256, module path). The module cache binds this
/// identity: two majors of one package load side by side, and one pack
/// identity loads once no matter how many aliases name it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModuleIdentity {
    /// Package name (`vendor/http`). A project-tree module anchors its
    /// identity on the canonical project root instead — the project has
    /// no locked digest of its own.
    pub package: String,
    /// The package's locked major version.
    pub major: u64,
    /// The locked pack content digest (`zio.lock` sha256). A
    /// project-tree module carries none and uses the empty string.
    pub sha256: String,
    /// Module path from the package root (`/`-joined, no extension):
    /// `vendor/http/client` — the zero-mapping ADR-087 spelling.
    pub path: String,
}

impl ModuleIdentity {
    /// The durable identity string the defsite lane key derives from
    /// (ADR-087 定义处卫生). A locked pack carries its lock tuple — the
    /// display path alone cannot distinguish a relock that rewrote the
    /// module's content, and a compiled artifact must never silently
    /// rebind its private references onto a DIFFERENT pack's lane. A
    /// project-tree module keeps the display path: it has no locked
    /// digest of its own (the project root already anchors its
    /// identity), so its keys stay stable across re-evaluations.
    pub fn durable_key(&self) -> String {
        let display = module_path_segments(&self.path).join(".");
        if self.sha256.is_empty() {
            display
        } else {
            format!("{display}@{}:{}", self.major, self.sha256)
        }
    }
}

/// A loaded or declared module.
///
/// Every module has:
/// - A fully-qualified name like `["math", "linear"]`
/// - Its own environment (scope) where its definitions live
/// - A list of exported symbols
/// - A reference to the source file it came from
#[derive(Debug, Clone)]
pub struct Module {
    /// Hierarchical module name, e.g. ["zio", "math"]
    pub name: Vec<String>,
    /// The module's own environment (child of parent env)
    pub env: Gc<Env>,
    /// Symbols explicitly exported
    pub exports: Vec<String>,
    /// Source file, if loaded from disk
    pub source: Option<SourceId>,
    /// The module's documentation (ADR-080): the file header block, or
    /// the `;;` block written immediately above the module form.
    pub doc: std::cell::RefCell<Option<crate::doc::Doc>>,
}

impl Module {
    /// Create a new empty module with the given name.
    pub fn new(name: Vec<String>, parent: &Gc<Env>) -> Self {
        Module {
            name,
            env: Gc::new(Env::new(Some(parent.clone()))),
            exports: Vec::new(),
            source: None,
            doc: std::cell::RefCell::new(None),
        }
    }

    /// Full module name as a display string: "zio.math.linear"
    pub fn display_name(&self) -> String {
        self.name.join(".")
    }

    pub fn validate_exports(&self) -> Result<(), EvalError> {
        for name in &self.exports {
            // B5 (ADR-044): defun members live in the function slot — an
            // owned export is a function-slot or value-slot binding of
            // this module env.
            if self.env.get_fn_owned(name).is_none() && self.env.get_owned(name).is_none() {
                return Err(EvalError::custom(format!(
                    "module {} export {name} is not an owned binding",
                    self.display_name()
                )));
            }
        }
        Ok(())
    }

    pub fn exported(&self, name: &str) -> Option<Value> {
        if self.exports.iter().any(|export| export == name) {
            self.env
                .get_fn_owned(name)
                .or_else(|| self.env.get_owned(name))
        } else {
            None
        }
    }
}

/// Registry of all loaded modules, keyed by fully-qualified name.
#[derive(Debug, Default)]
pub struct ModuleTable {
    pub modules: Vec<Module>,
    /// Stack of file paths being loaded (circular require detection).
    pub loading_stack: Vec<PathBuf>,
    /// Modules whose bodies are currently being evaluated (ADR-024 细则
    /// 循环政策): a `require` of a still-defining module — including a
    /// module requiring itself — is a typed error instead of a misleading
    /// loader-miss.
    pub defining: Vec<Vec<String>>,
    /// First-class symbol packages (WP-07 slice 2, ADR-024 细则 2),
    /// keyed by name; registering a same-name package replaces it.
    pub packages: Vec<Gc<crate::zos::package::Package>>,
    /// ADR-087 D5.3: module identity → registered name. The cache the
    /// package-aware loader consults before touching the filesystem:
    /// the same (package, major, sha256, path) is one loaded module
    /// whatever alias required it, and two majors of one package keep
    /// separate entries so their functions never cross.
    pub identities: HashMap<ModuleIdentity, Vec<String>>,
}

impl ModuleTable {
    pub fn new() -> Self {
        ModuleTable {
            modules: Vec::new(),
            identities: HashMap::new(),
            loading_stack: Vec::new(),
            defining: Vec::new(),
            packages: Vec::new(),
        }
    }

    /// Register a package by name, replacing any same-name entry.
    pub fn register_package(&mut self, pkg: Gc<crate::zos::package::Package>) {
        self.packages.retain(|p| p.name != pkg.name);
        self.packages.push(pkg);
    }

    /// Find a registered package by name.
    pub fn find_package(&self, name: &str) -> Option<Gc<crate::zos::package::Package>> {
        self.packages.iter().find(|p| p.name == name).cloned()
    }

    /// Bind a module identity to the name its module registers under.
    /// Called by the package-aware loader after a successful load.
    pub fn register_identity(&mut self, identity: ModuleIdentity, name: &[String]) {
        self.identities.insert(identity, name.to_vec());
    }

    /// The registered name for an identity, when one loaded.
    pub fn identity_name(&self, identity: &ModuleIdentity) -> Option<&Vec<String>> {
        self.identities.get(identity)
    }

    /// Mark a module body as being evaluated (module form entered).
    pub fn begin_defining(&mut self, name: &[String]) {
        self.defining.push(name.to_vec());
    }

    /// Mark the module body finished (registered or failed).
    pub fn end_defining(&mut self, name: &[String]) {
        self.defining.retain(|n| n != name);
    }

    /// Whether a module with this name is mid-definition.
    pub fn is_defining(&self, name: &[String]) -> bool {
        self.defining.iter().any(|n| n == name)
    }

    /// Register a module. The module env is stamped with its DURABLE
    /// identity (the display path) at registration: the defsite lane
    /// keys (ADR-087 定义处卫生) derive from it, so compiled `[:ds …]`
    /// references survive a wire reload — a fresh process mints fresh
    /// env ids but keeps module names.
    pub fn register(&mut self, module: Module) {
        self.register_with_identity(module, None);
    }

    /// Register a module whose package identity the loader resolved
    /// (ADR-087 D5.3). The defsite lane key then derives from the LOCK
    /// TUPLE (package path, major, sha256) — the module display path
    /// alone cannot substitute for the package digest: a relock that
    /// rewrote the defining module mints a different key, so artifacts
    /// compiled against the old pack fail a typed lane miss instead of
    /// silently rebinding their private references onto the reloaded
    /// module's lane. The SAME lock tuple reloads to the same key —
    /// relocation stays working where the content is identical. A
    /// project-tree identity carries no digest and keeps the display
    /// path.
    pub fn register_with_identity(&mut self, module: Module, identity: Option<&ModuleIdentity>) {
        self.remove(&module.name);
        let durable = identity
            .map(|identity| identity.durable_key())
            .unwrap_or_else(|| module.display_name());
        // A locked pack's lock tuple carries the content sha256 — only
        // that makes declaration identities derived from it portable
        // (ADR-089 §2.3). A project-tree display path or a plain name
        // stays process-local.
        let locked = identity.is_some_and(|identity| !identity.sha256.is_empty());
        module.env.set_durable_identity(&durable, locked);
        self.modules.push(module);
    }

    /// Find a module by name.
    pub fn find(&self, name: &[String]) -> Option<&Module> {
        self.modules.iter().find(|m| m.name == name)
    }

    /// Find a mutable module by name.
    pub fn find_mut(&mut self, name: &[String]) -> Option<&mut Module> {
        self.modules.iter_mut().find(|m| m.name == name)
    }

    /// Remove a module (for cleanup). Identity cache entries pointing
    /// at the removed name go with it: a stale mapping would hand the
    /// next identity lookup a name nothing registers anymore.
    pub fn remove(&mut self, name: &[String]) {
        self.modules.retain(|m| m.name != name);
        self.identities.retain(|_, n| n != name);
    }

    /// Check if a module is already loaded.
    pub fn is_loaded(&self, name: &[String]) -> bool {
        self.modules.iter().any(|m| m.name == name)
    }

    /// Push a path onto the loading stack. Returns error if already loading (circular).
    pub fn begin_loading(&mut self, path: &Path) -> Result<(), EvalError> {
        if self.loading_stack.iter().any(|p| p == path) {
            let chain: Vec<String> = self
                .loading_stack
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            return Err(EvalError::custom(format!(
                "circular require detected: {} → {}",
                chain.join(" → "),
                path.display()
            )));
        }
        self.loading_stack.push(path.to_path_buf());
        Ok(())
    }

    /// Pop a path from the loading stack after loading completes.
    pub fn end_loading(&mut self, path: &Path) {
        self.loading_stack.retain(|p| p != path);
    }
}
/// Resolve a module path like "zio/math" to a file path.
/// Looks in:
///   1. Current directory (./{path}.zio)
///   2. ZIO_PATH env var directories
pub fn resolve_module_path(path: &str) -> Result<PathBuf, EvalError> {
    let file_stem = path.replace('.', "/");
    let filename = format!("{}.zio", file_stem);

    // Check current directory first
    let cwd_path =
        std::env::current_dir().map_err(|e| EvalError::custom(format!("cannot get cwd: {e}")))?;
    let candidate = cwd_path.join(&filename);
    if candidate.exists() {
        return Ok(candidate);
    }

    // Check ZIO_PATH
    if let Ok(paths) = std::env::var("ZIO_PATH") {
        for dir in paths.split(':') {
            let candidate = PathBuf::from(dir).join(&filename);
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }

    Err(EvalError::custom(format!(
        "module not found: {path} (searched ./{filename})"
    )))
}

/// Read a file and return its content.
pub fn read_source_file(path: &PathBuf) -> Result<String, EvalError> {
    std::fs::read_to_string(path)
        .map_err(|e| EvalError::custom(format!("cannot read {}: {e}", path.display())))
}

/// Parse a module name from a keyword or symbol.
/// `:zio.math` or `zio.math` → ["zio", "math"]
pub fn parse_module_name(value: &Value) -> Result<Vec<String>, EvalError> {
    let s = match value {
        Value::Keyword(s) => *s,
        Value::Symbol(s) => *s,
        other => {
            return Err(EvalError::type_error(
                "module name (keyword or symbol)",
                other.value_type(),
            ));
        }
    };
    Ok(module_path_segments(&s))
}

/// R-MOD-13 v1 全/路径统一: normalize a module name into path segments.
/// Legacy dotted names split on `.`; v1 `/`-paths split on `/`. Both
/// spellings map to the same module identity — `pkg.util` and `pkg/util`
/// name the same module, and both resolve to the file `pkg/util.zio`.
pub fn module_path_segments(name: &str) -> Vec<String> {
    name.split(['.', '/'])
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// R-MOD-13. The last slash separates the member except in `m//`,
/// which denotes the division operator. `/` on its own is a bare name.
pub(crate) fn qualified_parts(symbol: &str) -> Option<(&str, &str)> {
    let (prefix, member) = match symbol.strip_suffix("//") {
        Some(prefix) => (prefix, "/"),
        None => symbol.rsplit_once('/')?,
    };
    (!prefix.is_empty() && !member.is_empty()).then_some((prefix, member))
}

/// The import scope of a declarative module or a script that required
/// with v1 specs (R-MOD-13): the prefix table that gates qualified
/// `a/b` access. Plain data, never language values.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModuleScope {
    /// Display path of the module that owns this scope, if any. A
    /// script-level scope (created by a top-level v1 `require`) is None.
    pub module: Option<String>,
    /// Prefix as written in code → module display path (`.`-joined).
    /// Both an explicit `:as` alias and the required module's own path
    /// are usable prefixes.
    pub prefixes: HashMap<String, String>,
    /// Module display paths required into this scope.
    pub required: HashSet<String>,
    /// Names declared `(shadow [...])` (R-MOD-13 遮蔽登记).
    pub shadow: Vec<String>,
    /// ADR-087 prelude 定制: `(prelude :none)` — the whole user-facing
    /// prelude tier is hidden from this scope (mechanism names stay).
    pub prelude_none: bool,
    /// ADR-087 prelude 定制: `(prelude :exclude [names])` — names hidden
    /// from the prelude tier. Validated against the published surface at
    /// install time; a mask is a filter, never a claim.
    pub prelude_hidden: Vec<String>,
}

impl ModuleScope {
    /// Check a prefix registration WITHOUT mutating the scope
    /// (R-MOD-13 冲突预检): a prefix that already maps to a DIFFERENT
    /// module is a typed conflict. The check is pure so a caller can
    /// validate every prefix of a spec before it installs any of them
    /// — a conflict found after the first prefix landed would leave
    /// that prefix registered.
    pub fn check_prefix(&self, prefix: &str, module: &str) -> Result<(), EvalError> {
        match self.prefixes.get(prefix) {
            Some(existing) if existing != module => Err(EvalError::custom(format!(
                "import conflict: prefix {prefix} already maps to {existing}; cannot require {module} under it"
            ))),
            _ => Ok(()),
        }
    }

    /// The module display path a prefix maps to, when the prefix is
    /// registered in this scope (R-MOD-13 限定访问): an unregistered
    /// prefix has no module, so qualified access through it is closed.
    pub fn allow(&self, prefix: &str) -> Option<&str> {
        self.prefixes.get(prefix).map(|path| path.as_str())
    }
    /// ADR-087 prelude 定制: does this scope hide `key` from the prelude
    /// tier? `:none` hides every user-facing prelude name; `:exclude`
    /// hides its validated list. Mechanism spellings are NEVER hidden:
    /// they are the trusted route compiled syntax and generated code
    /// resolve through, so a prelude mask cannot silently break core
    /// syntax (the dot sugar, the effect kernel's install hooks).
    pub fn prelude_hides(&self, key: &str) -> bool {
        if Self::is_mechanism_name(key) {
            return false;
        }
        self.prelude_none || self.prelude_hidden.iter().any(|name| name == key)
    }

    /// ADR-087 prelude 定制: the mechanism tier of the shared base env —
    /// compiler-private helpers and generated-code routes. A plain-name
    /// guard over ONE shared surface, not a per-caller filtered copy.
    /// The bare dot is the reader's spelling of the interop mechanism
    /// macro (`core--dot` rebound by the bootstrap, bootstrap.rs
    /// `bind_dot_mechanism_macro`): the same trusted route under its
    /// user-visible name, so a mask can never break the dot sugar.
    pub fn is_mechanism_name(name: &str) -> bool {
        name == "."
            || name.starts_with("core--")
            || name.starts_with("compiler/")
            || name.starts_with("zio--")
    }

    /// ADR-087: the published `zio/core` prelude surface, derived from
    /// the ONE base env the bootstrap assembles — every owned function-
    /// and value-slot binding whose spelling is not a mechanism route.
    /// This is the single source of the public prelude face: the
    /// `zio/core` module record reuses the shared base env itself (no
    /// per-caller copy, no second table of installed primitives), and
    /// the header `:exclude` validation checks the same predicate.
    pub(crate) fn prelude_export_names(base: &Gc<Env>) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for (name, _) in base.owned_bindings() {
            if !Self::is_mechanism_name(&name) {
                names.push(name);
            }
        }
        for (name, _) in base.owned_fn_bindings() {
            if !Self::is_mechanism_name(&name) {
                names.push(name);
            }
        }
        names.sort();
        names.dedup();
        names
    }

    /// Register a prefix → module mapping. A prefix already mapped to a
    /// DIFFERENT module is a typed conflict (R-MOD-13 导入冲突), and the
    /// failed call inserts nothing — `required` stays unpolluted.
    ///
    /// Returns `true` when the prefix is newly inserted and `false` when
    /// it already mapped to this module (an idempotent re-require) —
    /// the caller needs the difference to roll back only what it
    /// installed.
    pub fn require_prefix(&mut self, prefix: &str, module: &str) -> Result<bool, EvalError> {
        self.check_prefix(prefix, module)?;
        self.required.insert(module.to_string());
        if self.prefixes.contains_key(prefix) {
            return Ok(false);
        }
        self.prefixes.insert(prefix.to_string(), module.to_string());
        Ok(true)
    }

    /// Roll a prefix back (import-conflict rollback): the module stays
    /// required only while some surviving prefix still maps to it.
    pub fn drop_prefix(&mut self, prefix: &str) {
        if let Some(module) = self.prefixes.remove(prefix)
            && !self.prefixes.values().any(|m| m == &module)
        {
            self.required.remove(&module);
        }
    }
}
/// R-MOD-13 / ADR-087 §4.3 命名空间关键字: a keyword whose text keeps its
/// leading colon (`::foo`, `::json/ok` — the reader strips exactly one
/// colon, so the stored text of a source `::…` token still starts with
/// `:`) is a NAMESPACE keyword. Per the ADR's 读作 rule it reads as the
/// module-qualified keyword wherever the syntax becomes a datum or value
/// — evaluation positions, quoted data and composite constants alike —
/// so resolution happens at that seam, never in the reader (the raw
/// token and its span are preserved end to end) and never against a
/// dynamic caller's scope.
///
/// Expansion uses the VERIFIED alias mapping only: the nearest module
/// lexical scope's prefix table, whose targets the loader already
/// resolved to canonical module display paths (version identity where
/// explicitly written rides along verbatim). No implicit require, no
/// filesystem access. Display paths are `.`-joined; the canonical
/// keyword form is the slash path (`:app/http/server/ready`).
///
/// Typed rejections: no module scope (a script's `::foo`), an alias the
/// scope never required, and an empty member (`::`, `::alias/`).
pub(crate) fn expand_namespace_keyword(
    raw: &str,
    scope: Option<&ModuleScope>,
) -> Result<String, EvalError> {
    debug_assert!(raw.starts_with(':'), "namespace keyword keeps its colon");
    let body = &raw[1..];
    let (alias, member) = match body.split_once('/') {
        Some((alias, member)) => (Some(alias), member),
        None => (None, body),
    };
    if member.is_empty() {
        return Err(EvalError::invalid_form(format!(
            "namespace keyword :{raw} has an empty member"
        )));
    }
    match alias {
        None => {
            let module = scope.and_then(|scope| scope.module.as_ref()).ok_or_else(|| {
                EvalError::invalid_form(format!(
                    "namespace keyword :{raw} outside a module: ::member reads as :<module>/member and needs the defining module scope"
                ))
            })?;
            // The result is the keyword BODY (no leading colon): a
            // resolved keyword is an ordinary keyword that prints and
            // reads back as `:app/http/server/ready`.
            Ok(format!("{}/{}", display_path_slash(module), member))
        }
        Some(alias) => {
            if alias.is_empty() {
                return Err(EvalError::invalid_form(format!(
                    "namespace keyword :{raw} has an empty alias"
                )));
            }
            let target = scope.and_then(|scope| scope.prefixes.get(alias)).ok_or_else(|| {
                let mut registered: Vec<&str> = scope
                    .map(|scope| scope.prefixes.keys().map(String::as_str).collect())
                    .unwrap_or_default();
                registered.sort_unstable();
                EvalError::custom(format!(
                    "namespace keyword :{raw}: alias {alias} is not required in this scope (registered prefixes: {})",
                    if registered.is_empty() {
                        "none".to_string()
                    } else {
                        registered.join(", ")
                    }
                ))
            })?;
            Ok(format!("{}/{}", display_path_slash(target), member))
        }
    }
}

/// The canonical slash spelling of a module display path: display paths
/// are `.`-joined segments (segments never carry `.` or `/` themselves —
/// both spellings segment identically), so the slash path is the same
/// identity in the ADR-087 keyword notation.
pub(crate) fn display_path_slash(display: &str) -> String {
    display.replace('.', "/")
}

/// R-MOD-13 v1 路径形状: the package-relative spellings (`./util`,
/// `../common`) and the package-root anchor (`self/config`) need the
/// package-root identity the v1 lock graph carries. When a require runs
/// without a package-aware loader this check refuses them outright: a
/// relative path is never resolved against the CWD or a granted root,
/// and a package name is never guessed from the path text.
pub fn check_v1_require_path(path: &str) -> Result<(), EvalError> {
    match classify_v1_require_shape(path)? {
        V1RequireShape::SelfAnchor => Err(EvalError::invalid_form(format!(
            "require spec path {path} is package-root anchored; a package-root identity is required and is not available yet"
        ))),
        V1RequireShape::Relative => Err(EvalError::invalid_form(format!(
            "require spec path {path} is package-relative; a package-root identity is required and is not available yet"
        ))),
        V1RequireShape::Package => Ok(()),
    }
}

/// ADR-087 D4: the shape of one v1 require path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V1RequireShape {
    /// `./util`, `../common` — relative to the requiring module file's
    /// directory, never allowed to escape the package root.
    Relative,
    /// `self/config` — anchored at the current package root.
    SelfAnchor,
    /// `vendor/http/client@2` — a `/`-path, optional `@major` suffix on
    /// the last segment.
    Package,
}

/// Classify one v1 require path. Malformed shapes (empty segments,
/// stray dot segments in a package path) are typed errors.
pub fn classify_v1_require_shape(path: &str) -> Result<V1RequireShape, EvalError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(EvalError::invalid_form("require spec path is empty"));
    }
    if trimmed == "self" || trimmed.starts_with("self/") {
        return Ok(V1RequireShape::SelfAnchor);
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.contains("/./")
        || trimmed.contains("/../")
        || trimmed.ends_with("/.")
        || trimmed.ends_with("/..")
    {
        return Ok(V1RequireShape::Relative);
    }
    if trimmed
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(EvalError::invalid_form(format!(
            "require spec path {path} has an empty or dot segment"
        )));
    }
    Ok(V1RequireShape::Package)
}

/// Split an optional `@major` suffix off the last segment:
/// `vendor/http/client@2` → (`vendor/http/client`, `Some(2)`). A
/// non-numeric `@` is not a version suffix and stays in the name.
pub fn split_require_major(path: &str) -> Result<(String, Option<u64>), EvalError> {
    let (head, last) = match path.rsplit_once('/') {
        Some((head, last)) => (Some(head), last),
        None => (None, path),
    };
    let Some((name, suffix)) = last.rsplit_once('@') else {
        return Ok((path.to_string(), None));
    };
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok((path.to_string(), None));
    }
    let major: u64 = suffix.parse().map_err(|_| {
        EvalError::invalid_form(format!(
            "require path {path}: major version {suffix} does not fit"
        ))
    })?;
    if name.is_empty() {
        return Err(EvalError::invalid_form(format!(
            "require path {path} ends with an empty segment before the @major suffix"
        )));
    }
    let base = match head {
        Some(head) => format!("{head}/{name}"),
        None => name.to_string(),
    };
    Ok((base, Some(major)))
}

/// One foreign dependency the lock pins (ADR-087 D6): a vendored
/// non-Zio artifact leaf of the resolution graph. Plain data the host's
/// foreign runtime consults — the lock is the only authority for the
/// identity, and the host decides what it can execute.
#[derive(Clone, Debug)]
pub struct ForeignPin {
    /// The ecosystem tag (`js`).
    pub ecosystem: String,
    /// The upstream package name, scope included (`@scope/kit`).
    pub package: String,
    /// The locked version.
    pub version: String,
    /// The locked sha256 of the vendored artifact.
    pub integrity: String,
}

/// One locked pack node of the resolution graph (ADR-087 D5): the
/// identity triple plus the dependency edges the lock pinned. A
/// require resolves only along these edges — the flat granted roots
/// stay the filesystem authority and never decide which pack a name
/// means.
#[derive(Clone, Debug)]
pub struct PackageNode {
    /// Lock key: `package@major`.
    pub key: String,
    pub package: String,
    pub major: u64,
    pub sha256: String,
    /// Canonical pack cache root (`packs/<package>/<version>`).
    pub root: PathBuf,
    /// Local alias → child lock key, exactly as the lock pinned them.
    pub deps: std::collections::BTreeMap<String, String>,
}

/// The package resolution graph the CLI builds from `zio.lock`
/// (ADR-087 D4/D5). Plain data the loader consults; it never touches
/// the filesystem on its own — canonicalization goes through the
/// granted root's IoHost.
#[derive(Clone, Debug, Default)]
pub struct PackageGraph {
    /// Lock key → pack node.
    pub packs: std::collections::BTreeMap<String, PackageNode>,
    /// The project's own manifest edges: local alias → lock key.
    pub roots: std::collections::BTreeMap<String, String>,
    /// Foreign leaves the lock pins (`:foreign` section, ADR-087 D6).
    /// Never a Zio pack and never resolved through the module roots.
    pub foreign: Vec<ForeignPin>,
    /// Canonical project root when the run starts in a project
    /// (manifest or lockfile present). Anchors `self/…` for script and
    /// REPL code that has no module file of its own.
    pub project_root: Option<PathBuf>,
}

/// The requiring scope's package: a locked pack, or the project tree.
#[derive(Clone, Debug)]
enum PackageOwner {
    Pack(String),
    Project,
}

impl PackageOwner {
    fn root(&self, graph: &PackageGraph) -> PathBuf {
        match self {
            PackageOwner::Pack(key) => graph.packs[key].root.clone(),
            PackageOwner::Project => graph.project_root.clone().unwrap_or_default(),
        }
    }

    /// The identity and registered display name for a module path
    /// inside this package. Pack modules register with the major
    /// suffixed on the last segment (`vendor/http/client@2`) so two
    /// majors of one package live side by side in one table.
    fn resolved(&self, graph: &PackageGraph, file: PathBuf, module_path: String) -> ResolvedModule {
        match self {
            PackageOwner::Pack(key) => {
                let pack = &graph.packs[key];
                let mut display = module_path_segments(&module_path);
                if let Some(last) = display.last_mut() {
                    *last = format!("{last}@{}", pack.major);
                }
                ResolvedModule {
                    file,
                    identity: ModuleIdentity {
                        package: pack.package.clone(),
                        major: pack.major,
                        sha256: pack.sha256.clone(),
                        path: module_path,
                    },
                    display,
                }
            }
            PackageOwner::Project => {
                let root = graph.project_root.clone().unwrap_or_default();
                ResolvedModule {
                    file,
                    identity: ModuleIdentity {
                        package: root.to_string_lossy().to_string(),
                        major: 0,
                        sha256: String::new(),
                        path: module_path.clone(),
                    },
                    display: module_path_segments(&module_path),
                }
            }
        }
    }
}

/// A require path resolved through the package graph.
#[derive(Clone, Debug)]
pub struct ResolvedModule {
    /// Canonical `.zio` file to load.
    pub file: PathBuf,
    /// The identity the loaded module caches under (ADR-087 D5.3).
    pub identity: ModuleIdentity,
    /// The registered name segments: the module path, with the pack
    /// major suffixed on the last segment for pack modules.
    pub display: Vec<String>,
}

/// The outcome of resolving one v1 require path against the graph.
#[derive(Clone, Debug)]
pub enum Resolution {
    /// The graph decided: load this file under this identity.
    Graph(ResolvedModule),
    /// No package shape applies — the plain name resolves through the
    /// legacy granted-roots loader (bare scripts, project-local trees,
    /// single-segment roots like `std/str`).
    Plain(Vec<String>),
}

impl PackageGraph {
    /// The deepest pack root (or the project root) containing `dir`,
    /// when `dir` sits inside a granted package root. `dir` is
    /// canonicalized through the IoHost first, so a symlinked source
    /// directory resolves to the tree it really lives in.
    fn owner_of(
        &self,
        dir: &Path,
        io: &dyn crate::io::IoHost,
    ) -> Result<Option<PackageOwner>, EvalError> {
        let Ok(real) = io.canonicalize_path(&dir.to_string_lossy()) else {
            return Ok(None);
        };
        let real = PathBuf::from(real);
        let mut best: Option<(&PackageNode, usize)> = None;
        for pack in self.packs.values() {
            if real.starts_with(&pack.root) {
                let depth = pack.root.components().count();
                if best
                    .map(|(_, best_depth)| depth > best_depth)
                    .unwrap_or(true)
                {
                    best = Some((pack, depth));
                }
            }
        }
        if let Some((pack, _)) = best {
            return Ok(Some(PackageOwner::Pack(pack.key.clone())));
        }
        if let Some(root) = &self.project_root
            && real.starts_with(root)
        {
            return Ok(Some(PackageOwner::Project));
        }
        Ok(None)
    }

    /// Canonicalize `stem` + `.zio` inside `root` and refuse anything
    /// that escapes the package root, symlink or not. Returns the
    /// canonical file and its module path from the root.
    fn contained_file(
        root: &Path,
        stem: &Path,
        io: &dyn crate::io::IoHost,
        path: &str,
    ) -> Result<(PathBuf, String), EvalError> {
        let mut candidate = stem.as_os_str().to_os_string();
        candidate.push(".zio");
        let candidate = PathBuf::from(candidate);
        if !io.file_exists(&candidate.to_string_lossy())? {
            return Err(EvalError::custom(format!(
                "module not found: {path} (looked for {} inside the package root {})",
                candidate.display(),
                root.display()
            )));
        }
        let real_root = PathBuf::from(io.canonicalize_path(&root.to_string_lossy())?);
        let real_file = PathBuf::from(io.canonicalize_path(&candidate.to_string_lossy())?);
        if !real_file.starts_with(&real_root) {
            return Err(EvalError::custom(format!(
                "require path {path} resolves outside the package root {}",
                root.display()
            )));
        }
        let relative = real_file
            .strip_prefix(&real_root)
            .expect("checked above")
            .to_path_buf();
        let mut module_path = relative;
        module_path.set_extension(""); // strip ".zio"
        Ok((
            real_file,
            module_path
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
        ))
    }

    /// Lexically resolve a package-relative require against the
    /// requiring file's directory. `..` pops a directory; anything that
    /// ends up outside the package root is refused by
    /// [`Self::contained_file`] after canonicalization.
    fn normalize_relative(base: &Path, relative: &str) -> PathBuf {
        let mut out = base.to_path_buf();
        for part in relative.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    out.pop();
                }
                other => out.push(other),
            }
        }
        out
    }

    /// Resolve one v1 require path (ADR-087 D4). `source_dir` is the
    /// directory of the source whose body is requiring;
    /// `file_backed` marks a context evaluating a module file the
    /// loader loaded from disk — package-relative requires are a
    /// module-file capability, inline forms and scripts never get one.
    pub fn resolve(
        &self,
        path: &str,
        source_dir: Option<&Path>,
        file_backed: bool,
        io: &dyn crate::io::IoHost,
    ) -> Result<Resolution, EvalError> {
        match classify_v1_require_shape(path)? {
            V1RequireShape::Relative => self
                .resolve_relative(path, source_dir, file_backed, io)
                .map(Resolution::Graph),
            V1RequireShape::SelfAnchor => self
                .resolve_self_anchor(path, source_dir, io)
                .map(Resolution::Graph),
            V1RequireShape::Package => self.resolve_package(path, source_dir, io),
        }
    }

    fn resolve_relative(
        &self,
        path: &str,
        source_dir: Option<&Path>,
        file_backed: bool,
        io: &dyn crate::io::IoHost,
    ) -> Result<ResolvedModule, EvalError> {
        if !file_backed {
            return Err(EvalError::invalid_form(format!(
                "require path {path} is package-relative; only a module file loaded from disk resolves relative paths — use `self/…` or a package path"
            )));
        }
        let Some(dir) = source_dir else {
            return Err(EvalError::invalid_form(format!(
                "require path {path} is package-relative; the requiring source has no directory to resolve against"
            )));
        };
        let owner = self.owner_of(dir, io)?.ok_or_else(|| {
            EvalError::custom(format!(
                "require path {path} is package-relative but {} is not inside a granted package root; a bare script does not guess a package root",
                dir.display()
            ))
        })?;
        let root = owner.root(self);
        let stem = Self::normalize_relative(dir, path);
        let (file, module_path) = Self::contained_file(&root, &stem, io, path)?;
        Ok(owner.resolved(self, file, module_path))
    }

    fn resolve_self_anchor(
        &self,
        path: &str,
        source_dir: Option<&Path>,
        io: &dyn crate::io::IoHost,
    ) -> Result<ResolvedModule, EvalError> {
        let rest = path.strip_prefix("self/").unwrap_or("");
        if rest.is_empty() {
            return Err(EvalError::invalid_form(format!(
                "require path {path} needs a module name after `self/`"
            )));
        }
        let owner = match source_dir {
            Some(dir) => self.owner_of(dir, io)?.ok_or_else(|| {
                EvalError::custom(format!(
                    "require path {path} is package-root anchored but {} is not inside a granted package root; a bare script does not guess a package root",
                    dir.display()
                ))
            })?,
            // No module file of its own (REPL input): the project root
            // is the current package root when the run granted one.
            None => match &self.project_root {
                Some(_) => PackageOwner::Project,
                None => {
                    return Err(EvalError::custom(format!(
                        "require path {path} is package-root anchored; this run granted no package root and a bare script does not guess one"
                    )));
                }
            },
        };
        let root = owner.root(self);
        let stem = root.join(rest);
        let (file, module_path) = Self::contained_file(&root, &stem, io, path)?;
        Ok(owner.resolved(self, file, module_path))
    }

    fn resolve_package(
        &self,
        path: &str,
        source_dir: Option<&Path>,
        io: &dyn crate::io::IoHost,
    ) -> Result<Resolution, EvalError> {
        let (base, major) = split_require_major(path)?;
        let segments = module_path_segments(&base);
        if segments.is_empty() {
            return Err(EvalError::invalid_form(format!(
                "require spec needs a module name: [{path}]"
            )));
        }
        // 模块名与资源路径走同一规范（ADR-046 路径规范）：NFC。
        if base.chars().nfc().ne(base.chars()) {
            return Err(EvalError::invalid_form(format!(
                "require path {path:?} is not NFC-normalized"
            )));
        }
        let owner = match source_dir {
            Some(dir) => self.owner_of(dir, io)?,
            None => None,
        };
        // Only the requiring scope's declared edges authorize a pack —
        // a pack's own deps for its modules, the project manifest's
        // roots for project code. Flat granted roots never decide this.
        // Each candidate carries the matched local alias (if matched by
        // alias rather than canonical package id) so `<alias>/<mod>` can
        // resolve cleanly to `<pack.root>/src/<mod>.zio`.
        let mut candidates: Vec<(&PackageNode, Option<String>)> = Vec::new();
        let matches_prefix = |target: &str| {
            !target.is_empty() && (base == target || base.starts_with(&format!("{target}/")))
        };
        if let Some(PackageOwner::Pack(key)) = &owner {
            let pack = &self.packs[key];
            // The requiring pack's own modules need no edge.
            if matches_prefix(&pack.package) {
                candidates.push((pack, None));
            } else if let Some(short) = pack.package.rsplit('/').next()
                && matches_prefix(short)
            {
                candidates.push((pack, Some(short.to_string())));
            }
            for (alias, child_key) in &pack.deps {
                if let Some(child) = self.packs.get(child_key)
                    && !candidates
                        .iter()
                        .any(|(existing, _)| existing.key == child.key)
                {
                    if matches_prefix(&child.package) {
                        candidates.push((child, None));
                    } else if matches_prefix(alias) {
                        candidates.push((child, Some(alias.clone())));
                    }
                }
            }
        } else {
            for (alias, key) in &self.roots {
                if let Some(pack) = self.packs.get(key)
                    && !candidates
                        .iter()
                        .any(|(existing, _)| existing.key == pack.key)
                {
                    if matches_prefix(&pack.package) {
                        candidates.push((pack, None));
                    } else if matches_prefix(alias) {
                        candidates.push((pack, Some(alias.clone())));
                    }
                }
            }
        }
        if let Some(major) = major {
            candidates.retain(|(pack, _)| pack.major == major);
        }
        match candidates.len() {
            0 => {
                let locked: Vec<&PackageNode> = self
                    .packs
                    .values()
                    .filter(|pack| matches_prefix(&pack.package))
                    .collect();
                if let Some(first) = locked.first() {
                    if let Some(major) = major {
                        return Err(EvalError::custom(format!(
                            "require {path}: no declared dependency provides {base}@{major} for this scope — the declared edges pin {}",
                            first.package
                        )));
                    }
                    return Err(EvalError::custom(format!(
                        "require {path}: package {} is not a declared dependency of this scope; granted roots are not authorization — add it to the manifest and pack edges",
                        first.package
                    )));
                }
                if major.is_some() {
                    return Err(EvalError::custom(format!(
                        "require {path}: an @major suffix names a locked pack and no locked package matches {base}"
                    )));
                }
                Ok(Resolution::Plain(segments))
            }
            1 => {
                let (pack, matched_alias) = &candidates[0];
                let direct_stem = pack.root.join(&base);
                let direct_file = {
                    let mut s = direct_stem.as_os_str().to_os_string();
                    s.push(".zio");
                    PathBuf::from(s)
                };
                let (file, module_path) = if io.file_exists(&direct_file.to_string_lossy())? {
                    Self::contained_file(&pack.root, &direct_stem, io, path)?
                } else if let Some(alias) = matched_alias {
                    let src_stem = if let Some(rest) = base.strip_prefix(&format!("{alias}/")) {
                        pack.root.join("src").join(rest)
                    } else {
                        let by_alias = pack.root.join("src").join(alias);
                        let by_alias_file = {
                            let mut s = by_alias.as_os_str().to_os_string();
                            s.push(".zio");
                            PathBuf::from(s)
                        };
                        if io.file_exists(&by_alias_file.to_string_lossy())? {
                            by_alias
                        } else {
                            pack.root.join("src").join("mod")
                        }
                    };
                    let (file, _) = Self::contained_file(&pack.root, &src_stem, io, path)?;
                    (file, base.clone())
                } else {
                    Self::contained_file(&pack.root, &direct_stem, io, path)?
                };
                Ok(Resolution::Graph(
                    PackageOwner::Pack(pack.key.clone()).resolved(self, file, module_path),
                ))
            }
            _ => {
                let majors: Vec<String> = candidates
                    .iter()
                    .map(|(pack, _)| pack.major.to_string())
                    .collect();
                Err(EvalError::custom(format!(
                    "require {path}: package {} is locked at majors {}; write the major explicitly, e.g. {base}@{}",
                    candidates[0].0.package,
                    majors.join(", "),
                    candidates[0].0.major
                )))
            }
        }
    }
}

/// One v1 `require` spec: `[path :as alias :refer [names]|:all
/// :exclude [names] :rename {old new}]` (R-MOD-13).
#[derive(Debug, Clone, PartialEq)]
pub struct RequireSpec {
    /// Module path as written (`pkg/util` or `pkg.util`).
    pub path: String,
    pub alias: Option<String>,
    pub refer: Option<ReferSpec>,
    pub exclude: Vec<String>,
    pub rename: Vec<(String, String)>,
    /// ADR-087 §3: the shape-generated spec is a FALLBACK supply — a
    /// name another spec already landed (explicit `:refer`, a `:refer
    /// :all` selection) or a definition already occupies is skipped at
    /// install instead of raising an import conflict, so the Shape
    /// supplies only what nothing else claimed. Set only by
    /// `finish_shape`; a header-written spec is never a fallback.
    pub fallback: bool,
    /// ADR-087 D4.3: the foreign identity of a `#js"…"`-headed spec —
    /// the same query the body form issues, carried on the spec so the
    /// declarative header and the body form share one parser and one
    /// install transaction. `None` for an ordinary module path.
    pub foreign: Option<ForeignRef>,
}

/// The foreign identity one foreign require spec carries: the lock
/// answers for `(ecosystem, package)`; `specifier` is the source
/// spelling the refusals name.
#[derive(Debug, Clone, PartialEq)]
pub struct ForeignRef {
    pub ecosystem: String,
    pub package: String,
    pub specifier: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReferSpec {
    All,
    Names(Vec<String>),
}
impl RequireSpec {
    /// Both the compiler and the installer read the source slot and bind the target.
    pub fn landing_names<'a>(
        &'a self,
        exports: &'a [String],
    ) -> impl Iterator<Item = (&'a str, &'a str)> {
        let names: &[String] = match &self.refer {
            None => &[],
            Some(ReferSpec::Names(names)) => names,
            Some(ReferSpec::All) => exports,
        };
        names
            .iter()
            .filter(|name| !self.exclude.contains(name))
            .map(|source| {
                let target = self
                    .rename
                    .iter()
                    .find(|(from, _)| from == source)
                    .map_or(source, |(_, to)| to);
                (source.as_str(), target.as_str())
            })
    }
}
/// One v1 `reexport` entry: `[path]` (all exports) or
/// `[path [names...]]` (named exports).
#[derive(Debug, Clone, PartialEq)]
pub struct ReexportSpec {
    pub path: String,
    pub names: Vec<String>,
}

/// The parsed declarative module header (R-MOD-13 v1): the literal
/// clauses that lead a `/`-path module form.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModuleHeader {
    pub edition: Option<i64>,
    pub shape: Option<String>,
    pub typecheck: Option<String>,
    pub safety: Option<String>,
    pub requires: Vec<RequireSpec>,
    pub shadow: Vec<String>,
    /// ADR-087 prelude 定制: the `(prelude :none | :exclude […])` clause.
    pub prelude_none: bool,
    pub prelude_exclude: Vec<String>,
    pub exports: Vec<String>,
    pub reexports: Vec<ReexportSpec>,
}

impl ModuleHeader {
    pub fn is_empty(&self) -> bool {
        self.edition.is_none()
            && self.shape.is_none()
            && self.typecheck.is_none()
            && self.safety.is_none()
            && self.requires.is_empty()
            && self.shadow.is_empty()
            && !self.prelude_none
            && self.prelude_exclude.is_empty()
            && self.exports.is_empty()
            && self.reexports.is_empty()
    }

    fn merge(&mut self, fragment: ModuleHeader) {
        if fragment.edition.is_some() {
            self.edition = fragment.edition;
        }
        if fragment.shape.is_some() {
            self.shape = fragment.shape;
        }
        if fragment.typecheck.is_some() {
            self.typecheck = fragment.typecheck;
        }
        if fragment.safety.is_some() {
            self.safety = fragment.safety;
        }
        self.requires.extend(fragment.requires);
        self.shadow.extend(fragment.shadow);
        // A prelude clause is a singleton: the whole customization is one
        // clause, so a second one never silently extends the first.
        self.prelude_none = self.prelude_none || fragment.prelude_none;
        self.prelude_exclude.extend(fragment.prelude_exclude);
        self.exports.extend(fragment.exports);
        self.reexports.extend(fragment.reexports);
    }

    /// R-MOD-13 字面合同: a singleton clause (`edition`/`shape`/
    /// `typecheck`/`safety`) may appear at most once — a second one is a
    /// parse error, never a silent overwrite.
    fn merge_checked(&mut self, fragment: ModuleHeader) -> Result<(), EvalError> {
        let duplicates = [
            (
                "edition",
                fragment.edition.is_some() && self.edition.is_some(),
            ),
            ("shape", fragment.shape.is_some() && self.shape.is_some()),
            (
                "typecheck",
                fragment.typecheck.is_some() && self.typecheck.is_some(),
            ),
            ("safety", fragment.safety.is_some() && self.safety.is_some()),
            (
                "prelude",
                (fragment.prelude_none || !fragment.prelude_exclude.is_empty())
                    && (self.prelude_none || !self.prelude_exclude.is_empty()),
            ),
        ];
        for (kind, duplicate) in duplicates {
            if duplicate {
                return Err(EvalError::invalid_form(format!(
                    "duplicate module header clause ({kind})"
                )));
            }
        }
        self.merge(fragment);
        Ok(())
    }

    /// ADR-087 §3: translate the literal `(shape cl)` clause into a
    /// trailing require of the Shape surface, so the shape macros ride
    /// the SAME `install_require_spec` path and the same require scope
    /// table. Explicit `:refer`/`:rename`/reexport names are excluded
    /// from the shape import, so explicit imports keep priority;
    /// `:exclude` is NOT a claim — an excluded name does not come from
    /// that module, so the Shape surface supplies it (Main 裁定).
    ///
    /// `clj`/`scheme` are the registered open item (ADR-087) — a named
    /// error, not a silent fallthrough.
    pub fn finish_shape(&mut self) -> Result<(), EvalError> {
        let Some(shape) = self.shape.clone() else {
            return Ok(());
        };
        let shape_path = match shape.as_str() {
            "cl" => "std/shape/cl",
            "scheme" => "std/shape/scheme",
            _ => {
                return Err(EvalError::custom(format!(
                    "module header (shape {shape}) is not enabled; only cl and scheme are supported"
                )));
            }
        };
        let mut exclude: Vec<String> = Vec::new();
        for spec in &self.requires {
            if let Some(crate::module::ReferSpec::Names(names)) = &spec.refer {
                exclude.extend(names.iter().cloned());
            }
            exclude.extend(spec.rename.iter().map(|(_, to)| to.clone()));
        }
        for reexport in &self.reexports {
            exclude.extend(reexport.names.iter().cloned());
        }
        self.requires.push(RequireSpec {
            path: shape_path.into(),
            alias: None,
            refer: Some(crate::module::ReferSpec::All),
            exclude,
            rename: Vec::new(),
            fallback: true,
            foreign: None,
        });
        Ok(())
    }
}

fn clause_name(clause: &Sexp) -> Option<&str> {
    match clause {
        Sexp::List(items, _) | Sexp::Vector(items, _) => match items.front() {
            Some(Sexp::Symbol(name, _)) => Some(name.as_str()),
            _ => None,
        },
        _ => None,
    }
}
fn symbol_list(value: &Sexp, what: &str) -> Result<Vec<String>, EvalError> {
    let items = match value {
        Sexp::List(items, _) | Sexp::Vector(items, _) => items,
        other => {
            return Err(EvalError::invalid_form(format!(
                "module header {what} must be a list or vector of symbols, got {}",
                other.kind()
            )));
        }
    };
    let mut names = Vec::with_capacity(items.len());
    for item in items.iter() {
        match item {
            Sexp::Symbol(s, _) | Sexp::Keyword(s, _) => names.push(s.clone()),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "module header {what} entries must be symbols or keywords, got {}",
                    other.kind()
                )));
            }
        }
    }
    Ok(names)
}

fn keyword_option(value: &Sexp, allowed: &[&str], what: &str) -> Result<String, EvalError> {
    match value {
        Sexp::Keyword(k, _) | Sexp::Symbol(k, _) => {
            let k = k.trim_start_matches(':');
            if allowed.contains(&k) {
                Ok(k.to_string())
            } else {
                Err(EvalError::invalid_form(format!(
                    "module header {what} must be one of {}, got :{k}",
                    allowed
                        .iter()
                        .map(|a| format!(":{a}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            }
        }
        other => Err(EvalError::invalid_form(format!(
            "module header {what} must be a keyword, got {}",
            other.kind()
        ))),
    }
}

/// Parse one v1 `require` spec: `[path :as alias :refer [names]|:all
/// :exclude [names] :rename {old new}]`, or the ADR-087 D4.3 foreign
/// shape `[#js"package" :as alias]`: the same `RequireSpec` either way,
/// so the declarative header and the body form share one parser and
/// one install transaction. A foreign spec carries its identity in
/// `foreign` — the armed foreign loader owns resolution — and accepts
/// `:as` only.
pub fn parse_require_spec(spec: &Sexp) -> Result<RequireSpec, EvalError> {
    let items = match spec {
        Sexp::List(items, _) | Sexp::Vector(items, _) => items,
        other => {
            return Err(EvalError::invalid_form(format!(
                "require spec must be a list or vector, got {}",
                other.kind()
            )));
        }
    };
    if let Some((ecosystem, package)) = items.front().and_then(foreign_spec_parts) {
        return parse_foreign_require_spec(&items, ecosystem, package);
    }
    let path = match items.front() {
        Some(Sexp::Symbol(s, _)) | Some(Sexp::Keyword(s, _)) => s.clone(),
        other => {
            let got = other.map(Sexp::kind).unwrap_or("empty spec");
            return Err(EvalError::invalid_form(format!(
                "require spec needs a module name, got {got}"
            )));
        }
    };
    let mut out = RequireSpec {
        path,
        alias: None,
        refer: None,
        exclude: Vec::new(),
        rename: Vec::new(),
        fallback: false,
        foreign: None,
    };
    let mut i = 1;
    while i < items.len() {
        let key = match &items[i] {
            Sexp::Keyword(k, _) | Sexp::Symbol(k, _) => k.trim_start_matches(':').to_string(),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "require spec: unexpected {}, expected :as, :refer, :exclude or :rename",
                    other.kind()
                )));
            }
        };
        i += 1;
        let Some(value) = items.get(i) else {
            return Err(EvalError::invalid_form(format!(
                "require spec :{key} needs a value"
            )));
        };
        match key.as_str() {
            "as" => {
                out.alias = Some(match value {
                    Sexp::Symbol(s, _) => s.clone(),
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "require spec :as expects a symbol, got {}",
                            other.kind()
                        )));
                    }
                });
            }
            "refer" => {
                out.refer = Some(match value {
                    Sexp::Keyword(k, _) | Sexp::Symbol(k, _)
                        if k.trim_start_matches(':') == "all" =>
                    {
                        ReferSpec::All
                    }
                    list => ReferSpec::Names(symbol_list(list, "require :refer")?),
                });
            }
            "exclude" => out.exclude = symbol_list(value, "require :exclude")?,
            "rename" => {
                let pairs = match value {
                    Sexp::Map(pairs, _) => pairs,
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "require spec :rename expects a map, got {}",
                            other.kind()
                        )));
                    }
                };
                for (from, to) in pairs {
                    let (Sexp::Symbol(from, _) | Sexp::Keyword(from, _)) = from else {
                        return Err(EvalError::invalid_form(
                            "require spec :rename keys must be symbols",
                        ));
                    };
                    let (Sexp::Symbol(to, _) | Sexp::Keyword(to, _)) = to else {
                        return Err(EvalError::invalid_form(
                            "require spec :rename values must be symbols",
                        ));
                    };
                    out.rename.push((from.clone(), to.clone()));
                }
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "require spec: unknown option :{other}"
                )));
            }
        }
        i += 1;
    }
    Ok(out)
}

/// ADR-098 决定 2: the shape of one require spec path. The keyword
/// head and the dotted module name are retired spellings; a
/// package-relative path (`./util`, `../common`) is a legal spec the
/// package graph authorizes or refuses in the requiring source's own
/// tree. One rule, shared by the runtime require and the build's
/// dependency scan, so a build never accepts an edge the runtime
/// refuses.
pub fn check_require_path_shape(path: &str) -> Result<(), EvalError> {
    if path.contains(':') {
        return Err(EvalError::invalid_form(format!(
            "require path {path:?} is not a /-path; the keyword and dotted spellings are retired (ADR-098)"
        )));
    }
    if path.contains('.') && classify_v1_require_shape(path)? != V1RequireShape::Relative {
        return Err(EvalError::invalid_form(format!(
            "require path {path:?} is not a /-path; the keyword and dotted spellings are retired (ADR-098)"
        )));
    }
    Ok(())
}

/// Normalize the head of a `require` argument list (ADR-024 细则 spec
/// sugar): a (possibly quote-wrapped) list or vector first argument is
/// a spec — `[mod :as a :refer [x]]` — spliced in place of the flat
/// form. One `require` carries one spec; multiple modules use multiple
/// requires.
///
/// The foreign module specifier node stays whole — it is the spec's
/// module name, not sugar to splice.
pub fn normalize_require_args(args: &[Sexp]) -> Result<Vec<Sexp>, EvalError> {
    let mut out: Vec<Sexp> = Vec::new();
    let mut rest: &[Sexp] = args;
    if let Some(Sexp::List(items, _) | Sexp::Vector(items, _)) = args.first() {
        let items = items.clone();
        // `'[...]` reads as (quote [...]): unwrap the quote form; a bare
        // list or vector is the spec itself.
        let spec = match (items.front(), items.len()) {
            (Some(Sexp::Symbol(q, _)), 2) if q == "quote" => match &items[1] {
                Sexp::List(inner, _) | Sexp::Vector(inner, _) => inner.clone(),
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "require spec must be a list or vector, got {}",
                        other.kind()
                    )));
                }
            },
            _ => items,
        };
        if spec.is_empty() {
            return Err(EvalError::invalid_form("require spec needs a module name"));
        }
        // ADR-087 D4.3: a foreign module specifier node stays whole — it
        // is the spec's module name, not sugar to splice. Its own
        // options follow it unchanged.
        if matches!(spec.front(), Some(Sexp::List(_, _))) {
            out.push(spec[0].clone());
            out.extend(spec.iter().skip(1).cloned());
        } else {
            out.extend(spec.iter().cloned());
        }
        rest = &args[1..];
    }
    out.extend(rest.iter().cloned());
    Ok(out)
}

/// Parse a script's `require` argument list into ONE spec (ADR-098
/// 决定 2): the spec is the first list/vector argument — never a bare
/// module name — and the shared spec parser reads it. The flat
/// spelling is refused by name, and one require carries one spec.
pub fn parse_require_args(args: &[Sexp]) -> Result<RequireSpec, EvalError> {
    let Some(first) = args.first() else {
        return Err(EvalError::invalid_form("require requires a module name"));
    };
    if !matches!(first, Sexp::List(_, _) | Sexp::Vector(_, _)) {
        return Err(EvalError::invalid_form(
            "require takes one [path :as alias :refer [names]] spec; \
             the flat module-name form is retired (ADR-098)",
        ));
    }
    if args.len() > 1 {
        return Err(EvalError::invalid_form(
            "require takes one [path :as alias :refer [names]] spec; \
             extra arguments are refused (ADR-098)",
        ));
    }
    let normalized = normalize_require_args(args)?;
    parse_require_spec(&Sexp::List(normalized.into_iter().collect(), None))
}
/// Parse the ADR-087 D4.3 foreign shape of a require spec,
/// `[#js"package" :as alias]`: the same `RequireSpec` the body form
/// installs, `:as` only — a vendored bundle lands under its alias, and
/// `:refer`/`:exclude`/`:rename` are typed refusals, on both faces.
fn parse_foreign_require_spec(
    items: &im::Vector<Sexp>,
    ecosystem: String,
    package: String,
) -> Result<RequireSpec, EvalError> {
    let specifier = format!("#{ecosystem}\"{package}\"");
    let mut alias: Option<String> = None;
    let mut i = 1;
    while i < items.len() {
        let key = match &items[i] {
            Sexp::Keyword(k, _) | Sexp::Symbol(k, _) => k.trim_start_matches(':').to_string(),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "require {specifier}: unexpected {}, expected :as",
                    other.kind()
                )));
            }
        };
        i += 1;
        match key.as_str() {
            "as" => {
                alias = Some(match items.get(i) {
                    Some(Sexp::Symbol(s, _)) => s.clone(),
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "require {specifier}: :as expects a symbol, got {}",
                            other.map(|o| o.kind()).unwrap_or("nothing")
                        )));
                    }
                });
                i += 1;
            }
            "refer" | "exclude" | "rename" => {
                return Err(EvalError::invalid_form(format!(
                    "require {specifier}: a foreign module does not support :{key}; \
                     a vendored bundle installs under its :as alias only"
                )));
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "require {specifier}: unknown option :{other}"
                )));
            }
        }
    }
    Ok(RequireSpec {
        path: foreign_module_name(&ecosystem, &package).join("/"),
        alias,
        refer: None,
        exclude: Vec::new(),
        rename: Vec::new(),
        fallback: false,
        foreign: Some(ForeignRef {
            ecosystem,
            package,
            specifier,
        }),
    })
}

/// ADR-087 D4.3: the (ecosystem, package) a foreign module specifier
/// node carries, when `spec` is one — `(%foreign-module :js
/// "lodash-es")`, the node `#js"lodash-es"` reads as. Anything else is
/// `None`: the require path treats a non-node head as an ordinary
/// module name.
pub fn foreign_spec_parts(spec: &Sexp) -> Option<(String, String)> {
    let Sexp::List(items, _) = spec else {
        return None;
    };
    if !matches!(items.front(), Some(Sexp::Symbol(head, _)) if head == "%foreign-module") {
        return None;
    }
    if items.len() != 3 {
        return None;
    }
    let Sexp::Keyword(tag, _) = &items[1] else {
        return None;
    };
    let Sexp::String(name, _) = &items[2] else {
        return None;
    };
    Some((tag.trim_start_matches(':').to_string(), name.clone()))
}

/// ADR-087 D4.3/D6: the registered module name of a foreign package:
/// the ecosystem tag leads, the package's own segments follow, scope
/// included (`@scope/kit` → `js/@scope/kit`). One package, one name —
/// so a re-require is the same module, and two ecosystems never share
/// a module record.
pub fn foreign_module_name(ecosystem: &str, package: &str) -> Vec<String> {
    let mut name = vec![ecosystem.to_string()];
    name.extend(
        package
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_string),
    );
    name
}

/// Parse one leading declarative-header clause (R-MOD-13). `Ok(None)`
/// means the form is not a header clause — a body form, so the header
/// scan stops there. A recognized clause head with a malformed payload
/// is a parse error, never a silently skipped body form.
fn parse_header_clause(clause: &Sexp) -> Result<Option<ModuleHeader>, EvalError> {
    let Some(head) = clause_name(clause) else {
        return Ok(None);
    };
    let clause_items = match clause {
        Sexp::List(items, _) | Sexp::Vector(items, _) => Some(items),
        _ => None,
    };
    // R-MOD-13 字面合同: a clause is `(head payload)` — exactly one
    // payload form. For the literal clauses (edition/shape/typecheck/
    // safety) any other arity is a MALFORMED clause — an error, never
    // silently swallowed (`(edition 1 (effect ...))`). An unrecognized
    // head or a legacy-shaped form (e.g. `(defn f [x] …)`, `(export f g)`)
    // ends the header scan instead.
    let payload = match clause {
        Sexp::List(items, _) | Sexp::Vector(items, _) => match items.len() {
            1 => None,
            2 => items.get(1),
            _ if matches!(head, "edition" | "shape" | "typecheck" | "safety") => {
                return Err(EvalError::invalid_form(format!(
                    "module header clause ({head} ...) takes exactly one payload form"
                )));
            }
            _ => None,
        },
        _ => None,
    };
    let mut fragment = ModuleHeader::default();
    match head {
        "edition" => {
            let Some(Sexp::Integer(n, _)) = payload else {
                return Err(EvalError::invalid_form(
                    "module header (edition N) needs an integer",
                ));
            };
            fragment.edition = Some(*n);
        }
        "shape" => {
            let Some(Sexp::Symbol(s, _)) = payload else {
                return Err(EvalError::invalid_form(
                    "module header (shape name) needs a symbol",
                ));
            };
            fragment.shape = Some(s.clone());
        }
        "typecheck" => {
            fragment.typecheck = Some(keyword_option(
                payload.ok_or_else(|| {
                    EvalError::invalid_form("module header (typecheck mode) needs a mode")
                })?,
                &["off", "warn", "strict"],
                "typecheck",
            )?);
        }
        "safety" => {
            fragment.safety = Some(keyword_option(
                payload.ok_or_else(|| {
                    EvalError::invalid_form("module header (safety mode) needs a mode")
                })?,
                &["strict", "boundary", "trust"],
                "safety",
            )?);
        }
        "require" => {
            let Some(items) = clause_items else {
                return Ok(None);
            };
            if items.len() < 2 {
                return Ok(None);
            }
            // ADR-087 D4.3 直列 spec: every payload form is ONE spec
            // `[path :as alias :refer [names] …]` — `(require [a :as a1]
            // [b :refer [f]])` is a single clause carrying two specs, no
            // outer `[[…]]` wrapper. A non-sequential payload form is the
            // legacy inline body require (flat `(require mod)`, the
            // quoted sugar) — not a declarative clause, so the header
            // scan stops and the body keeps the pre-v1 behavior. An
            // empty payload form is the empty spec list (require nothing).
            let mut parsed = Vec::with_capacity(items.len() - 1);
            for spec in items.iter().skip(1) {
                if !matches!(spec, Sexp::List(_, _) | Sexp::Vector(_, _)) {
                    return Ok(None);
                }
                if matches!(spec, Sexp::List(inner, _) | Sexp::Vector(inner, _) if inner.is_empty())
                {
                    continue;
                }
                parsed.push(parse_require_spec(spec)?);
            }
            fragment.requires = parsed;
        }
        "export" => {
            let Some(export_payload) = payload else {
                return Ok(None);
            };
            // Direct name arguments are the legacy inline `(export f g)`
            // body form — not a declarative clause.
            if !matches!(export_payload, Sexp::List(_, _) | Sexp::Vector(_, _)) {
                return Ok(None);
            }
            fragment.exports = symbol_list(export_payload, "export")?;
        }
        "shadow" => {
            let Some(shadow_payload) = payload else {
                return Ok(None);
            };
            if !matches!(shadow_payload, Sexp::List(_, _) | Sexp::Vector(_, _)) {
                return Ok(None);
            }
            fragment.shadow = symbol_list(shadow_payload, "shadow")?;
        }
        "prelude" => {
            // ADR-087 prelude 定制: `(prelude :none)` or
            // `(prelude :exclude [names])` — exactly one prelude clause
            // per module (merge_checked). Special-form names are not env
            // names at all, so excluding one is a typed parse error here;
            // mechanism and unknown names are validated against the
            // published prelude surface at install time, where the
            // engine is in hand.
            let Some(items) = clause_items else {
                return Ok(None);
            };
            match items.len() {
                2 => {
                    let mode = keyword_option(&items[1], &["none", "exclude"], "prelude")?;
                    if mode == "exclude" {
                        return Err(EvalError::invalid_form(
                            "module header (prelude :exclude) needs a name list",
                        ));
                    }
                    fragment.prelude_none = true;
                }
                3 => {
                    let mode = keyword_option(&items[1], &["none", "exclude"], "prelude")?;
                    if mode != "exclude" {
                        return Err(EvalError::invalid_form(
                            "module header (prelude :none) takes no name list",
                        ));
                    }
                    fragment.prelude_exclude = symbol_list(&items[2], "prelude :exclude")?;
                }
                _ => {
                    return Err(EvalError::invalid_form(
                        "module header (prelude :none | :exclude [names]) is malformed",
                    ));
                }
            }
            for name in &fragment.prelude_exclude {
                if crate::special::is_special_form_name(name) {
                    return Err(EvalError::custom(format!(
                        "module header prelude :exclude cannot name the special form {name}"
                    )));
                }
            }
        }
        "reexport" => {
            let Some(items) = clause_items else {
                return Ok(None);
            };
            if items.len() < 2 {
                return Ok(None);
            }
            // ADR-087 D4.3 直列 spec: every payload form is ONE entry
            // `[path]` (all exports) or `[path [names…]]` —
            // `(reexport [a [f]] [b])` is a single clause carrying two
            // entries. reexport has no legacy body form, so a malformed
            // entry is a typed parse error, never a body fallback.
            let mut parsed = Vec::with_capacity(items.len() - 1);
            for entry in items.iter().skip(1) {
                let inner = match entry {
                    Sexp::List(inner, _) | Sexp::Vector(inner, _) if !inner.is_empty() => inner,
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "module header reexport entry must be [path] or [path [names]], got {}",
                            other.kind()
                        )));
                    }
                };
                let path = match &inner[0] {
                    Sexp::Symbol(s, _) | Sexp::Keyword(s, _) => s.clone(),
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "module header reexport entry needs a module path, got {}",
                            other.kind()
                        )));
                    }
                };
                let names = match inner.get(1) {
                    None => Vec::new(),
                    Some(list) => symbol_list(list, "reexport names")?,
                };
                parsed.push(ReexportSpec { path, names });
            }
            fragment.reexports = parsed;
        }
        _ => return Ok(None),
    }
    Ok(Some(fragment))
}
/// ADR-098 决定 1: the unique file-header module declaration.
///
/// A module header is the FIRST literal form of an importable source
/// file — `(module app/util (require [app/other :as o]) (export [run]))`
/// — and the module body is the same-level top-level forms after it.
/// The header carries declaration clauses ONLY: a body form inside the
/// header's parentheses is the retired wrapped shape and is refused.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleDeclaration {
    /// The declared module path as written (`app/util`).
    pub path: String,
    /// The path segments the declaration names (`["app", "util"]`).
    pub segments: Vec<String>,
    /// The parsed literal header clauses.
    pub header: ModuleHeader,
}

/// The clause heads a module header may carry.
fn is_header_clause_head(head: &str) -> bool {
    matches!(
        head,
        "edition"
            | "shape"
            | "typecheck"
            | "safety"
            | "require"
            | "export"
            | "shadow"
            | "prelude"
            | "reexport"
    )
}

/// Whether `form` is a literal module declaration form: a list whose
/// head is the symbol `module`. Position, uniqueness and nesting are
/// the source unit's business (ADR-098 决定 1); this is the literal
/// test every face starts from.
pub fn is_module_header_form(form: &Sexp) -> bool {
    match form {
        Sexp::List(items, _) => {
            matches!(items.front(), Some(Sexp::Symbol(head, _)) if head == "module")
        }
        _ => false,
    }
}

/// ADR-098 决定 1: parse a module declaration form's arguments
/// (everything after the `module` head). The name must be a `/`-path
/// symbol — the keyword (`:app.util`) and dotted (`app.util`) spellings
/// are retired — and every remaining argument must be a literal header
/// clause: a body form inside the header is the retired wrapped shape.
pub fn parse_module_declaration(args: &[Sexp]) -> Result<ModuleDeclaration, EvalError> {
    let path = match args.first() {
        Some(Sexp::Symbol(name, _)) => {
            if name.contains(':') || name.contains('.') {
                return Err(EvalError::invalid_form(format!(
                    "module name {name:?} is not a /-path; the keyword and dotted spellings are retired (ADR-098) — write it as app/util"
                )));
            }
            if name.is_empty() {
                return Err(EvalError::invalid_form(
                    "module declaration requires a name",
                ));
            }
            name.clone()
        }
        Some(Sexp::Keyword(name, _)) => {
            return Err(EvalError::invalid_form(format!(
                "module name :{name} is not a /-path; the keyword spelling is retired (ADR-098) — write it as app/util"
            )));
        }
        Some(other) => {
            return Err(EvalError::invalid_form(format!(
                "module name must be a /-path symbol, got {}",
                other.kind()
            )));
        }
        None => {
            return Err(EvalError::invalid_form(
                "module declaration requires a name",
            ));
        }
    };
    let mut header = ModuleHeader::default();
    for clause in &args[1..] {
        let Some(fragment) = parse_header_clause(clause)? else {
            let detail = clause_name(clause).filter(|head| is_header_clause_head(head));
            return Err(EvalError::invalid_form(match detail {
                Some(head) => format!(
                    "module header clause ({head} …) is malformed or uses a retired spelling; write it as a literal ({head} …) clause"
                ),
                None => "module declaration must be the file's first and only header form; the module body follows as sibling top-level forms (ADR-098)".to_string(),
            }));
        };
        header.merge_checked(fragment)?;
    }
    header.finish_shape()?;
    let segments = module_path_segments(&path);
    if segments.is_empty() {
        return Err(EvalError::invalid_form(
            "module declaration requires a name",
        ));
    }
    Ok(ModuleDeclaration {
        path,
        segments,
        header,
    })
}

/// ADR-098 决定 1/2: the shape of one source unit — a file or an
/// interactive submission.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SourceUnit {
    /// The unique literal module header, when the unit has one.
    pub module: Option<ModuleDeclaration>,
    /// Index of the first body form (1 for a module unit, 0 otherwise).
    pub body_start: usize,
}

impl SourceUnit {
    pub fn is_module(&self) -> bool {
        self.module.is_some()
    }
}

/// The literal head symbol of a form, when it has one.
fn form_head(form: &Sexp) -> Option<&str> {
    match form {
        Sexp::List(items, _) => match items.front() {
            Some(Sexp::Symbol(head, _)) => Some(head.as_str()),
            _ => None,
        },
        _ => None,
    }
}

/// ADR-098 决定 1: a module declaration is never an expression. The
/// header's position and uniqueness are settled above; this walk refuses
/// the same list shape in expression position — nested in a body form, or
/// quoted inside a macro body, where the expansion would splice it back
/// in as code — so the unit is refused before any of it runs.
///
/// `quote`/`quasiquote` payloads are data and are not scanned, EXCEPT one
/// level deep inside a macro body: there the quoted payload becomes the
/// expansion, which is where a macro-generated header can come from. A
/// quote inside that payload is data again, so `''(module m)` expands to
/// data and is not a declaration. Binding pair names, parameter tables and
/// `defsyntax` literal tables are declarations, not expressions, so those
/// positions are skipped; a form built dynamically (`(list 'module …)`) is
/// left to the compiler's expansion-time refusal.
fn refuse_nested_declaration(form: &Sexp, macro_body: bool) -> Result<(), EvalError> {
    let Sexp::List(items, _) = form else {
        return match form {
            Sexp::Vector(items, _) | Sexp::Set(items, _) => {
                for inner in items {
                    refuse_nested_declaration(inner, macro_body)?;
                }
                Ok(())
            }
            Sexp::Map(entries, _) => {
                for (key, value) in entries {
                    refuse_nested_declaration(key, macro_body)?;
                    refuse_nested_declaration(value, macro_body)?;
                }
                Ok(())
            }
            _ => Ok(()),
        };
    };
    let head = form_head(form);
    if matches!(head, Some("quote") | Some("quasiquote")) {
        if macro_body {
            for inner in items.iter().skip(1) {
                refuse_nested_declaration(inner, false)?;
            }
        }
        return Ok(());
    }
    if is_module_header_form(form) {
        return Err(EvalError::invalid_form(
            "a module declaration is only legal as the file's unique first literal header form; \
             a nested or macro-generated module declaration is refused before the body runs (ADR-098)",
        ));
    }
    match head {
        Some("let" | "let*" | "letrec" | "loop") => {
            if let Some(table) = items.get(1) {
                scan_binding_values(table, macro_body)?;
            }
            for inner in items.iter().skip(2) {
                refuse_nested_declaration(inner, macro_body)?;
            }
        }
        Some("flet" | "labels") => {
            // Spec table entries are `(name <parameter area>)`.
            if let Some(Sexp::List(specs, _)) = items.get(1) {
                for spec in specs {
                    if let Sexp::List(parts, _) = spec {
                        scan_parameter_area(parts.iter().skip(1), macro_body)?;
                    }
                }
            }
            scan_parameter_area(items.iter().skip(2), macro_body)?;
        }
        Some("fn") => scan_parameter_area(items.iter().skip(1), macro_body)?,
        Some("defun" | "defmacro" | "defsyntax") => {
            let body_macro = macro_body || head != Some("defun");
            scan_parameter_area(items.iter().skip(2), body_macro)?;
        }
        _ => {
            for inner in items {
                refuse_nested_declaration(inner, macro_body)?;
            }
        }
    }
    Ok(())
}

/// A definition's parameter/body area — shared by `fn`, `defun`,
/// `defmacro`, `defsyntax`, `flet` and `labels`, whose argument shapes
/// differ only in where the area starts. The first entry is the parameter
/// (or literal) table and is a declaration, never scanned. An entry shaped
/// `((params…) body…)` is a multi-branch arm: its parameter table is
/// skipped and its body scanned. Everything else is an expression.
fn scan_parameter_area<'a>(
    area: impl Iterator<Item = &'a Sexp>,
    macro_body: bool,
) -> Result<(), EvalError> {
    for (index, item) in area.enumerate() {
        if index == 0 && is_parameter_table(item) {
            continue;
        }
        if let Sexp::List(parts, _) = item
            && matches!(parts.front(), Some(Sexp::List(_, _) | Sexp::Nil))
        {
            for body in parts.iter().skip(1) {
                refuse_nested_declaration(body, macro_body)?;
            }
            continue;
        }
        refuse_nested_declaration(item, macro_body)?;
    }
    Ok(())
}

/// A parameter (or `defsyntax` literal) table: `()` or a list of symbols.
fn is_parameter_table(form: &Sexp) -> bool {
    match form {
        Sexp::Nil => true,
        Sexp::List(items, _) => items.iter().all(|item| matches!(item, Sexp::Symbol(_, _))),
        _ => false,
    }
}

/// A binding table's pair names are declarations; only the initialisers
/// are expressions.
fn scan_binding_values(table: &Sexp, macro_body: bool) -> Result<(), EvalError> {
    let Sexp::List(pairs, _) = table else {
        return Ok(());
    };
    for pair in pairs {
        if let Sexp::List(parts, _) = pair {
            for init in parts.iter().skip(1) {
                refuse_nested_declaration(init, macro_body)?;
            }
        }
    }
    Ok(())
}

/// ADR-098: classify one source unit's top-level forms.
///
/// A unit whose first form is the literal module header is a module
/// unit: the header's declarations are its only declarations and the
/// sibling top-level forms are its body. A headerless unit is a script:
/// a top-level `require` is legal there, an `export`/`reexport` is not.
/// A second or misplaced header, a nested declaration and a macro body
/// that would expand into a header are all refused here, before any of
/// the unit's forms runs — quote data and parameter/binding tables are
/// not scanned.
pub fn scan_source_unit(forms: &[Sexp]) -> Result<SourceUnit, EvalError> {
    let mut header_index: Option<usize> = None;
    for (index, form) in forms.iter().enumerate() {
        if !is_module_header_form(form) {
            continue;
        }
        if header_index.is_some() {
            return Err(EvalError::invalid_form(
                "a source unit has exactly one module header; a second module declaration is refused (ADR-098)",
            ));
        }
        header_index = Some(index);
    }
    let Some(index) = header_index else {
        // A headerless unit is a script: `require` is legal at its top
        // level, an `export`/`reexport` is not, and so is no nested or
        // macro-generated module declaration.
        for form in forms {
            if let Some(head) = form_head(form)
                && matches!(head, "export" | "reexport")
            {
                return Err(EvalError::invalid_form(format!(
                    "{head} declarations belong in a module header; a headerless source is a script (ADR-098)"
                )));
            }
        }
        for form in forms {
            refuse_nested_declaration(form, false)?;
        }
        return Ok(SourceUnit::default());
    };
    if index != 0 {
        return Err(EvalError::invalid_form(
            "module declaration must be the file's first and only header form (ADR-098)",
        ));
    }
    let Sexp::List(items, _) = &forms[0] else {
        unreachable!("is_module_header_form checked the list shape");
    };
    let args: Vec<Sexp> = items.iter().skip(1).cloned().collect();
    let declaration = parse_module_declaration(&args)?;
    for form in &forms[1..] {
        if let Some(head) = form_head(form)
            && matches!(head, "require" | "export" | "reexport")
        {
            return Err(EvalError::invalid_form(format!(
                "{head} declarations belong in the module header, not in the module body (ADR-098)"
            )));
        }
    }
    for form in &forms[1..] {
        refuse_nested_declaration(form, false)?;
    }
    Ok(SourceUnit {
        module: Some(declaration),
        body_start: 1,
    })
}

/// Parse a run of clause *datums* that a compiler already split off the
/// module form (the VM face ships the header as a constant). Every
/// element must be a declarative clause.
pub fn parse_header_clauses(clauses: &[Sexp]) -> Result<ModuleHeader, EvalError> {
    let mut header = ModuleHeader::default();
    for clause in clauses {
        match parse_header_clause(clause)? {
            Some(fragment) => header.merge_checked(fragment)?,
            None => {
                return Err(EvalError::invalid_form(format!(
                    "not a module header clause: {clause}"
                )));
            }
        }
    }
    header.finish_shape()?;
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_module_registry() {
        let mut reg = ModuleTable::new();
        let env = Gc::new(Env::new(None));
        let m = Module::new(vec!["test".into()], &env);
        reg.register(m);
        assert!(reg.is_loaded(&["test".into()]));
        assert!(!reg.is_loaded(&["nope".into()]));
    }

    #[test]
    fn test_resolve_module_valid_name() {
        let name = parse_module_name(&Value::Keyword("zio.math".into())).unwrap();
        assert_eq!(name, vec!["zio", "math"]);
    }

    #[test]
    fn test_begin_loading_ok() {
        let mut reg = ModuleTable::new();
        assert!(reg.begin_loading(Path::new("foo.zio")).is_ok());
        assert!(reg.loading_stack.len() == 1);
    }

    #[test]
    fn test_circular_require_detection() {
        let mut reg = ModuleTable::new();
        reg.begin_loading(Path::new("a.zio")).unwrap();
        reg.begin_loading(Path::new("b.zio")).unwrap();
        let result = reg.begin_loading(Path::new("a.zio"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("circular"));
    }

    #[test]
    fn test_end_loading() {
        let mut reg = ModuleTable::new();
        reg.begin_loading(Path::new("a.zio")).unwrap();
        reg.end_loading(Path::new("a.zio"));
        assert!(reg.loading_stack.is_empty());
    }
}
