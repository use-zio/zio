//! P2-b 外部挂载适配（ADR-046 外部挂载: 宿主绑定并授予范围）：把启动器
//! 授予的既有授权目录（`HostPolicy` 的 read/write roots）适配成
//! zio-core VFS 的 [`ExternalMount`]，供 `Session::with_mounts` 装配。
//!
//! 边界由两层共同保证：VfsHost 只把挂载点下的路径路由进来（`..` 已在
//! 归一化时解析，逃逸路径落回工作区），绑定宿主再把剥离后的相对路径
//! 解析到自己的 base 之下并走同一个 openat 能力边界（[`Authority`]）。
//! 读根下写入由 Authority 的 capability-denied 拒绝；授权范围之外的
//! 路径到不了绑定宿主。挂载点沿用根的真实拼写；非 NFC 拼写会被
//! VfsHost 的路径规范拒绝——这是 ADR-046 路径规范的一部分，启动器
//! 应以 NFC 拼写授予目录。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use zio_core::error::EvalError;
use zio_core::io::{
    EntryKind as HostEntryKind, EntryMeta, HostStream, IoHost, OpenMode, StreamPos,
};
use zio_core::vfs::ExternalMount;

use super::filesystem::{Authority, EntryKind, EntryStat};
use crate::HostPolicy;

/// 绑定在一个授权根（`base`）下的文件宿主。路径一律是 VfsHost 剥离
/// 挂载前缀后的相对形式；流面（print/stdin/工作目录）不是文件绑定的
/// 职责，VfsHost 也从不把流路由到外部挂载——类型化拒绝以防误用。
pub(super) struct AuthorityIoHost {
    authority: Arc<Authority>,
    base: PathBuf,
}

#[cfg(unix)]
use std::io::{Read as _, Seek as _, Write as _};
#[cfg(not(unix))]
use std::io::{Read as _, Seek as _, Write as _};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
impl AuthorityIoHost {
    /// 把剥离后的相对路径解析到 base 之下。绑定宿主不猜路径：绝对
    /// 形式意味着调用方指名了授权根之外的对象（ADR-091 错误类：
    /// "capability-denied — outside the granted roots"），父遍历同理。
    fn resolve(&self, path: &str) -> Result<PathBuf, EvalError> {
        if path.is_empty() {
            return Ok(self.base.clone());
        }
        if path.starts_with('/') {
            return Err(EvalError::custom(format!(
                "capability-denied: {path:?} is outside the granted roots (the binding host path must be relative to the mount point)"
            )));
        }
        let joined = self.base.join(path);
        if joined
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
        {
            return Err(EvalError::custom(format!(
                "capability-denied: binding host path {path:?} carries a parent traversal"
            )));
        }
        Ok(joined)
    }

    /// 授权根内不可达即视为不存在。挂载保证路径已落在授予范围内
    /// （Authority 的 openat 边界兜底），所以错误在这里只可能是缺父
    /// 目录之类的"缺席"，与虚拟工作区的 no-such-file 约定一致。
    fn entry_stat(&self, path: &str) -> Option<Option<EntryStat>> {
        let entry = self
            .authority
            .entry(&self.resolve(path).ok()?, false, false)
            .ok()?;
        entry.metadata().ok()
    }
}

// ── ADR-091 FS 面：授权边界上的流句柄与目录操作 ────────────────────
//
// 真实 OS 面只有一份实现，就挂在 `Authority` 的 openat 能力边界上：
// 打开前先按模式过 `Authority::entry`（描述符边界：中间目录逐级
// openat 打开、最终组件 O_NOFOLLOW），打开后的句柄只持有那个已授权
// 的 fd——之后的一切读写都作用在 fd 上，不存在"按路径字符串再查
// 一次"的平行授权。rename 两端各自重新走边界并复核元数据；atomic
// 写复用 `Authority::write_atomic` 的临时文件 + renameat 唯一提交
// 点。不支持的目标由 `IoHost` 的默认具名拒绝 fail-closed，绝不把
// 缺失的原语当成功。

#[cfg(unix)]
fn open_error(path: &str, error: std::io::Error) -> EvalError {
    match error.raw_os_error() {
        Some(libc::EEXIST) => {
            return EvalError::custom(format!("already-exists: open: {path}"));
        }
        Some(libc::ENOENT) => {
            return EvalError::custom(format!("artifact-unavailable: open: {path}"));
        }
        Some(libc::ELOOP | libc::ENOTDIR | libc::EACCES | libc::EPERM | libc::EISDIR) => {
            return EvalError::custom(format!("capability-denied: open {path}: {error}"));
        }
        _ => {}
    }
    EvalError::custom(format!("backend-failed: open {path}: {error}"))
}

