//! P3 外部环境提供者（ADR-046 外部环境契约）。声明不是授权：镜像里的
//! 契约条目只声明需要什么；本模块把镜像外的部署绑定（bindings）落到
//! 真实资源上——环境变量白名单注入、资源包安全挂载、不透明 secret
//! 句柄、数据库连接目标。授权边界全部来自 [`HostPolicy`]：环境变量
//! 必须在启动器授予的白名单里，文件资源必须在授予的读根内；provider
//! 不自行扩大任何 grant。
//!
//! 错误分类（fail-closed，验收要求各类错误可区分）：
//!
//! - `missing-required-resource:` — 绑定指向的资源不存在（必需缺失即失败）
//! - `capability-denied:` — 资源存在但启动器未授予（env 白名单 / 读根）
//! - `invalid-input:` — 契约/绑定形状错误、类型不符、不支持的形式
//! - `artifact-unavailable:` — 资源存在但读不到（IO 错误、非 UTF-8 secret 文件）
//! - `archive-verification-failed:` — 摘要不符 / 超 :max-bytes / 格式
//!   不符 / 解包防线拒绝（全部 fail-closed）
//! - `connection-failed:` / `schema-incompatible:` / `missing-dataset:` /
//!   `snapshot-mismatch:` — 数据库四类状态错误（见 [`database`]）
//!
//! 日志与错误文案纪律：env 值、secret 明文、连接串凭据一律不出现；
//! 摘要、逻辑资源 id、路径类安全标识可以出现。

pub mod database;

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use zio_core::archive_tar::{extract_tar_gz, GZIP_MAGIC, TarLimits};
use zio_core::bindings::Binding;
use zio_core::error::EvalError;
use zio_core::gc::{Gc, Trace};
use zio_core::io::IoHost;
use zio_core::value::{ObjectCell, Value};
use zio_core::vfs::{normalize_vfs_path, ExternalMount};
use zio_core::zos::object::{Class, ObjectFlags, ObjectHeader, ZosObject};
use zio_core::image::zioge::{ExternalEntry, ExternalKind};

use crate::HostPolicy;
use database::DatabaseTarget;

// ── Secret 句柄 ──────────────────────────────────────────────────
//
// 不透明、不可序列化、不可打印的资源句柄（ADR-046 决定 5）。实现沿
// 仓库先例（wasm.rs 的 ForeignJs）：宿主侧 ZosObject 变体，P1 冻结的
// 镜像编码器对未知 ZOS 对象类型带对象路径类型化拒绝——句柄进入
// zioge save 即被拒绝，路径正确，P1 稳定面零改动。Display/Debug 只出
// 安全标识 `#<secret {id}>`；明文只存在句柄内部，语言代码拿不到（
// ObjectCell 的内容不可从语言侧访问），宿主消费方经
// [`SecretHandle::from_value`] 显式取用。

static NEXT_SECRET_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// 每次解析一个 archive 资源分配独立的 staging 目录：同进程再次解析
/// 同名资源不得触碰前一次的挂载内容。
static NEXT_ARCHIVE_STAGING: AtomicU64 = AtomicU64::new(1);

pub struct SecretHandle {
    header: ObjectHeader,
    /// 逻辑资源 id（契约 :id）——安全标识。
    id: String,
    /// 来源的安全描述（如 `env DB_URL`、`file /run/secrets/key`）。
    origin: String,
    /// 明文。除显式提取外不落任何 Display/Debug/错误路径。
    plaintext: String,
}

impl SecretHandle {
    /// 构造一个句柄。类名按句柄构造（`secret {id}`），使 `Value`
    /// 的 Display 恰为 `#<secret {id}>`；类不注册进任何 class registry。
    pub fn new(id: &str, origin: &str, plaintext: String) -> Self {
        let class_name = format!("secret {id}");
        let class = Gc::new(Class {
            name: class_name.clone(),
            superclasses: Vec::new(),
            slots: Vec::new(),
            cpl: vec![class_name],
        });
        SecretHandle {
            header: ObjectHeader {
                class,
                flags: ObjectFlags::NONE,
                identity: Some(NEXT_SECRET_IDENTITY.fetch_add(1, Ordering::Relaxed)),
            },
            id: id.to_string(),
            origin: origin.to_string(),
            plaintext,
        }
    }

