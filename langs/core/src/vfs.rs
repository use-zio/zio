//! The VFS composition layer (ADR-046 I/O 统一模型): one `IoHost` that
//! routes a session's file traffic across the three mounted models.
//!
//! - 镜像挂载 [`MirrorMount`]：一个已校验的 [`ArchiveReader`] 的只读视图。
//!   命中返回字节；未命中是不存在错误，绝不回退宿主文件系统；向挂载
//!   路径写入是类型化 [`EvalError::ReadOnlyPath`]（由挂载决定，与条目
//!   是否存在无关）。
//! - 会话工作区：可写层，即调用方传入的 [`BufferIoHost`]（含字节配额）。
//! - 外部挂载 [`ExternalMount`]：显式宿主绑定（P3 接入点）。授予范围
//!   之外即拒绝——只有挂载点下的路径到达绑定宿主，且看到的是剥离挂载
//!   前缀后的路径。
//!
//! 路径规范（ADR-046）：UTF-8、NFC、大小写敏感、`/` 分隔。绝对路径先经
//! [`normalize_vfs_path`] 归一再路由（`.`/`..` 解析、NFC 校验、拒绝逃逸）；
//! 相对路径照旧原样落入工作区——既有会话文件语义（相对路径键）不回退。
//! 资源视图（`read_resource`/`list_resources`）按归档条目名寻址，属镜像
//! 数据访问，不构成宿主授权。

use parking_lot::Mutex;
use unicode_normalization::UnicodeNormalization;

use crate::archive::ArchiveReader;
use crate::error::EvalError;
use crate::io::{BufferIoHost, EntryMeta, HostStream, IoHost, OpenMode, fs_invalid};
use std::sync::Arc;

/// Validate the shared path shape both VFS paths and archive entry names
/// follow: UTF-8 by construction, NFC, `/` separators, no `\`, `\0`,
/// drive-like `:` or control characters, no dot segments, no escapes.
/// `absolute` decides whether a leading `/` is required or forbidden.
fn check_path_shape(path: &str, absolute: bool, what: &str) -> Result<(), EvalError> {
    let fail = |reason: String| Err(EvalError::custom(format!("{what}: {reason}")));
    if path.is_empty() {
        return fail("empty path".into());
    }
    if path.chars().nfc().ne(path.chars()) {
        return fail(format!("{path:?} is not NFC-normalized"));
    }
    if path.contains('\\') || path.contains('\0') || path.contains(':') {
        return fail(format!(
            "{path:?} uses a path separator or drive-like character outside the '/' convention"
        ));
    }
    if path.as_bytes().iter().any(|b| *b < 0x20) {
        return fail(format!("{path:?} carries a control character"));
    }
    if absolute && !path.starts_with('/') {
        return fail(format!("{path:?} must be absolute"));
    }
    if !absolute && path.starts_with('/') {
        return fail(format!(
            "{path:?} is absolute; an archive entry name must be relative"
        ));
    }
    if !absolute && path.ends_with('/') {
        return fail(format!("{path:?} ends with a directory placeholder"));
    }
    for segment in path.split('/') {
        if absolute && (segment.is_empty() || segment == "." || segment == "..") {
            // Resolved by the normalizer: `.` drops, `..` pops (an
            // escaping `..` is the normalizer's named rejection).
            continue;
        }
        if segment.is_empty() {
            return fail(format!("{path:?} carries an empty path segment"));
        }
        if segment == "." || segment == ".." {
            return fail(format!("{path:?} carries a dot segment"));
        }
    }
    Ok(())
}

/// Normalize an absolute VFS path: `.`/`..` resolved, NFC-checked, `/`
/// separated. Named rejections for every violation — a path that reads
/// two ways is not a path (ADR-046 路径规范).
pub fn normalize_vfs_path(path: &str) -> Result<String, EvalError> {
    check_path_shape(path, true, "vfs path")?;
    let mut components: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if components.pop().is_none() {
                    return Err(EvalError::custom(format!(
                        "vfs path: {path:?} escapes the root"
                    )));
                }
            }
            other => components.push(other),
        }
    }
    if components.is_empty() {
        Ok("/".into())
    } else {
        Ok(format!("/{}", components.join("/")))
    }
}

/// Normalize an archive-entry-shaped name (relative): same frozen rules
/// as VFS paths minus the leading `/`, which is rejected. The mirror's
/// resource view addresses entries by this shape.
pub fn normalize_entry_name(name: &str) -> Result<String, EvalError> {
    check_path_shape(name, false, "entry name")?;
    Ok(name.to_string())
}