/// 授权边界打开的真实文件句柄（ADR-091 `FileStream` 的宿主基座）。
/// `close` 精确一次（取走 `Option<File>`，描述符随之关闭）；关闭后
/// 一切操作是类型化 `stream-closed` 拒绝；最后一个引用被丢弃时即使
/// 没有语言级 close 也回收描述符。
struct AuthorityStream {
    file: parking_lot::Mutex<Option<std::fs::File>>,
    path: String,
    writable: bool,
}

impl AuthorityStream {
    fn opened(&self) -> Result<parking_lot::MutexGuard<'_, Option<std::fs::File>>, EvalError> {
        let guard = self.file.lock();
        if guard.is_none() {
            return Err(EvalError::custom(format!("stream-closed: {}", self.path)));
        }
        Ok(guard)
    }
}

impl HostStream for AuthorityStream {
    fn read(&self, max_bytes: usize) -> Result<Vec<u8>, EvalError> {
        let mut guard = self.opened()?;
        let file = guard.as_mut().expect("opened() guarantees Some");
        let mut chunk = vec![0u8; max_bytes];
        let mut filled = 0;
        while filled < max_bytes {
            match file.read(&mut chunk[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(EvalError::custom(format!(
                        "backend-failed: read {}: {e}",
                        self.path
                    )));
                }
            }
        }
        chunk.truncate(filled);
        Ok(chunk)
    }

    fn write(&self, bytes: &[u8]) -> Result<u64, EvalError> {
        let mut guard = self.opened()?;
        let file = guard.as_mut().expect("opened() guarantees Some");
        if !self.writable {
            return Err(EvalError::custom(format!(
                "invalid-input: {} opened for reading is not writable",
                self.path
            )));
        }
        file.write_all(bytes)
            .map_err(|e| EvalError::custom(format!("backend-failed: write {}: {e}", self.path)))?;
        Ok(bytes.len() as u64)
    }

    fn flush(&self) -> Result<(), EvalError> {
        let mut guard = self.opened()?;
        let file = guard.as_mut().expect("opened() guarantees Some");
        file.flush()
            .map_err(|e| EvalError::custom(format!("backend-failed: flush {}: {e}", self.path)))
    }

    fn seek(&self, pos: StreamPos) -> Result<u64, EvalError> {
        let mut guard = self.opened()?;
        let file = guard.as_mut().expect("opened() guarantees Some");
        let target = match pos {
            StreamPos::Start(offset) => std::io::SeekFrom::Start(offset),
            StreamPos::Current(delta) => std::io::SeekFrom::Current(delta),
            StreamPos::End(delta) => std::io::SeekFrom::End(delta),
        };
        file.seek(target)
            .map_err(|e| EvalError::custom(format!("backend-failed: seek {}: {e}", self.path)))
    }

    fn close(&self) -> Result<(), EvalError> {
        *self.file.lock() = None;
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.file.lock().is_none()
    }
}