    /// 安全标识：逻辑 id。
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 来源的安全描述（不含明文）。
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// 显式明文提取（ADR-046: 明文提取须显式授权并标明风险）。这是
    /// 宿主侧 API——语言代码无法触达；调用方对明文的去向负责。
    pub fn plaintext(&self) -> &str {
        &self.plaintext
    }

    /// 从一个 Value 里取回句柄。不是句柄的值返回 None。
    pub fn from_value(value: &Value) -> Option<&SecretHandle> {
        match value {
            Value::Object(cell) => cell.inner().as_any().downcast_ref::<SecretHandle>(),
            _ => None,
        }
    }
}

impl std::fmt::Debug for SecretHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#<secret {}>", self.id)
    }
}

impl std::fmt::Display for SecretHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#<secret {}>", self.id)
    }
}

impl ZosObject for SecretHandle {
    fn header(&self) -> &ObjectHeader {
        &self.header
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn clone_box(&self) -> Box<dyn ZosObject> {
        Box::new(SecretHandle {
            header: ObjectHeader {
                class: self.header.class.clone(),
                flags: self.header.flags,
                identity: self.header.identity,
            },
            id: self.id.clone(),
            origin: self.origin.clone(),
            plaintext: self.plaintext.clone(),
        })
    }

    fn trace(&self, visit: &mut dyn FnMut(usize)) {
        // 句柄内唯一的 Gc 边是类；明文是普通 String，不入堆。
        self.header.class.trace(visit);
    }
}

// ── 解析结果 ─────────────────────────────────────────────────────

/// 一次成功绑定解析的结果。env 值、secret 句柄、archive 挂载与数据
/// 库目标各占一类，消费者按资源类型组装。
pub enum Resolved {
    /// 环境变量注入值（按契约 :type 强制类型；非敏感绑定）。
    Env(EnvValue),
    /// 不透明 secret 句柄（secret kind，或标记 secret:true 的 env 绑定）。
    Secret(Value),
    /// 已解包并校验的只读挂载（archive kind）。
    Archive(PreparedArchive),
    /// 已验证的数据库连接目标（database kind）。
    Database(DatabaseTarget),
}

pub struct EnvValue {
    pub id: String,
    /// 注入的变量名（契约 :name）。
    pub name: String,
    pub value: Value,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 调试面同样守纪律：数据库连接目标不打印（连接串敏感），
        // secret 走句柄自身的安全标识。
        match self {
            Resolved::Env(value) => f
                .debug_struct("Env")
                .field("id", &value.id)
                .field("name", &value.name)
                .field("value", &value.value)
                .finish(),
            Resolved::Secret(value) => f.debug_tuple("Secret").field(value).finish(),
            Resolved::Archive(prepared) => f
                .debug_struct("Archive")
                .field("id", &prepared.id)
                .field("mount_point", &prepared.mount_point().to_string())
                .finish(),
            Resolved::Database(target) => f
                .debug_struct("Database")
                .field("id", &target.id)
                .field("driver", &target.driver.as_str())
                .finish_non_exhaustive(),
        }
    }
}

/// 已解包的 archive 资源：挂载点来自契约 `:mount-point`（已 NFC 归一），
/// 绑定宿主是只读目录服务。staging 目录由 [`PreparedArchive`] 与挂载
/// 宿主共享；最后一份引用释放时清理（关闭即清理，不残留临时目录）。
pub struct PreparedArchive {
    pub id: String,
    pub mount: ExternalMount,
    staging: Arc<StagingDir>,
}

impl PreparedArchive {
    /// 归一后的挂载点。
    pub fn mount_point(&self) -> &str {
        &self.mount.mount_point
    }

    /// 显式清理 staging 目录（挂载宿主还活着时也可调用；目录删除后
    /// 绑定宿主的读取会以不存在失败——关闭语义的一部分）。
    pub fn remove(&self) {
        self.staging.remove();
    }
}

struct StagingDir(PathBuf);

impl StagingDir {
    fn remove(&self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        self.remove();
    }
}

// ── 解析器 ───────────────────────────────────────────────────────