/// True when `prefix` is a path-prefix of `path` at segment boundaries
/// (`/res` is a prefix of `/res/x` but not of `/resource`), or equal.
fn is_path_prefix(prefix: &str, path: &str) -> bool {
    if prefix == path {
        return true;
    }
    path.starts_with(prefix) && (prefix.ends_with('/') || path[prefix.len()..].starts_with('/'))
}

/// A read-only mirror mount over a validated archive (ADR-046 镜像挂载:
/// 不可变、可共享、字节保真). The whole archive is visible under
/// `mount_point`: entry `res/x.png` mounted at `/` is the VFS path
/// `/res/x.png`; mounted at `/mirror` it is `/mirror/res/x.png`. The
/// reader sits behind a mutex because ZIP entry reads seek — the mount
/// itself is immutable and freely shared across runs and sessions.
pub struct MirrorMount {
    archive: Arc<Mutex<ArchiveReader>>,
    mount_point: String,
}

impl std::fmt::Debug for MirrorMount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MirrorMount")
            .field("mount_point", &self.mount_point)
            .finish_non_exhaustive()
    }
}

impl MirrorMount {
    /// Mount a validated archive at `mount_point`. The mount point must
    /// be an absolute, NFC, `/`-separated path (a trailing slash is
    /// normalized away; `/` mounts the archive at the VFS root, making
    /// entry names the VFS paths).
    pub fn new(archive: ArchiveReader, mount_point: &str) -> Result<Self, EvalError> {
        let mount_point = normalize_vfs_path(mount_point)?;
        Ok(MirrorMount {
            archive: Arc::new(Mutex::new(archive)),
            mount_point,
        })
    }

    /// The normalized mount point.
    pub fn mount_point(&self) -> &str {
        &self.mount_point
    }

    /// The archive entry a VFS path addresses, if it routes here. `/`
    /// mounts strip nothing: `/res/x.png` is entry `res/x.png`. The
    /// mount point matches at segment boundaries: `/mirror` does not
    /// route `/mirrorx`.
    pub fn entry_for(&self, path: &str) -> Option<String> {
        let rest = if self.mount_point == "/" {
            path.strip_prefix('/')?
        } else {
            let rest = path.strip_prefix(&self.mount_point)?;
            if !rest.starts_with('/') {
                return None; // `/mirrorx` is not under `/mirror`
            }
            rest
        };
        let name = rest.strip_prefix('/').unwrap_or(rest);
        if name.is_empty() {
            return None;
        }
        Some(name.to_string())
    }

    /// The VFS path of an entry name.
    pub fn route(&self, entry: &str) -> String {
        if self.mount_point == "/" {
            format!("/{entry}")
        } else {
            format!("{}/{}", self.mount_point, entry)
        }
    }

    /// Inflate one entry by name (the on-demand read path; budgets were
    /// checked when the archive opened).
    pub fn read(&self, name: &str) -> Result<Vec<u8>, EvalError> {
        self.archive.lock().read(name, "mirror mount")
    }

    /// Whether the entry exists in the mounted archive.
    pub fn contains(&self, name: &str) -> bool {
        self.archive.lock().contains(name)
    }

    /// All entry names, sorted — the resource view's listing.
    pub fn names(&self) -> Vec<String> {
        self.archive.lock().names()
    }

    /// Whether any entry lives strictly under `name` as a directory
    /// prefix. `name.is_empty()` asks about the mount root.
    fn has_directory(&self, name: &str) -> bool {
        let prefix = if name.is_empty() {
            String::new()
        } else {
            format!("{name}/")
        };
        self.names()
            .iter()
            .any(|entry| entry.starts_with(&prefix) && entry.len() > prefix.len())
    }
}

/// One external mount: an explicit host binding at a VFS prefix (ADR-046
/// 外部挂载: 宿主绑定并授予范围). The binding decides what it serves and
/// which of its own policies apply; the VFS only routes paths under the
/// mount point to it, stripped of the prefix, and lets nothing else reach
/// it. This is the P3 wiring point for trusted-host directory grants.
#[derive(Clone)]
pub struct ExternalMount {
    /// Absolute, NFC, `/`-separated mount point.
    pub mount_point: String,
    /// The host the paths under the mount point delegate to.
    pub host: Arc<dyn IoHost>,
}