impl AuthorityIoHost {
    /// 按模式打开真实文件。授权在打开*之前*完成：读面与写面各自独
    /// 立过一次 openat 边界（`ReadWrite` 两端都要通过），最终组件带
    /// O_NOFOLLOW——symlink 不是被解析而是被拒绝。句柄持有的是已授
    /// 权描述符本身；普通文件核验在持有 fd 之后做（fstat）：路径类
    /// 型竞态在这里终结——O_NONBLOCK 保证打开 FIFO/设备不阻塞，不
    /// 是普通文件就立即回收描述符并拒绝，绝不产生副作用。
    ///
    /// 平台支持面：Unix（openat 描述符边界）。没有等价句柄约束的
    /// 平台一律具名拒绝——路径预检不冒充最终句柄授权；旧 Authority
    /// 行为（read/write_atomic/mkdir/list/rename）原样保留。
    #[cfg(unix)]
    fn open_authorized(&self, path: &str, mode: OpenMode) -> Result<std::fs::File, EvalError> {
        let resolved = self.resolve(path)?;
        let needs_read = matches!(mode, OpenMode::Read | OpenMode::ReadWrite);
        let needs_write = !matches!(mode, OpenMode::Read);
        if needs_read {
            self.authority.entry(&resolved, false, false)?;
        }
        let entry = if needs_write {
            self.authority.entry(&resolved, true, false)?
        } else {
            self.authority.entry(&resolved, false, false)?
        };
        if mode == OpenMode::CreateNew && entry.metadata()?.is_some() {
            return Err(EvalError::custom(format!("already-exists: open: {path}")));
        }
        let flags = match mode {
            OpenMode::Read => libc::O_RDONLY,
            OpenMode::Write => libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
            OpenMode::Append => libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
            OpenMode::ReadWrite => libc::O_RDWR | libc::O_CREAT,
            OpenMode::CreateNew => libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        } | libc::O_NONBLOCK;
        // 与 filesystem::open_at 同一边界原语：目录描述符 + 相对名 +
        // O_NOFOLLOW；错误按 errno 分到类型化类别。
        let fd = unsafe {
            libc::openat(
                entry.directory.as_raw_fd(),
                entry.name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o600,
            )
        };
        if fd < 0 {
            return Err(open_error(path, std::io::Error::last_os_error()));
        }
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        // 持有 fd 后核验最终对象本身（fstat，不是路径查询）。
        let meta = file
            .metadata()
            .map_err(|e| EvalError::custom(format!("backend-failed: stat opened {path}: {e}")))?;
        if !meta.is_file() {
            drop(file);
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is not a regular file"
            )));
        }
        Ok(file)
    }

    /// 无描述符级授权边界的平台：具名拒绝，不做路径预检式打开。
    #[cfg(not(unix))]
    fn open_authorized(&self, _path: &str, _mode: OpenMode) -> Result<std::fs::File, EvalError> {
        Err(EvalError::custom(
            "capability-denied: file streams need a descriptor-level authorization boundary (Unix); \
             this platform has no equivalent handle constraint, so the ADR-091 stream face is refused",
        ))
    }
    /// 递归删除已解析路径。每一层都重新走授权边界，symlink 拒绝而
    /// 不是跟随（unix_stat / check_not_symlink 的类型化拒绝）。
    fn remove_resolved(&self, resolved: &Path, recursive: bool) -> Result<bool, EvalError> {
        let entry = self.authority.entry(resolved, true, false)?;
        if entry.is_root() {
            return Err(EvalError::custom(
                "invalid-input: cannot remove the mount root",
            ));
        }
        let Some(stat) = entry.metadata()? else {
            return Ok(false);
        };
        if stat.kind == EntryKind::Directory {
            let children = self.authority.list(resolved)?;
            if !children.is_empty() && !recursive {
                return Err(EvalError::custom(format!(
                    "invalid-input: {} is not empty; pass recursive to remove it",
                    resolved.display()
                )));
            }
            for name in children {
                self.remove_resolved(&resolved.join(name), true)?;
            }
        }
        entry.remove(false)?;
        Ok(true)
    }
}

impl IoHost for AuthorityIoHost {
    fn print(&self, _msg: &str) -> Result<(), EvalError> {
        Err(EvalError::custom(
            "binding host serves files only; streams are never routed through a mount",
        ))
    }

    fn println(&self, _msg: &str) -> Result<(), EvalError> {
        Err(EvalError::custom(
            "binding host serves files only; streams are never routed through a mount",
        ))
    }

    fn read_line(&self) -> Result<String, EvalError> {
        Err(EvalError::custom(
            "binding host serves files only; streams are never routed through a mount",
        ))
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        Err(EvalError::custom(
            "binding host serves files only; the mount point is the only namespace",
        ))
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        let bytes = self.read_file_bytes(path)?;
        String::from_utf8(bytes).map_err(|_| EvalError::encoding_error(path))
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.write_file_bytes(path, data.as_bytes())
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self
            .entry_stat(path)
            .map(|stat| stat.is_some())
            .unwrap_or(false))
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        let resolved = self.resolve(path)?;
        let canonical = self.authority.canonical(&resolved)?;
        Ok(canonical.to_string_lossy().into_owned())
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self
            .entry_stat(path)
            .flatten()
            .map(|stat| stat.kind == EntryKind::Directory)
            .unwrap_or(false))
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        let resolved = self.resolve(path)?;
        self.authority.read(&resolved)
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        let resolved = self.resolve(path)?;
        // 原子写入：临时文件 + renameat 提交，与 host/write-atomic 同一
        // 纪律；父目录按授权边界创建。
        self.authority.write_atomic(&resolved, data)
    }

    // ── ADR-091 FS 面 ────────────────────────────────────────────────

    fn open_file(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        let writable = !matches!(mode, OpenMode::Read);
        let file = self.open_authorized(path, mode)?;
        Ok(Arc::new(AuthorityStream {
            file: parking_lot::Mutex::new(Some(file)),
            path: path.to_string(),
            writable,
        }))
    }

    fn stat_path(&self, path: &str) -> Result<EntryMeta, EvalError> {
        let resolved = self.resolve(path)?;
        let entry = self.authority.entry(&resolved, false, false)?;
        let Some(stat) = entry.metadata()? else {
            return Err(EvalError::custom(format!(
                "artifact-unavailable: stat: {path}"
            )));
        };
        Ok(EntryMeta {
            kind: match stat.kind {
                EntryKind::File => HostEntryKind::File,
                EntryKind::Directory => HostEntryKind::Directory,
                EntryKind::Other => HostEntryKind::Other,
            },
            size: stat.size.max(0) as u64,
            // 写权限是能力边界在每次写调用时的决定，不是文件模式位：
            // 绑定宿主不假装提供 readonly 元数据。
            readonly: false,
            modified_ms: stat.modified_ms,
        })
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>, EvalError> {
        let resolved = self.resolve(path)?;
        self.authority.list(&resolved)
    }

    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        let resolved = self.resolve(path)?;
        if !recursive {
            // 非递归：父目录必须已经存在且可经授权边界到达；
            // `Authority::mkdir` 只在递归时按 create_parents 补父目录。
            if let Some(parent) = resolved.parent() {
                self.authority.entry(parent, false, false)?;
            }
        }
        self.authority.mkdir(&resolved)
    }

    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        let resolved = self.resolve(path)?;
        if !self.remove_resolved(&resolved, recursive)? {
            return Err(EvalError::custom(format!(
                "artifact-unavailable: remove: {path}"
            )));
        }
        Ok(())
    }

    fn rename_path(&self, from: &str, to: &str) -> Result<(), EvalError> {
        // 两端各自重新走授权边界（entry(write) 内含根覆盖、symlink
        // 与存在性复核），然后才是 renameat 本身。
        let from_resolved = self.resolve(from)?;
        let to_resolved = self.resolve(to)?;
        self.authority.rename(&from_resolved, &to_resolved)
    }

    fn write_file_bytes_atomic(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        let resolved = self.resolve(path)?;
        // 临时文件落在目标同目录、fsync 后 renameat 提交：rename 即
        // 唯一提交点，失败即清理临时文件且原文件从未被写打开。
        self.authority.write_atomic(&resolved, data)
    }
}