/// 外部资源解析器。授权面在构造时从 [`HostPolicy`] 冻结：环境变量
/// 白名单（与 `host/getenv` 同一面）与授予的读根（构造即规范化，
/// 与 `install` 的授予根处理一致——非目录授予根是构造期错误）。
pub struct ExternalResolver {
    environment: BTreeSet<String>,
    read_roots: Vec<PathBuf>,
}

impl ExternalResolver {
    pub fn new(policy: &HostPolicy) -> Result<Self, EvalError> {
        let policy = policy.clone().canonicalized()?;
        Ok(ExternalResolver {
            environment: policy.environment.clone(),
            read_roots: policy.read_roots,
        })
    }

    /// 环境变量是否在授予的白名单里。
    pub fn env_granted(&self, name: &str) -> bool {
        self.environment.contains(name)
    }

    /// 解析一个契约条目 × 绑定。形状错误在 bind 时即拒绝（不接触资源）；
    /// 资源缺失按 `missing-required-resource` 类型化失败（带逻辑 id，
    /// 不带值）；授权不足按 `capability-denied`。
    pub fn resolve(
        &self,
        entry: &ExternalEntry,
        binding: &Binding,
        what: &str,
    ) -> Result<Resolved, EvalError> {
        match entry.kind {
            ExternalKind::Env => self.resolve_env(entry, binding, what),
            ExternalKind::Archive => self.resolve_archive(entry, binding, what),
            ExternalKind::Secret => self.resolve_secret(entry, binding, what),
            ExternalKind::Database => {
                let target = database::bind_database(entry, binding, what)?;
                Ok(Resolved::Database(target))
            }
            ExternalKind::PublicKey => Err(EvalError::custom(format!(
                "invalid-input: external resource {:?}: public-key provider is not delivered in this slice; \
                 the contract kind is frozen but no provider backs it yet",
                entry.id
            ))),
        }
    }

    // ── env ──────────────────────────────────────────────────────

