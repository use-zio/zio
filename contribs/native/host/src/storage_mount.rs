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
use zio_core::io::IoHost;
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

impl AuthorityIoHost {
    /// 把剥离后的相对路径解析到 base 之下。绑定宿主不猜路径：绝对
    /// 形式与父遍历都是绑定层的类型化拒绝。
    fn resolve(&self, path: &str) -> Result<PathBuf, EvalError> {
        if path.is_empty() {
            return Ok(self.base.clone());
        }
        if path.starts_with('/') {
            return Err(EvalError::custom(format!(
                "invalid-input: binding host path {path:?} must be relative to the mount point"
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
}

/// 把授权目录适配为外部挂载（ADR-046）。写根优先收集：嵌套在写根内的
/// 读根不再单独挂载（写根挂载已覆盖其读访问），同一根的多重拼写只在
/// 最外层保留一份。所有挂载共享同一个 [`Authority`]——授予范围由
/// HostPolicy 决定一次，读/写区分由能力边界在每次调用时执行。
pub fn external_mounts(policy: &HostPolicy) -> Result<Vec<ExternalMount>, EvalError> {
    let policy = policy.clone().canonicalized()?;
    let authority = Arc::new(Authority::capture(&policy)?);
    let mut chosen: Vec<PathBuf> = Vec::new();
    let consider = |root: &Path, chosen: &mut Vec<PathBuf>| {
        if !chosen.iter().any(|prior| root.starts_with(prior)) {
            chosen.push(root.to_path_buf());
        }
    };
    for root in &policy.write_roots {
        consider(root, &mut chosen);
    }
    for root in &policy.read_roots {
        consider(root, &mut chosen);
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