/// 把授权目录适配为外部挂载（ADR-046）。写根优先收集：嵌套在写根内的
/// 读根不再单独挂载（写根挂载已覆盖其读访问），同一根的多重拼写只在
/// 最外层保留一份。所有挂载共享同一个 [`Authority`]——授予范围由
/// HostPolicy 决定一次，读/写区分由能力边界在每次调用时执行。
pub fn external_mounts(policy: &HostPolicy) -> Result<Vec<ExternalMount>, EvalError> {
    let policy = policy.clone().canonicalized()?;
    let authority = Arc::new(Authority::capture(&policy)?);
    // Collect every granted root once, shortest spelling first, then keep
    // only the outermost one: a root nested inside an already chosen root
    // is covered by that mount (the shared Authority still enforces the
    // read/write distinction per call), and keeping both would make the
    // VFS reject the set as overlapping. The order matters: the write
    // roots used to be visited before the read roots, so a read root that
    // CONTAINED a write root (the CLI's --app-root over --app-root-dir)
    // produced two mounts and an error.
    let mut roots: Vec<&Path> = policy
        .write_roots
        .iter()
        .chain(policy.read_roots.iter())
        .map(PathBuf::as_path)
        .collect();
    roots.sort_by_key(|root| root.as_os_str().len());
    let mut chosen: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !chosen.iter().any(|prior| root.starts_with(prior)) {
            chosen.push(root.to_path_buf());
        }
    }
    Ok(chosen
        .into_iter()
        .map(|base| ExternalMount {
            mount_point: base.to_string_lossy().into_owned(),
            host: Arc::new(AuthorityIoHost {
                authority: Arc::clone(&authority),
                base: base.clone(),
            }),
        })
        .collect())
}

/// A standalone authorized file host over one granted root (ADR-091 §3
/// for launchers that mount no VFS, e.g. the CLI script run): the same
/// `Authority` openat descriptor boundary as [`external_mounts`], bound
/// at `root`. Paths are root-relative (`out.txt`, `sub/out.txt`);
/// absolute spellings and parent traversals are typed refusals in the
/// `capability-denied` class — they name objects outside the granted
/// root, and the mount namespace IS the granted root. The root is
/// canonicalized once at capture, so symlink and race behavior match
/// the mount path.
///
/// Streams (print/stdin/cwd) are not file bindings; compose this host
/// under a stream host instead of running it bare.
pub fn authority_file_host(root: &Path) -> Result<Arc<dyn IoHost>, EvalError> {
    let policy = HostPolicy {
        read_roots: vec![root.to_path_buf()],
        write_roots: vec![root.to_path_buf()],
        ..HostPolicy::default()
    };
    let authority = Arc::new(Authority::capture(&policy)?);
    Ok(Arc::new(AuthorityIoHost {
        authority,
        // The same canonical spelling the captured Authority granted —
        // `external_mounts` binds mount points from the canonicalized
        // policy too, never the caller's raw spelling.
        base: policy.write_roots[0].clone(),
    }))
}