    fn resolve_env(
        &self,
        entry: &ExternalEntry,
        binding: &Binding,
        what: &str,
    ) -> Result<Resolved, EvalError> {
        let path = format!("{what}: external resource {:?}", entry.id);
        if binding.provider != zio_core::bindings::Provider::Env {
            return Err(EvalError::custom(format!(
                "{path}: binding provider {:?} does not serve env resources",
                binding.provider.as_str()
            )));
        }
        // 声明不是授权：变量名必须在启动器授予的白名单里。
        if !self.env_granted(&binding.reference) {
            return Err(EvalError::custom(format!(
                "capability-denied: {path}: environment {} is not granted",
                binding.reference
            )));
        }
        let raw = match std::env::var(&binding.reference) {
            Ok(value) => value,
            Err(std::env::VarError::NotPresent) => {
                return Err(EvalError::custom(format!(
                    "missing-required-resource: {path}: environment {} is not set",
                    binding.reference
                )));
            }
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(EvalError::custom(format!(
                    "invalid-input: {path}: environment {} is not valid UTF-8",
                    binding.reference
                )));
            }
        };
        // 敏感变量按 secret 处理（zioge.org env 行）：不透明句柄，
        // 不可打印、不可序列化；:type 对 secret 变量无意义（secret 是
        // 文本）。
        if binding.secret {
            return Ok(Resolved::Secret(Value::Object(Gc::new(ObjectCell::new(
                Box::new(SecretHandle::new(
                    &entry.id,
                    &format!("env {}", binding.reference),
                    raw,
                )),
            )))));
        }
        let name = entry
            .str_field("name")
            .ok_or_else(|| {
                EvalError::custom(format!(
                    "invalid-input: {path}: env contract requires :name"
                ))
            })?
            .to_string();
        let declared = entry.str_field("type").unwrap_or("string");
        let value = match declared {
            "string" => Value::String(raw),
            "integer" => match raw.parse::<i64>() {
                Ok(number) => Value::Integer(number),
                Err(_) => {
                    return Err(EvalError::custom(format!(
                        "invalid-input: {path}: environment {} is not an integer ({})",
                        binding.reference, declared
                    )));
                }
            },
            "boolean" => match raw.as_str() {
                "true" | "1" => Value::Boolean(true),
                "false" | "0" => Value::Boolean(false),
                _ => {
                    return Err(EvalError::custom(format!(
                        "invalid-input: {path}: environment {} is not a boolean ({})",
                        binding.reference, declared
                    )));
                }
            },
            other => {
                return Err(EvalError::custom(format!(
                    "invalid-input: {path}: unsupported :type {other:?} (allowed: string, integer, boolean)"
                )));
            }
        };
        Ok(Resolved::Env(EnvValue {
            id: entry.id.clone(),
            name,
            value,
        }))
    }

    // ── secret ───────────────────────────────────────────────────

    fn resolve_secret(
        &self,
        entry: &ExternalEntry,
        binding: &Binding,
        what: &str,
    ) -> Result<Resolved, EvalError> {
        let path = format!("{what}: external resource {:?}", entry.id);
        let plaintext = match binding.provider {
            zio_core::bindings::Provider::Env => {
                if !self.env_granted(&binding.reference) {
                    return Err(EvalError::custom(format!(
                        "capability-denied: {path}: environment {} is not granted",
                        binding.reference
                    )));
                }
                match std::env::var(&binding.reference) {
                    Ok(value) => value,
                    Err(std::env::VarError::NotPresent) => {
                        return Err(EvalError::custom(format!(
                            "missing-required-resource: {path}: environment {} is not set",
                            binding.reference
                        )));
                    }
                    Err(std::env::VarError::NotUnicode(_)) => {
                        return Err(EvalError::custom(format!(
                            "invalid-input: {path}: environment {} is not valid UTF-8",
                            binding.reference
                        )));
                    }
                }
            }
            zio_core::bindings::Provider::File => {
                let granted = self.granted_read_path(Path::new(&binding.reference), &path)?;
                read_secret_file(&granted, &path)?
            }
            other => {
                return Err(EvalError::custom(format!(
                    "invalid-input: {path}: provider {:?} does not serve secrets (allowed: env, file)",
                    other.as_str()
                )));
            }
        };
        Ok(Resolved::Secret(Value::Object(Gc::new(ObjectCell::new(
            Box::new(SecretHandle::new(
                &entry.id,
                &format!("{} {}", binding.provider.as_str(), binding.reference),
                plaintext,
            )),
        )))))
    }

    // ── archive ──────────────────────────────────────────────────

    fn resolve_archive(
        &self,
        entry: &ExternalEntry,
        binding: &Binding,
        what: &str,
    ) -> Result<Resolved, EvalError> {
        let path = format!("{what}: external resource {:?}", entry.id);
        let id = &entry.id;
        if binding.provider != zio_core::bindings::Provider::File {
            return Err(EvalError::custom(format!(
                "invalid-input: {path}: binding provider {:?} does not serve archive resources",
                binding.provider.as_str()
            )));
        }
        // 契约字段在 bind 时补全校验：解析层只查形状，这里查完备性。
        let missing = |field: &str| {
            EvalError::custom(format!(
                "invalid-input: {path}: archive contract requires :{field}"
            ))
        };
        let sha256 = entry.str_field("sha256").ok_or_else(|| missing("sha256"))?;
        if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
            return Err(EvalError::custom(format!(
                "invalid-input: {path}: :sha256 must be 64 lowercase hex characters"
            )));
        }
        let max_bytes = entry.int_field("max-bytes").ok_or_else(|| missing("max-bytes"))?;
        if max_bytes <= 0 {
            return Err(EvalError::custom(format!(
                "invalid-input: {path}: :max-bytes must be positive"
            )));
        }
        let formats = entry
            .str_vec_field("formats")
            .filter(|formats| !formats.is_empty())
            .ok_or_else(|| missing("formats"))?;
        for format in &formats {
            if *format != "tar.gz" {
                return Err(EvalError::custom(format!(
                    "invalid-input: {path}: unsupported archive format {format:?} (delivered: \"tar.gz\")"
                )));
            }
        }
        let mount_point = entry.str_field("mount-point").ok_or_else(|| missing("mount-point"))?;
        let mount_point = normalize_vfs_path(mount_point).map_err(|error| {
            EvalError::custom(format!("invalid-input: {path}: :mount-point: {error}"))
        })?;
        if entry.bool_field("read-only") == Some(false) {
            return Err(EvalError::custom(format!(
                "invalid-input: {path}: archive resources mount read-only; :read-only false is not supported"
            )));
        }

        // 授权：归档文件必须在启动器授予的读根内。缺文件是
        // missing-required-resource（带逻辑 id），不是授权问题。
        let granted = self.granted_read_path(Path::new(&binding.reference), &path)?;

        // 存在性：缺文件是 missing-required-resource（带逻辑 id）。
        let metadata = match std::fs::metadata(&granted) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(EvalError::custom(format!(
                    "missing-required-resource: {path}: archive file {} does not exist",
                    binding.reference
                )));
            }
            Err(error) => {
                return Err(EvalError::custom(format!(
                    "artifact-unavailable: {path}: {}: {error}",
                    binding.reference
                )));
            }
        };
        if !metadata.is_file() {
            return Err(EvalError::custom(format!(
                "invalid-input: {path}: archive {} is not a regular file",
                binding.reference
            )));
        }

        // 格式：gzip magic。摘要与尺寸随后在流式读取中校验。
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
                "archive-verification-failed: {path}: file {} is not gzip (contract formats {:?})",
                binding.reference, formats
            )));
        }

        // 摘要：流式计算，不整文件进内存。
        let actual = {
            let mut file = std::fs::File::open(&granted).map_err(|error| {
                EvalError::custom(format!(
                    "artifact-unavailable: {path}: {}: {error}",
                    binding.reference
                ))
            })?;
            let mut hasher = Sha256::new();
            std::io::copy(&mut file, &mut hasher).map_err(|error| {
                EvalError::custom(format!(
                    "artifact-unavailable: {path}: {}: {error}",
                    binding.reference
                ))
            })?;
            format!("{:x}", hasher.finalize())
        };
        if actual != sha256 {
            return Err(EvalError::custom(format!(
                "archive-verification-failed: {path}: digest mismatch (contract {sha256}, actual {actual})"
            )));
        }

        // 安全解包：共享防线（与 zio pkg 缓存同一规则），总量上限即
        // 契约 :max-bytes。staging 目录名带唯一计数器（见
        // NEXT_ARCHIVE_STAGING），不与既有挂载互相清目录。
        let staging = std::env::temp_dir().join(format!(
            "zio-archive-{}-{}-{}",
            sanitize_id(id),
            std::process::id(),
            NEXT_ARCHIVE_STAGING.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).map_err(|error| {
            EvalError::custom(format!("backend-failed: {path}: staging: {error}"))
        })?;
        let staging = Arc::new(StagingDir(staging));
        let result = {
            let mut file = std::fs::File::open(&granted).map_err(|error| {
                EvalError::custom(format!(
                    "artifact-unavailable: {path}: {}: {error}",
                    binding.reference
                ))
            })?;
            extract_tar_gz(
                &mut file,
                &staging.0,
                &|_: &Path| Ok(()),
                &TarLimits {
                    max_total_bytes: max_bytes as u64,
                    ..TarLimits::default()
                },
                &path,
            )
        };
        if let Err(error) = result {
            staging.remove();
            return Err(EvalError::custom(format!(
                "archive-verification-failed: {path}: {error}"
            )));
        }

        Ok(Resolved::Archive(PreparedArchive {
            id: id.clone(),
            mount: ExternalMount {
                mount_point,
                host: Arc::new(ArchiveDirHost {
                    root: staging.0.clone(),
                    staging: Arc::clone(&staging),
                }),
            },
            staging,
        }))
    }

    /// 授权读路径：归一化到授予读根内（与 `HostPolicy::read_path` 同一
    /// 规则；provider 不自行扩大文件根）。文件不存在是
    /// `missing-required-resource`（绑定指向的资源缺席），读不到才
    /// 是 `artifact-unavailable`。
    fn granted_read_path(&self, path: &Path, what: &str) -> Result<PathBuf, EvalError> {
        let canonical = match path.canonicalize() {
            Ok(canonical) => canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(EvalError::custom(format!(
                    "missing-required-resource: {what}: bound file {} does not exist",
                    path.display()
                )));
            }
            Err(error) => {
                return Err(EvalError::custom(format!(
                    "artifact-unavailable: {what}: {}: {error}",
                    path.display()
                )));
            }
        };
        if self.read_roots.iter().any(|root| canonical.starts_with(root)) {
            Ok(canonical)
        } else {
            Err(EvalError::custom(format!(
                "capability-denied: read {}",
                path.display()
            )))
        }
    }
}