/// Validate a mount configuration without building it: every mount point
/// must be a normalized absolute VFS path, and no two mounts may overlap
/// (ADR-046: 挂载冲突拒绝) — an overlap is a configuration error, not a
/// shadowing rule.
pub fn validate_mount_points(
    mirror_point: Option<&str>,
    external_points: &[&str],
) -> Result<(), EvalError> {
    let mut points: Vec<String> = Vec::new();
    if let Some(point) = mirror_point {
        points.push(normalize_vfs_path(point)?);
    }
    for raw in external_points {
        let point = normalize_vfs_path(raw)?;
        if points
            .iter()
            .any(|prior| is_path_prefix(prior, &point) || is_path_prefix(&point, prior))
        {
            return Err(EvalError::custom(format!(
                "vfs mount conflict: {point} overlaps an existing mount ({points:?})"
            )));
        }
        points.push(point);
    }
    Ok(())
}

/// The composed host: workspace + optional mirror + explicit external
/// mounts, behind one `IoHost`. Routing is most-specific-by-mount: an
/// absolute path is normalized once, then matched against the external
/// mounts and the mirror by mount point; everything else — including
/// every relative path — is the workspace's, with its historical
/// sandbox semantics untouched.
pub struct VfsHost {
    workspace: BufferIoHost,
    mirror: Option<Arc<MirrorMount>>,
    /// External bindings with their mount points already normalized.
    externals: Arc<Vec<(String, Arc<dyn IoHost>)>>,
    /// Mount-only routing: an unmatched path is a typed refusal instead of
    /// the workspace. Launchers that grant real host roots by absolute
    /// path (the CLI application face) set this; a silent in-memory
    /// fallback would make a write outside every grant look successful.
    mount_only: bool,
}

impl std::fmt::Debug for VfsHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let points: Vec<&str> = self
            .externals
            .iter()
            .map(|(point, _)| point.as_str())
            .collect();
        f.debug_struct("VfsHost")
            .field("workspace", &self.workspace)
            .field("mirror", &self.mirror)
            .field("externals", &points)
            .finish()
    }
}

impl VfsHost {
    /// Compose a VFS over `workspace`. Mount points must be disjoint: an
    /// overlap between any two mounts is a configuration error, rejected
    /// here (ADR-046 archive provider row: 挂载冲突拒绝), not silently
    /// shadowed at run time.
    pub fn new(
        workspace: BufferIoHost,
        mirror: Option<Arc<MirrorMount>>,
        externals: Vec<ExternalMount>,
    ) -> Result<Self, EvalError> {
        let raw_points: Vec<&str> = externals.iter().map(|m| m.mount_point.as_str()).collect();
        let mirror_point = mirror.as_ref().map(|m| m.mount_point());
        validate_mount_points(mirror_point, &raw_points)?;
        let bindings = externals
            .into_iter()
            .map(|external| {
                let point = normalize_vfs_path(&external.mount_point)?;
                Ok((point, external.host))
            })
            .collect::<Result<Vec<_>, EvalError>>()?;
        Ok(VfsHost {
            workspace,
            mirror,
            externals: Arc::new(bindings),
            mount_only: false,
        })
    }

    /// Compose a host that serves ONLY the explicit external mounts: an
    /// absolute path under no mount point, and every relative path, is a
    /// `capability-denied` refusal. The workspace is present but
    /// unreachable through routing; stream methods must be composed under
    /// a base host (`ScopedFsHost`) by the launcher.
    pub fn new_mount_only(externals: Vec<ExternalMount>) -> Result<Self, EvalError> {
        let mut host = Self::new(BufferIoHost::new(), None, externals)?;
        host.mount_only = true;
        Ok(host)
    }

    /// Whether unmatched paths refuse instead of reaching the workspace.
    pub fn is_mount_only(&self) -> bool {
        self.mount_only
    }

    /// The writable workspace layer this VFS was composed over.
    pub fn workspace(&self) -> &BufferIoHost {
        &self.workspace
    }

    /// Route an absolute path through the mounts; anything unmatched is
    /// the workspace's, keyed by the normalized path.
    fn route_absolute(&self, path: &str) -> Result<Route<'_>, EvalError> {
        let normalized = normalize_vfs_path(path)?;
        for (point, host) in self.externals.iter() {
            if let Some(rest) = strip_mount(point, &normalized) {
                return Ok(Route::External { host, rest });
            }
        }
        if let Some(mirror) = &self.mirror {
            if let Some(entry) = mirror.entry_for(&normalized) {
                return Ok(Route::Mirror {
                    mirror,
                    entry,
                    path: normalized,
                });
            }
        }
        if self.mount_only {
            return Err(EvalError::custom(format!(
                "capability-denied: {path} is outside every granted root"
            )));
        }
        Ok(Route::Workspace(normalized))
    }

    /// Route a raw (possibly relative) path: relative paths are always
    /// workspace; absolute paths go through the normalizer.
    fn route(&self, path: &str) -> Result<Route<'_>, EvalError> {
        if path.starts_with('/') {
            self.route_absolute(path)
        } else if self.mount_only {
            Err(EvalError::custom(format!(
                "capability-denied: {path} is outside every granted root (absolute paths only)"
            )))
        } else {
            Ok(Route::Workspace(path.to_string()))
        }
    }
}