/// secret 文件读取：UTF-8、去掉结尾换行（受保护文件的常规落盘形式）。
/// 内容本身绝不进入错误路径。
fn read_secret_file(path: &Path, what: &str) -> Result<String, EvalError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(EvalError::custom(format!(
                "missing-required-resource: {what}: secret file {} does not exist",
                path.display()
            )));
        }
        Err(error) => {
            return Err(EvalError::custom(format!(
                "artifact-unavailable: {what}: {}: {error}",
                path.display()
            )));
        }
    };
    let mut text = String::from_utf8(bytes).map_err(|_| {
        EvalError::custom(format!(
            "invalid-input: {what}: secret file {} is not valid UTF-8",
            path.display()
        ))
    })?;
    while text.ends_with('\n') || text.ends_with('\r') {
        text.pop();
    }
    Ok(text)
}

/// 逻辑 id 只允许出现在临时目录名等安全位置；范围收敛到 [A-Za-z0-9._-]。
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

// ── archive 只读目录绑定宿主 ─────────────────────────────────────

/// 只读目录宿主：VfsHost 把挂载点下的路径剥掉前缀交给它；它只服务
/// root 内的相对路径，写入一律类型化只读拒绝（与镜像挂载同一错误族）。
/// staging 目录由共享的 [`StagingDir`];持有——挂载宿主活着，目录就在。
struct ArchiveDirHost {
    root: PathBuf,
    #[allow(dead_code)]
    staging: Arc<StagingDir>,
}

impl ArchiveDirHost {
    fn resolve(&self, path: &str) -> Result<PathBuf, EvalError> {
        if path.is_empty() {
            return Ok(self.root.clone());
        }
        if path.starts_with('/') {
            return Err(EvalError::custom(format!(
                "invalid-input: archive mount path {path:?} must be relative to the mount point"
            )));
        }
        let joined = self.root.join(path);
        if joined
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
        {
            return Err(EvalError::custom(format!(
                "capability-denied: archive mount path {path:?} carries a parent traversal"
            )));
        }
        Ok(joined)
    }

    fn stat(&self, path: &str) -> Result<Option<std::fs::Metadata>, EvalError> {
        match std::fs::metadata(self.resolve(path)?) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(EvalError::custom(format!(
                "backend-failed: archive mount: {error}"
            ))),
        }
    }
}

impl IoHost for ArchiveDirHost {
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

    fn write_file(&self, path: &str, _data: &str) -> Result<(), EvalError> {
        Err(EvalError::read_only_path(path))
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self.stat(path)?.is_some())
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        // 虚拟路径规则：与 workspace 基底一致，不发明宿主权威。
        if !path.starts_with('/') {
            return Err(EvalError::custom("virtual paths must be absolute"));
        }
        normalize_vfs_path(path)
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self
            .stat(path)?
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false))
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        let resolved = self.resolve(path)?;
        match std::fs::read(&resolved) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(EvalError::custom(
                format!("cannot read {path}: no such file in archive mount"),
            )),
            Err(error) => Err(EvalError::custom(format!(
                "backend-failed: archive mount: {error}"
            ))),
        }
    }

    fn write_file_bytes(&self, path: &str, _data: &[u8]) -> Result<(), EvalError> {
        Err(EvalError::read_only_path(path))
    }
}

// ── 契约字段共享助手（database.rs 也用） ──────────────────────────

/// 数据库标识符合法性：契约来自镜像数据，但最终拼进 SQL——只收
/// `[A-Za-z_][A-Za-z0-9_]*`，其余形状类型化拒绝（注入面 fail-closed）。
pub(crate) fn validate_sql_identifier(name: &str) -> Result<(), EvalError> {
    let ok = !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(EvalError::custom(format!(
            "invalid-input: {name:?} is not a plain SQL identifier"
        )))
    }
}