enum Route<'a> {
    /// The workspace layer, keyed by this path (normalized when absolute).
    Workspace(String),
    /// A mirror mount, addressed by archive entry name.
    Mirror {
        mirror: &'a MirrorMount,
        entry: String,
        path: String,
    },
    /// An external host binding, addressed by the stripped path.
    External {
        host: &'a Arc<dyn IoHost>,
        rest: String,
    },
}

/// Strip `mount_point` off `path`, returning the binding-relative path
/// with no leading slash. The mount point matches at segment boundaries:
/// `/host` does not strip `/hostage.txt`. An empty `Some` names the
/// mount point itself (the binding root).
fn strip_mount(mount_point: &str, path: &str) -> Option<String> {
    let rest = if mount_point == "/" {
        path.strip_prefix('/')?
    } else if path == mount_point {
        ""
    } else {
        let rest = path.strip_prefix(mount_point)?;
        if !rest.starts_with('/') {
            return None; // `/hostage.txt` is not under `/host`
        }
        rest
    };
    Some(rest.strip_prefix('/').unwrap_or(rest).to_string())
}

impl IoHost for VfsHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.workspace.print(msg)
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.workspace.println(msg)
    }

    fn read_line(&self) -> Result<String, EvalError> {
        self.workspace.read_line()
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        self.workspace.current_dir()
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        let bytes = self.read_file_bytes(path)?;
        String::from_utf8(bytes).map_err(|_| EvalError::encoding_error(path))
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.write_file_bytes(path, data.as_bytes())
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.file_exists(&key),
            Route::Mirror { mirror, entry, .. } => Ok(mirror.contains(&entry)),
            Route::External { host, rest } => host.file_exists(&rest),
        }
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        // Same virtual-paths-only rule as the workspace substrate, with
        // the frozen shape checks: no host authority is invented here.
        if !path.starts_with('/') {
            return Err(EvalError::custom("virtual paths must be absolute"));
        }
        normalize_vfs_path(path)
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.is_directory(&key),
            Route::Mirror { mirror, entry, .. } => Ok(mirror.has_directory(&entry)),
            Route::External { host, rest } => {
                if rest.is_empty() {
                    Ok(true) // the mount point itself is the binding root
                } else {
                    host.is_directory(&rest)
                }
            }
        }
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.read_file_bytes(&key),
            Route::Mirror {
                mirror,
                entry,
                path,
            } => mirror.read(&entry).map_err(|_| {
                // 镜像未命中是不存在错误；绝不回退宿主文件系统。
                EvalError::custom(format!("cannot read {path}: no such file in mirror"))
            }),
            Route::External { host, rest } => host.read_file_bytes(&rest),
        }
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.write_file_bytes(&key, data),
            Route::Mirror { path, .. } => Err(EvalError::read_only_path(path)),
            Route::External { host, rest } => host.write_file_bytes(&rest, data),
        }
    }

    fn read_resource(&self, name: &str) -> Result<Vec<u8>, EvalError> {
        let Some(mirror) = &self.mirror else {
            return Err(EvalError::custom("host does not mount a resource mirror"));
        };
        let name = normalize_entry_name(name)?;
        match mirror.read(&name) {
            Ok(bytes) => Ok(bytes),
            Err(_) => Err(EvalError::custom(format!(
                "cannot read resource {name}: no such file"
            ))),
        }
    }

    fn list_resources(&self) -> Result<Vec<String>, EvalError> {
        let Some(mirror) = &self.mirror else {
            return Err(EvalError::custom("host does not mount a resource mirror"));
        };
        Ok(mirror.names())
    }

    // ── ADR-091 FS face routing ──────────────────────────────────────
    //
    // Same most-specific-by-mount routing as the file face. The mirror
    // is a read-only data view, not a filesystem: writes are typed
    // read-only refusals, and what a mirror does not serve (seekable
    // streams, metadata, listing) is a named refusal — never a faked
    // success. A rename is one substrate operation, so it must start
    // and end on the same layer; crossing mounts is refused.

    fn open_file(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.open_file(&key, mode),
            Route::Mirror { path, .. } => match mode {
                OpenMode::Read => Err(EvalError::custom(format!(
                    "backend-failed: mirror mount {path} does not provide file streams"
                ))),
                _ => Err(EvalError::read_only_path(path)),
            },
            Route::External { host, rest } => host.open_file(&rest, mode),
        }
    }

    fn stat_path(&self, path: &str) -> Result<EntryMeta, EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.stat_path(&key),
            Route::Mirror { path, .. } => Err(EvalError::custom(format!(
                "backend-failed: mirror mount {path} does not provide filesystem metadata"
            ))),
            Route::External { host, rest } => host.stat_path(&rest),
        }
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>, EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.list_dir(&key),
            Route::Mirror { path, .. } => Err(EvalError::custom(format!(
                "backend-failed: mirror mount {path} does not provide directory listing"
            ))),
            Route::External { host, rest } => host.list_dir(&rest),
        }
    }

    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.make_dir(&key, recursive),
            Route::Mirror { path, .. } => Err(EvalError::read_only_path(path)),
            Route::External { host, rest } => host.make_dir(&rest, recursive),
        }
    }

    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.remove_path(&key, recursive),
            Route::Mirror { path, .. } => Err(EvalError::read_only_path(path)),
            Route::External { host, rest } => host.remove_path(&rest, recursive),
        }
    }

    fn rename_path(&self, from: &str, to: &str) -> Result<(), EvalError> {
        // Both ends are routed first: a rename is one substrate
        // operation, so crossing layers (or touching a read-only
        // mirror) is a typed refusal before anything moves.
        match (self.route(from)?, self.route(to)?) {
            (Route::Workspace(a), Route::Workspace(b)) => self.workspace.rename_path(&a, &b),
            (Route::External { host: a, rest: ra }, Route::External { host: b, rest: rb })
                if Arc::ptr_eq(a, b) =>
            {
                a.rename_path(&ra, &rb)
            }
            (Route::Mirror { path, .. }, _) | (_, Route::Mirror { path, .. }) => {
                Err(EvalError::read_only_path(path))
            }
            _ => Err(fs_invalid("rename crosses two different mounts")),
        }
    }

    fn write_file_bytes_atomic(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        match self.route(path)? {
            Route::Workspace(key) => self.workspace.write_file_bytes_atomic(&key, data),
            Route::Mirror { path, .. } => Err(EvalError::read_only_path(path)),
            Route::External { host, rest } => host.write_file_bytes_atomic(&rest, data),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "archive")]
    use crate::archive::{ArchiveEntry, write_archive};

    #[cfg(feature = "archive")]
    fn one_entry_mirror(mount_point: &str) -> MirrorMount {
        let bytes = write_archive(&[ArchiveEntry::new("res/a.txt", b"a")], "t").unwrap();
        MirrorMount::new(ArchiveReader::open(bytes, "t").unwrap(), mount_point).unwrap()
    }

    #[cfg(feature = "archive")]
    #[test]
    fn mount_point_normalization_and_routing() {
        let mirror = one_entry_mirror("/res/");
        assert_eq!(mirror.mount_point(), "/res");
        assert_eq!(mirror.route("res/a.txt"), "/res/res/a.txt");
        assert_eq!(
            mirror.entry_for("/res/res/a.txt").as_deref(),
            Some("res/a.txt")
        );
        // entry_for 是纯路由映射：路径在挂载点下就给出条目名，存在性由
        // contains 单独回答。
        assert_eq!(
            mirror.entry_for("/res/res/b.txt").as_deref(),
            Some("res/b.txt")
        );
        assert!(!mirror.contains("res/b.txt"));
        assert!(mirror.entry_for("/res").is_none());
    }

    #[cfg(feature = "archive")]
    #[test]
    fn root_mount_maps_entry_names_to_vfs_paths() {
        let mirror = one_entry_mirror("/");
        assert_eq!(mirror.route("res/a.txt"), "/res/a.txt");
        assert_eq!(mirror.entry_for("/res/a.txt").as_deref(), Some("res/a.txt"));
    }

    #[test]
    fn relative_paths_stay_workspace() {
        let vfs = VfsHost::new(BufferIoHost::new(), None, Vec::new()).unwrap();
        vfs.write_file("canary.txt", "kept").unwrap();
        assert_eq!(vfs.read_file("canary.txt").unwrap(), "kept");
    }

    #[test]
    fn path_prefix_is_segment_bound() {
        assert!(is_path_prefix("/res", "/res"));
        assert!(is_path_prefix("/res", "/res/x"));
        assert!(!is_path_prefix("/res", "/resource"));
        assert!(is_path_prefix("/", "/anything"));
    }
}
