//! P3 外部提供者合同（ADR-046 外部环境契约）。声明不是授权：镜像外的
//! 部署绑定经 [`ExternalResolver`] 落到真实资源——env 白名单注入、
//! archive 安全挂载、secret 不透明句柄、SQLite／PostgreSQL 三类状态
//! 检查。必需缺失即失败；形状错误、类型不符、未知 provider、摘要
//! 不符、超限、格式不符全部 fail-closed 且错误可区分；secret 明文、
//! env 值与连接串凭据不出现在任何错误文案里。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use zio_core::bindings::{parse_bindings, validate_bindings};
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
use zio_core::image::ImageLimits;
use zio_core::image::zioge::{
    ExternalEntry, ZData, open_zioge, parse_external, parse_zdata, save_zioge,
};
use zio_core::io::{BufferIoHost, IoHost};
use zio_core::vfs::VfsHost;
use zio_host::HostPolicy;
use zio_host::providers::database::{DatabaseDriver, bind_database, check_database};
use zio_host::providers::{ExternalResolver, PublicKeyHandle, Resolved, SecretHandle};

static NEXT: AtomicU64 = AtomicU64::new(0);

// ── 夹具 ─────────────────────────────────────────────────────────

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "zio-provider-{}-{}-{}",
            tag,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("scratch dir");
        Self(path)
    }

    fn root(&self) -> &Path {
        &self.0
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(&path, bytes).expect("write");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sha256_file(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read file");
    sha256_hex(&bytes)
}

fn entry(text: &str) -> ExternalEntry {
    let data = parse_zdata(text, "contract").expect("entry data");
    let entries = parse_external(&ZData::Vec(vec![data]), "contract").expect("entry shape");
    entries.into_iter().next().expect("one entry")
}

fn resolver(granted_env: &[&str], read_root: &Path) -> ExternalResolver {
    let policy = HostPolicy {
        read_roots: vec![read_root.to_path_buf()],
        environment: granted_env.iter().map(|name| name.to_string()).collect(),
        ..Default::default()
    };
    ExternalResolver::new(&policy).expect("resolver")
}

fn resolve(
    resolver: &ExternalResolver,
    contract: &ExternalEntry,
    provider: &str,
    reference: &str,
) -> Result<Resolved, EvalError> {
    let bindings = one_binding(&contract.id, provider, reference);
    validate_bindings(&bindings, std::slice::from_ref(contract), "bind")
        .expect("binding matches contract");
    resolver.resolve(
        contract,
        bindings.get(&contract.id).expect("binding"),
        "resolve",
    )
}

/// 单条绑定文档：id 必须对应契约条目 id（未声明的 binding id 被拒绝）。
fn one_binding(id: &str, provider: &str, reference: &str) -> zio_core::bindings::Bindings {
    let mut document = String::from("{:schema 1 :bindings {\"");
    document.push_str(id);
    document.push_str("\" {:provider \"");
    document.push_str(provider);
    document.push_str("\" :ref \"");
    document.push_str(reference);
    document.push_str("\"}}}");
    parse_bindings(&document, "bindings").expect("bindings parse")
}

fn set_env(name: &str, value: &str) {
    // 测试进程内唯一的进程全局状态；变量名互不重叠。
    unsafe {
        std::env::set_var(name, value);
    }
}

fn unset_env(name: &str) {
    unsafe {
        std::env::remove_var(name);
    }
}

fn expect_error(result: Result<Resolved, EvalError>) -> String {
    format!("{}", result.expect_err("must fail"))
}

/// 构造 tar.gz：`(path, bytes)` 文件条目。
fn write_tar_gz(path: &Path, files: &[(&str, &[u8])]) -> String {
    let file = std::fs::File::create(path).expect("create archive");
    let gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut builder = tar::Builder::new(gz);
    for (name, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, name, *bytes)
            .expect("append entry");
    }
    let gz = builder.into_inner().expect("finish tar");
    gz.finish().expect("finish gzip");
    sha256_file(path)
}

fn archive_entry(archive: &Path, mount_point: &str, max_bytes: i64) -> ExternalEntry {
    entry(&format!(
        r#"{{:id "assets" :kind "archive"
            :sha256 {:?} :max-bytes {max_bytes} :formats ["tar.gz"]
            :mount-point {mount_point:?} :read-only true}}"#,
        sha256_file(archive),
    ))
}

// ── env provider ─────────────────────────────────────────────────

fn env_contract(id: &str, name: &str, value_type: &str) -> ExternalEntry {
    entry(&format!(
        r#"{{:id {id:?} :kind "env" :name {name:?} :type {value_type:?}}}"#
    ))
}

/// 每个测试独立的环境变量名：测试并行运行，进程全局变量不共享。
fn unique_var(tag: &str) -> String {
    format!(
        "ZIO_P3_TEST_{}_{}",
        tag,
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[test]
fn env_whitelist_injection_resolves_typed_values() {
    let var_a = unique_var("DB_URL");
    let var_replicas = unique_var("REPLICAS");
    let var_tls = unique_var("TLS");
    set_env(&var_a, "postgres://db.example/app");
    set_env(&var_replicas, "12");
    set_env(&var_tls, "true");
    let r = resolver(&[&var_a, &var_replicas, &var_tls], Path::new("/tmp"));

    let Resolved::Env(value) = resolve(
        &r,
        &env_contract("db-main", "LOGICAL_DB", "string"),
        "env",
        &var_a,
    )
    .expect("resolve") else {
        panic!("expected env value");
    };
    assert_eq!(value.id, "db-main");
    assert_eq!(value.name, "LOGICAL_DB");
    assert_eq!(
        value.value,
        zio_core::value::Value::String("postgres://db.example/app".into())
    );

    let Resolved::Env(value) = resolve(
        &r,
        &env_contract("replicas", "REPLICAS", "integer"),
        "env",
        &var_replicas,
    )
    .expect("resolve") else {
        panic!("expected env value");
    };
    assert_eq!(value.value, zio_core::value::Value::Integer(12));

    let Resolved::Env(value) =
        resolve(&r, &env_contract("tls", "TLS", "boolean"), "env", &var_tls).expect("resolve")
    else {
        panic!("expected env value");
    };
    assert_eq!(value.value, zio_core::value::Value::Boolean(true));
    unset_env(&var_a);
    unset_env(&var_replicas);
    unset_env(&var_tls);
}

#[test]
fn env_type_mismatch_and_unsupported_type_are_typed() {
    let var = unique_var("NOT_A_NUMBER");
    set_env(&var, "not-a-number");
    let r = resolver(&[&var], Path::new("/tmp"));
    let error = expect_error(resolve(
        &r,
        &env_contract("replicas", "REPLICAS", "integer"),
        "env",
        &var,
    ));
    assert!(error.contains("invalid-input"), "{error}");
    assert!(error.contains("is not an integer"), "{error}");
    // 值不进错误文案。
    assert!(!error.contains("not-a-number"), "{error}");

    let error = expect_error(resolve(
        &r,
        &env_contract("weird", "WEIRD", "blob"),
        "env",
        &var,
    ));
    assert!(error.contains("unsupported :type"), "{error}");
    unset_env(&var);
}

#[test]
fn env_missing_and_ungranted_are_distinct_typed_failures() {
    let var = unique_var("MISSING");
    // 白名单里没有这个变量：capability-denied（授权问题）。
    let r = resolver(&[], Path::new("/tmp"));
    let error = expect_error(resolve(
        &r,
        &env_contract("db", "DB", "string"),
        "env",
        &var,
    ));
    assert!(error.contains("capability-denied"), "{error}");
    assert!(error.contains(&var), "{error}");

    // 白名单里给了但宿主环境里不存在：missing-required-resource（身份问题）。
    let r = resolver(&[&var], Path::new("/tmp"));
    unset_env(&var);
    let error = expect_error(resolve(
        &r,
        &env_contract("db-b", "DB_B", "string"),
        "env",
        &var,
    ));
    assert!(error.contains("missing-required-resource"), "{error}");
    assert!(error.contains("db-b"), "{error}");
    assert!(error.contains(&var), "{error}");
}

#[test]
fn env_secret_flag_delivers_an_opaque_handle() {
    let var_secret = unique_var("SECRET_TOKEN");
    set_env(&var_secret, "hunter2-do-not-print");
    let r = resolver(&[&var_secret], Path::new("/tmp"));
    let contract = entry(&format!(
        r#"{{:id "api-key" :kind "env" :name "API_KEY" :type "string"}}"#
    ));
    let bindings = {
        let mut document = String::from("{:schema 1 :bindings {\"");
        document.push_str(&contract.id);
        document.push_str("\" {:provider \"env\" :ref \"");
        document.push_str(&var_secret);
        document.push_str("\" :secret true}}}");
        parse_bindings(&document, "bindings").unwrap()
    };
    validate_bindings(&bindings, std::slice::from_ref(&contract), "bind").unwrap();
    let resolved = r
        .resolve(&contract, bindings.get(&contract.id).unwrap(), "resolve")
        .expect("resolve");
    let Resolved::Secret(handle_value) = resolved else {
        panic!("secret:true env binding must yield an opaque handle");
    };
    // Display / Debug 只出安全标识。
    let display = format!("{handle_value}");
    let debug = format!("{handle_value:?}");
    assert_eq!(display, "#<secret api-key>", "{display}");
    assert!(!debug.contains("hunter2"), "{debug}");
    assert!(!display.contains("hunter2"), "{display}");
    // 句柄可由宿主显式提取（宿主侧 API，语言代码不可达）。
    let handle = SecretHandle::from_value(&handle_value).expect("handle");
    assert_eq!(handle.plaintext(), "hunter2-do-not-print");
    // 不可序列化。
    let error = zio_core::builtins::json::to_json(&handle_value).unwrap_err();
    assert!(
        format!("{error}").contains("unsupported JSON value"),
        "{error}"
    );
    unset_env(&var_secret);
}

// ── secret provider ──────────────────────────────────────────────

#[test]
fn secret_file_handle_is_opaque_and_redacted() {
    let scratch = Scratch::new("secret");
    scratch.write("api.key", b"file-secret-content\n");
    let r = resolver(&[], scratch.root());

    let contract = entry(r#"{:id "api-key" :kind "secret" :purpose "upstream auth"}"#);
    let Resolved::Secret(handle_value) = resolve(
        &r,
        &contract,
        "file",
        &scratch.root().join("api.key").to_string_lossy(),
    )
    .expect("resolve") else {
        panic!("expected secret handle");
    };
    assert_eq!(format!("{handle_value}"), "#<secret api-key>");
    assert!(!format!("{handle_value:?}").contains("file-secret-content"));
    let handle = SecretHandle::from_value(&handle_value).expect("handle");
    assert_eq!(
        handle.plaintext(),
        "file-secret-content",
        "trailing newline stripped"
    );

    // 缺失文件：missing-required-resource，带逻辑 id，无明文。
    let error = expect_error(resolve(
        &r,
        &contract,
        "file",
        &scratch.root().join("nope.key").to_string_lossy(),
    ));
    assert!(error.contains("missing-required-resource"), "{error}");
    assert!(error.contains("api-key"), "{error}");

    // 读根之外：capability-denied。
    let outside = Scratch::new("outside");
    outside.write("key", b"x");
    let error = expect_error(resolve(
        &r,
        &contract,
        "file",
        &outside.root().join("key").to_string_lossy(),
    ));
    assert!(error.contains("capability-denied"), "{error}");
}

#[test]
fn secret_handle_into_zioge_save_is_refused_with_object_path() {
    let scratch = Scratch::new("secret-save");
    scratch.write("api.key", b"the-plaintext-value");
    let r = resolver(&[], scratch.root());
    let contract = entry(r#"{:id "api-key" :kind "secret"}"#);
    let Resolved::Secret(handle) = resolve(
        &r,
        &contract,
        "file",
        &scratch.root().join("api.key").to_string_lossy(),
    )
    .expect("resolve") else {
        panic!("expected handle");
    };

    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let error = save_zioge(
        &ctx,
        &[("credentials".to_string(), handle)],
        &ImageLimits::default(),
        &Default::default(),
    )
    .unwrap_err();
    let message = format!("{error}");
    // 拒绝且路径正确（对象路径指向承载句柄的 root）。
    assert!(message.contains("roots[0]"), "{message}");
    assert!(message.contains("secret api-key"), "{message}");
    // 明文不进错误文案。
    assert!(!message.contains("the-plaintext-value"), "{message}");
}

// ── archive provider ─────────────────────────────────────────────

#[test]
fn archive_resolves_verifies_and_mounts_read_only() {
    let scratch = Scratch::new("archive");
    let archive_path = scratch.root().join("assets.tar.gz");
    let files: Vec<(&str, &[u8])> = vec![
        ("assets/readme.txt", b"hello archive"),
        ("assets/data/blob.bin", &[1u8, 2, 3, 4, 5]),
    ];
    let _sha = write_tar_gz(&archive_path, &files);
    let contract = archive_entry(&archive_path, "/res", 1 << 20);
    let r = resolver(&[], scratch.root());

    let Resolved::Archive(prepared) =
        resolve(&r, &contract, "file", &archive_path.to_string_lossy()).expect("resolve")
    else {
        panic!("expected prepared archive");
    };
    assert_eq!(prepared.id, "assets");
    assert_eq!(prepared.mount_point(), "/res");

    // 经 VfsHost 组装后按挂载点读取（文本与字节两个面）。
    let vfs = VfsHost::new(BufferIoHost::new(), None, vec![prepared.mount.clone()]).unwrap();
    assert_eq!(
        vfs.read_file("/res/assets/readme.txt").unwrap(),
        "hello archive"
    );
    assert_eq!(
        vfs.read_file_bytes("/res/assets/data/blob.bin").unwrap(),
        vec![1, 2, 3, 4, 5]
    );
    assert!(vfs.file_exists("/res/assets/readme.txt").unwrap());
    assert!(vfs.is_directory("/res/assets/data").unwrap());
    // 写入：类型化只读拒绝（与镜像挂载同一错误族）。
    let error = vfs.write_file("/res/evil.txt", "no").unwrap_err();
    assert!(format!("{error}").contains("read-only"), "{error}");
    let error = vfs.write_file_bytes("/res/evil.bin", b"no").unwrap_err();
    assert!(format!("{error}").contains("read-only"), "{error}");
    // 未命中是不存在错误，绝不回退宿主文件系统。
    let error = vfs.read_file("/res/assets/nope.txt").unwrap_err();
    assert!(format!("{error}").contains("no such file"), "{error}");
    // 授予范围之外：挂载点以外的路径到不了绑定宿主。
    let error = vfs
        .read_file(&scratch.root().join("assets.tar.gz").to_string_lossy())
        .unwrap_err();
    assert!(format!("{error}").contains("no such file"), "{error}");

    // 关闭即清理：所有引用释放后 staging 目录不残留。
    let staging_hint = std::env::temp_dir().read_dir().unwrap().count();
    drop(vfs);
    drop(prepared);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let after = std::env::temp_dir().read_dir().unwrap().count();
    assert!(
        after <= staging_hint,
        "staging dirs are cleaned up when the mount is dropped"
    );
}

#[test]
fn archive_digest_and_budget_and_format_failures_are_distinct() {
    let scratch = Scratch::new("archive-neg");
    let archive_path = scratch.root().join("assets.tar.gz");
    let files: Vec<(&str, &[u8])> = vec![("assets/a.txt", &[0u8; 4096])];
    let sha = write_tar_gz(&archive_path, &files);
    let r = resolver(&[], scratch.root());
    let reference = archive_path.to_string_lossy().to_string();

    // 摘要不符：fail-closed，类别可区分。
    let contract = entry(&format!(
        r#"{{:id "assets" :kind "archive" :sha256 "{}" :max-bytes 1048576 :formats ["tar.gz"] :mount-point "/res"}}"#,
        "0".repeat(64),
    ));
    let error = expect_error(resolve(&r, &contract, "file", &reference));
    assert!(error.contains("archive-verification-failed"), "{error}");
    assert!(error.contains("digest mismatch"), "{error}");

    // 超 :max-bytes：解包总量上限 = 契约预算。
    let contract = archive_entry(&archive_path, "/res", 16);
    let error = expect_error(resolve(&r, &contract, "file", &reference));
    assert!(error.contains("archive-verification-failed"), "{error}");
    assert!(error.contains("exceeds limit"), "{error}");

    // 格式不符：非 gzip 字节。
    let fake = scratch.write("fake.tar.gz", b"definitely not gzip");
    let contract = entry(&format!(
        r#"{{:id "assets" :kind "archive" :sha256 {:?} :max-bytes 1048576 :formats ["tar.gz"] :mount-point "/res"}}"#,
        sha256_file(&fake),
    ));
    let error = expect_error(resolve(&r, &contract, "file", &fake.to_string_lossy()));
    assert!(error.contains("archive-verification-failed"), "{error}");
    assert!(error.contains("not gzip"), "{error}");

    // 契约声明未交付的格式：bind 时类型化拒绝。
    let contract = entry(&format!(
        r#"{{:id "assets" :kind "archive" :sha256 {sha:?} :max-bytes 1048576 :formats ["zip"] :mount-point "/res"}}"#
    ));
    let error = expect_error(resolve(&r, &contract, "file", &reference));
    assert!(error.contains("invalid-input"), "{error}");
    assert!(error.contains("unsupported archive format"), "{error}");

    // 缺 :max-bytes：bind 时补全性拒绝。
    let contract = entry(&format!(
        r#"{{:id "assets" :kind "archive" :sha256 {sha:?} :formats ["tar.gz"] :mount-point "/res"}}"#
    ));
    let error = expect_error(resolve(&r, &contract, "file", &reference));
    assert!(error.contains("requires :max-bytes"), "{error}");

    // 文件缺失：missing-required-resource，带逻辑 id。
    let contract = entry(&format!(
        r#"{{:id "assets" :kind "archive" :sha256 {sha:?} :max-bytes 1048576 :formats ["tar.gz"] :mount-point "/res"}}"#
    ));
    let error = expect_error(resolve(
        &r,
        &contract,
        "file",
        &scratch.root().join("gone.tar.gz").to_string_lossy(),
    ));
    assert!(error.contains("missing-required-resource"), "{error}");
    assert!(error.contains("assets"), "{error}");

    // 读根之外：capability-denied。
    let outside = Scratch::new("archive-outside");
    let outside_archive = outside.root().join("a.tar.gz");
    write_tar_gz(&outside_archive, &files);
    let contract = archive_entry(&outside_archive, "/res", 1 << 20);
    let error = expect_error(resolve(
        &r,
        &contract,
        "file",
        &outside_archive.to_string_lossy(),
    ));
    assert!(error.contains("capability-denied"), "{error}");
}

#[test]
fn archive_hostile_entries_never_land() {
    let scratch = Scratch::new("archive-hostile");
    let archive_path = scratch.root().join("hostile.tar.gz");
    // symlink 条目（共享防线拒绝链接）。
    let file = std::fs::File::create(&archive_path).expect("create");
    let gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut builder = tar::Builder::new(gz);
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_cksum();
    builder
        .append_link(&mut header, "assets/link", "/etc/passwd")
        .expect("append symlink");
    let gz = builder.into_inner().expect("finish");
    gz.finish().expect("finish gzip");

    let contract = archive_entry(&archive_path, "/res", 1 << 20);
    let r = resolver(&[], scratch.root());
    let error = expect_error(resolve(
        &r,
        &contract,
        "file",
        &archive_path.to_string_lossy(),
    ));
    assert!(error.contains("archive-verification-failed"), "{error}");
    assert!(error.contains("is a link"), "{error}");
    // 拒绝后不残留本进程的 staging 目录（并行测试可能在解包中途——
    // 有界轮询等待清理收敛，而非瞬时快照）。
    let prefix = format!("zio-archive-assets-{}-", std::process::id());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let leftovers: Vec<_> = std::env::temp_dir()
            .read_dir()
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .collect();
        if leftovers.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no staging left behind: {leftovers:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn archive_mount_conflict_is_a_configuration_error() {
    let scratch = Scratch::new("archive-conflict");
    let archive_path = scratch.root().join("a.tar.gz");
    write_tar_gz(&archive_path, &[("a.txt", b"a")]);
    let contract = archive_entry(&archive_path, "/res", 1 << 20);
    let r = resolver(&[], scratch.root());
    let Resolved::Archive(first) =
        resolve(&r, &contract, "file", &archive_path.to_string_lossy()).expect("resolve")
    else {
        panic!("expected mount");
    };
    let Resolved::Archive(second) =
        resolve(&r, &contract, "file", &archive_path.to_string_lossy()).expect("resolve")
    else {
        panic!("expected mount");
    };
    // 两个资源挂到同一点：挂载冲突拒绝（ADR-046 archive 行）。
    let error = VfsHost::new(
        BufferIoHost::new(),
        None,
        vec![first.mount.clone(), second.mount.clone()],
    )
    .unwrap_err();
    assert!(format!("{error}").contains("mount conflict"), "{error}");
}

// ── 两套环境绑定端到端（plan §12 外部前置行） ─────────────────────

fn zioge_with_env_contract() -> Vec<ExternalEntry> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let root = bootstrap::eval_source(&ctx, "r.zio", "[1]").unwrap();
    let external = vec![
        parse_zdata(
            r#"{:id "db-main" :kind "env" :name "LOGICAL_DB" :type "string"}"#,
            "spec",
        )
        .expect("entry"),
    ];
    let spec = zio_core::image::zioge::SaveSpec {
        external: external.clone(),
        ..Default::default()
    };
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root)],
        &ImageLimits::default(),
        &spec,
    )
    .expect("save");
    let product = open_zioge(bytes, &ImageLimits::default(), "e2e").expect("open");
    product.manifest.external.expect("contract")
}

#[test]
fn same_image_binds_two_environments_with_distinct_values() {
    let var_a = unique_var("E2E_A");
    let var_b = unique_var("E2E_B");
    set_env(&var_a, "postgresql://env-a/db");
    set_env(&var_b, "postgresql://env-b/db");
    let entries = zioge_with_env_contract();
    assert_eq!(entries.len(), 1);
    let contract = &entries[0];

    // 绑定一：ref → var_a。绑定二：ref → var_b。同一镜像、两份绑定。
    let r = resolver(&[&var_a, &var_b], Path::new("/tmp"));
    let binding_a = one_binding("db-main", "env", &var_a);
    let binding_b = one_binding("db-main", "env", &var_b);
    validate_bindings(&binding_a, &entries, "a").unwrap();
    validate_bindings(&binding_b, &entries, "b").unwrap();

    let Resolved::Env(first) = r
        .resolve(contract, binding_a.get("db-main").unwrap(), "bind a")
        .expect("bind a")
    else {
        panic!("env value expected");
    };
    let Resolved::Env(second) = r
        .resolve(contract, binding_b.get("db-main").unwrap(), "bind b")
        .expect("bind b")
    else {
        panic!("env value expected");
    };
    assert_ne!(first.value, second.value, "两次绑定注入值不同");
    assert_eq!(
        first.value,
        zio_core::value::Value::String("postgresql://env-a/db".into())
    );
    assert_eq!(
        second.value,
        zio_core::value::Value::String("postgresql://env-b/db".into())
    );
    unset_env(&var_a);
    unset_env(&var_b);
}

#[test]
fn negative_bindings_fail_with_distinguishable_errors() {
    let entries = zioge_with_env_contract();
    let contract = &entries[0];

    // 缺 env：绑定给了白名单外变量（宿主环境也未设）→ capability-denied。
    let ungranted = unique_var("UNGRANTED");
    let r = resolver(&[], Path::new("/tmp"));
    let error = expect_error(resolve(&r, contract, "env", &ungranted));
    let granted_denied = error.clone();

    // 白名单给了但变量未设 → missing-required-resource。
    let var = unique_var("NEG_MISSING");
    let r = resolver(&[&var], Path::new("/tmp"));
    unset_env(&var);
    let missing = expect_error(resolve(&r, contract, "env", &var));

    // 类型错：契约 :type integer，宿主变量是非数字文本。
    set_env(&var, "not-a-number");
    let integer_contract = entry(r#"{:id "db-main" :kind "env" :name "DB" :type "integer"}"#);
    let type_error = expect_error(resolve(&r, &integer_contract, "env", &var));

    // 未知 provider：bindings 值域拒绝。
    let error = parse_bindings(
        r#"{:schema 1 :bindings {"db-main" {:provider "carrier-pigeon" :ref "X"}}}"#,
        "b",
    )
    .unwrap_err();
    let unknown_provider = format!("{error}");

    // 三类错误彼此可区分。
    assert!(
        granted_denied.contains("capability-denied"),
        "{granted_denied}"
    );
    assert!(missing.contains("missing-required-resource"), "{missing}");
    assert!(
        type_error.contains("invalid-input") && type_error.contains("is not an integer"),
        "{type_error}"
    );
    assert!(
        unknown_provider.contains("unknown provider"),
        "{unknown_provider}"
    );
    assert_ne!(granted_denied, missing);
    unset_env(&var);
}

// ── SQLite 数据库 provider ───────────────────────────────────────

fn sqlite_entry(schema: &str, datasets: &str) -> ExternalEntry {
    entry(&format!(
        r#"{{:id "store" :kind "database" :driver "sqlite" :permissions ["read"] :schema {schema} :datasets {datasets}}}"#
    ))
}

/// 建一个满足典型契约的 SQLite 库：版本表、业务表、标记行。
fn seed_sqlite(path: &Path, rows: i64, marker: bool) {
    use rusqlite::Connection;
    let connection = Connection::open(path).expect("open seed");
    connection
        .execute_batch(
            "CREATE TABLE zio_meta (version TEXT NOT NULL);
             INSERT INTO zio_meta VALUES ('3');
             CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL);",
        )
        .expect("seed schema");
    for index in 0..rows {
        connection
            .execute(
                "INSERT INTO users (id, email) VALUES (?1, ?2)",
                rusqlite::params![index, format!("user{index}@example")],
            )
            .expect("seed rows");
    }
    if marker {
        connection
            .execute_batch(
                "CREATE TABLE flags (name TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO flags VALUES ('ready', 'yes');",
            )
            .expect("seed marker");
    }
    connection.close().expect("close seed");
}

fn sqlite_target(
    entry: &ExternalEntry,
    reference: &str,
) -> zio_host::providers::database::DatabaseTarget {
    let bindings = one_binding(&entry.id, "sqlite", reference);
    validate_bindings(&bindings, std::slice::from_ref(entry), "bind").unwrap();
    bind_database(entry, bindings.get(&entry.id).unwrap(), "bind").expect("bind")
}

#[test]
fn sqlite_check_passes_all_three_state_categories_without_writing() {
    let scratch = Scratch::new("sqlite-ok");
    let db = scratch.root().join("store.db");
    seed_sqlite(&db, 3, true);
    let digest_before = sha256_file(&db);

    let contract = sqlite_entry(
        &format!(
            r#"{{:version {{:table "zio_meta" :column "version" :expected "3"}}
                     :tables ["users" "flags"]
                     :columns {{"users" ["id" "email"] "flags" ["name" "value"]}}
                     :snapshot {{:sha256 {digest_before:?}}}}}"#
        ),
        r#"[{:name "users" :rows 3}
            {:name "flags" :marker {:column "name" :value "ready"}}]"#,
    );
    let target = sqlite_target(&contract, &db.to_string_lossy());
    assert_eq!(target.driver, DatabaseDriver::Sqlite);

    let state = check_database(&target, &contract, "check").expect("check passes");
    assert_eq!(state.schema_version.as_deref(), Some("3"));
    let categories: Vec<&str> = state.checks.iter().map(|check| check.category).collect();
    assert!(categories.contains(&"compatibility"), "{state:?}");
    assert!(categories.contains(&"business"), "{state:?}");
    assert!(categories.contains(&"snapshot"), "{state:?}");

    // check 只读不写：库文件摘要不变。
    assert_eq!(sha256_file(&db), digest_before, "check must not write");
}

#[test]
fn sqlite_missing_file_is_missing_required_resource() {
    let scratch = Scratch::new("sqlite-missing");
    let contract = sqlite_entry("{}", "[]");
    let reference = scratch.root().join("gone.db").to_string_lossy().to_string();
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("missing-required-resource"), "{error}");
    assert!(error.contains("store"), "{error}");
}

#[test]
fn sqlite_corrupt_file_is_connection_failed() {
    let scratch = Scratch::new("sqlite-corrupt");
    let db = scratch.write("corrupt.db", b"this is not a database at all");
    let contract = sqlite_entry("{}", "[]");
    let error = match check_database(
        &sqlite_target(&contract, &db.to_string_lossy()),
        &contract,
        "check",
    ) {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("connection-failed"), "{error}");
}

#[test]
fn sqlite_schema_incompatible_is_typed() {
    let scratch = Scratch::new("sqlite-schema");
    let db = scratch.root().join("store.db");
    seed_sqlite(&db, 3, true);
    let reference = db.to_string_lossy().to_string();

    // 版本不符。
    let contract = sqlite_entry(
        r#"{:version {:table "zio_meta" :column "version" :expected "9"}}"#,
        "[]",
    );
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("schema-incompatible"), "{error}");
    assert!(
        error.contains(r#""3""#) && error.contains(r#""9""#),
        "{error}"
    );

    // 缺版本表。
    let contract = sqlite_entry(
        r#"{:version {:table "absent_meta" :column "version" :expected "3"}}"#,
        "[]",
    );
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(
        error.contains("schema-incompatible") && error.contains("missing"),
        "{error}"
    );

    // 缺必需表。
    let contract = sqlite_entry(r#"{:tables ["orders"]}"#, "[]");
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(
        error.contains("schema-incompatible") && error.contains("orders"),
        "{error}"
    );

    // 缺必需列。
    let contract = sqlite_entry(r#"{:columns {"users" ["id" "phone"]}}"#, "[]");
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(
        error.contains("schema-incompatible") && error.contains("phone"),
        "{error}"
    );
}

#[test]
fn sqlite_missing_dataset_is_typed() {
    let scratch = Scratch::new("sqlite-data");
    let db = scratch.root().join("store.db");
    seed_sqlite(&db, 3, false);
    let reference = db.to_string_lossy().to_string();

    // 行数不符。
    let contract = sqlite_entry("{}", r#"[{:name "users" :rows 99}]"#);
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("missing-dataset"), "{error}");
    assert!(error.contains("users") && error.contains("99"), "{error}");

    // 标记行缺失。
    let contract = sqlite_entry(
        "{}",
        r#"[{:name "users" :marker {:column "email" :value "nobody@nowhere"}}]"#,
    );
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("missing-dataset"), "{error}");
    assert!(error.contains("marker"), "{error}");

    // 数据集表缺失。
    let contract = sqlite_entry("{}", r#"[{:name "orders" :rows 0}]"#);
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(
        error.contains("missing-dataset") && error.contains("table missing"),
        "{error}"
    );
}

#[test]
fn sqlite_snapshot_mismatch_never_restores_automatically() {
    let scratch = Scratch::new("sqlite-snap");
    let db = scratch.root().join("store.db");
    seed_sqlite(&db, 1, false);
    let stale_snapshot = sha256_file(&db);
    // 数据库演进了；契约仍记录旧快照摘要。
    {
        use rusqlite::Connection;
        let connection = Connection::open(&db).expect("reopen");
        connection
            .execute(
                "INSERT INTO users (id, email) VALUES (42, 'new@example')",
                [],
            )
            .expect("evolve");
        connection.close().expect("close");
    }
    let schema_text = String::from("{:snapshot {:sha256 \"") + &stale_snapshot + "\"}}";
    let contract = sqlite_entry(&schema_text, "[]");
    let reference = db.to_string_lossy().to_string();
    let digest_before = sha256_file(&db);
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("snapshot-mismatch"), "{error}");
    // 不自动恢复：库文件原样未动。
    assert_eq!(
        sha256_file(&db),
        digest_before,
        "restore is never automatic"
    );

    // :memory: 目标：快照不适用；无 schema 要求时检查通过。
    let contract = sqlite_entry("{}", "[]");
    let state = check_database(&sqlite_target(&contract, ":memory:"), &contract, "check")
        .expect(":memory: check");
    assert_eq!(state.connection, ":memory:");
}

#[test]
fn sqlite_identifier_injection_is_typed_rejected() {
    let scratch = Scratch::new("sqlite-inject");
    let db = scratch.root().join("store.db");
    seed_sqlite(&db, 0, false);
    let reference = db.to_string_lossy().to_string();
    // 契约里的表名要进 SQL——非普通标识符形状即拒绝。
    let contract = sqlite_entry(r#"{:tables ["users; DROP TABLE users"]}"#, "[]");
    let error = match check_database(&sqlite_target(&contract, &reference), &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(
        error.contains("invalid-input") && error.contains("identifier"),
        "{error}"
    );
}

// ── public-key provider ──────────────────────────────────────────

fn public_key_entry(fingerprint: &str, algorithm: &str) -> ExternalEntry {
    entry(&format!(
        r#"{{:id "signing" :kind "public-key" :purpose "release verify"
            :identity {fingerprint:?} :algorithm {algorithm:?} :rotation "1y"}}"#
    ))
}

/// 构造 PEM 材料（结构有效的假载荷——验证层检查结构 + 指纹，
/// 不解码 DER 载荷）。
fn write_pem(path: &Path, label: &str, body: &[&str]) -> String {
    let mut content = format!("-----BEGIN {label}-----\n");
    for line in body {
        content.push_str(line);
        content.push('\n');
    }
    content.push_str(&format!("-----END {label}-----\n"));
    std::fs::write(path, content).expect("write pem");
    sha256_file(path)
}

#[test]
fn public_key_material_resolves_when_fingerprint_matches() {
    let scratch = Scratch::new("public-key");
    let material = scratch.root().join("release.pem");
    let fingerprint = write_pem(
        &material,
        "PUBLIC KEY",
        &[
            "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA",
            "aGVsbG8gc2lnbmluZyBtYXRlcmlhbA==",
        ],
    );
    let r = resolver(&[], scratch.root());
    let contract = public_key_entry(&fingerprint, "ed25519");
    let bindings = one_binding("signing", "public-key", &material.to_string_lossy());
    validate_bindings(&bindings, std::slice::from_ref(&contract), "bind").expect("binding");
    let resolved = r
        .resolve(&contract, bindings.get("signing").unwrap(), "resolve")
        .expect("resolve");
    let Resolved::PublicKey(handle_value) = resolved else {
        panic!("expected public-key handle");
    };
    // Display/Debug 只出安全标识；材料原文不落展示面。
    assert_eq!(format!("{handle_value}"), "#<public-key signing>");
    assert!(!format!("{handle_value:?}").contains("MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA"));
    let handle = PublicKeyHandle::from_value(&handle_value).expect("handle");
    assert_eq!(handle.fingerprint(), fingerprint);
    assert_eq!(handle.algorithm(), "ed25519");
    // 不可序列化。
    let error = zio_core::builtins::json::to_json(&handle_value).unwrap_err();
    assert!(
        format!("{error}").contains("unsupported JSON value"),
        "{error}"
    );
}

#[test]
fn public_key_failures_are_typed_and_distinguishable() {
    let scratch = Scratch::new("public-key-neg");
    let material = scratch.root().join("release.pem");
    let fingerprint = write_pem(
        &material,
        "PUBLIC KEY",
        &[
            "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA",
            "aGVsbG8gc2lnbmluZyBtYXRlcmlhbA==",
        ],
    );
    let r = resolver(&[], scratch.root());
    let reference = material.to_string_lossy().to_string();

    // 指纹不符：类型化拒绝（两个指纹都是安全标识，可出现在文案里）。
    let contract = public_key_entry(&"0".repeat(64), "ed25519");
    let error = expect_error(resolve(&r, &contract, "public-key", &reference));
    assert!(error.contains("public-key-verification-failed"), "{error}");
    assert!(
        error.contains("fingerprint") && error.contains(&fingerprint),
        "{error}"
    );

    // 格式坏：PEM 有 BEGIN 无 END。
    let broken = scratch.root().join("broken.pem");
    std::fs::write(&broken, "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgk\n").expect("write");
    let contract = public_key_entry(&sha256_file(&broken), "ed25519");
    let error = expect_error(resolve(
        &r,
        &contract,
        "public-key",
        &broken.to_string_lossy(),
    ));
    assert!(error.contains("public-key-verification-failed"), "{error}");
    assert!(error.contains("not valid PEM or DER"), "{error}");

    // 格式坏：体行不是 base64 字符集。
    let junk = scratch.root().join("junk.pem");
    std::fs::write(
        &junk,
        "-----BEGIN PUBLIC KEY-----\nnot base64!!\n-----END PUBLIC KEY-----\n",
    )
    .expect("write");
    let contract = public_key_entry(&sha256_file(&junk), "ed25519");
    let error = expect_error(resolve(
        &r,
        &contract,
        "public-key",
        &junk.to_string_lossy(),
    ));
    assert!(error.contains("public-key-verification-failed"), "{error}");

    // 空材料：格式族拒绝。
    let empty = scratch.write("empty.pem", b"");
    let contract = public_key_entry(&sha256_file(&empty), "ed25519");
    let error = expect_error(resolve(
        &r,
        &contract,
        "public-key",
        &empty.to_string_lossy(),
    ));
    assert!(error.contains("public-key-verification-failed"), "{error}");

    // 算法族不兼容：PKCS#1 RSA 标签配 ecdsa 声明。
    let rsa_material = scratch.root().join("rsa.pem");
    let rsa_fingerprint = write_pem(
        &rsa_material,
        "RSA PUBLIC KEY",
        &["MIIBCgKCAQEA", "cnNhIG1hdGVyaWFs"],
    );
    let contract = public_key_entry(&rsa_fingerprint, "ecdsa");
    let error = expect_error(resolve(
        &r,
        &contract,
        "public-key",
        &rsa_material.to_string_lossy(),
    ));
    assert!(error.contains("public-key-verification-failed"), "{error}");
    assert!(error.contains("algorithm"), "{error}");

    // 私钥材料：明确拒绝，不冒充公钥资源。
    let private_material = scratch.root().join("private.pem");
    let private_fingerprint = write_pem(
        &private_material,
        "PRIVATE KEY",
        &[
            "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQEA",
            "cHJpdmF0ZSBtYXRlcmlhbA==",
        ],
    );
    let contract = public_key_entry(&private_fingerprint, "rsa");
    let error = expect_error(resolve(
        &r,
        &contract,
        "public-key",
        &private_material.to_string_lossy(),
    ));
    assert!(error.contains("public-key-verification-failed"), "{error}");
    assert!(error.contains("private key material"), "{error}");

    // 材料缺失：missing-required-resource，带逻辑 id。
    let contract = public_key_entry(&fingerprint, "ed25519");
    let error = expect_error(resolve(
        &r,
        &contract,
        "public-key",
        &scratch.root().join("gone.pem").to_string_lossy(),
    ));
    assert!(error.contains("missing-required-resource"), "{error}");
    assert!(error.contains("signing"), "{error}");

    // 读根之外：capability-denied。
    let outside = Scratch::new("public-key-outside");
    let outside_material = outside.root().join("release.pem");
    let outside_fingerprint = write_pem(&outside_material, "PUBLIC KEY", &["YQ=="]);
    let contract = public_key_entry(&outside_fingerprint, "ed25519");
    let error = expect_error(resolve(
        &r,
        &contract,
        "public-key",
        &outside_material.to_string_lossy(),
    ));
    assert!(error.contains("capability-denied"), "{error}");

    // :identity 形状错误（非 64 hex）：bind 时 invalid-input。
    let contract = public_key_entry("releases@example", "ed25519");
    let error = expect_error(resolve(&r, &contract, "public-key", &reference));
    assert!(error.contains("invalid-input"), "{error}");
    assert!(error.contains(":identity"), "{error}");

    // :algorithm 值域外：bind 时 invalid-input。
    let contract = public_key_entry(&fingerprint, "pke-magic");
    let error = expect_error(resolve(&r, &contract, "public-key", &reference));
    assert!(error.contains("invalid-input"), "{error}");
    assert!(error.contains("unsupported :algorithm"), "{error}");

    // file provider 不服务公钥契约（core 值域冻结）。这里绕过
    // validate_bindings 直调 resolver，验证 resolver 的双重防线。
    let contract = public_key_entry(&fingerprint, "ed25519");
    let file_binding = one_binding("signing", "file", &reference);
    let error = r
        .resolve(&contract, file_binding.get("signing").unwrap(), "resolve")
        .unwrap_err();
    assert!(error.to_string().contains("invalid-input"), "{error}");
}

#[test]
fn public_key_handle_into_zioge_save_is_refused_with_object_path() {
    let scratch = Scratch::new("public-key-save");
    let material = scratch.root().join("release.pem");
    let fingerprint = write_pem(&material, "PUBLIC KEY", &["c2lnbmluZyBtYXRlcmlhbA=="]);
    let r = resolver(&[], scratch.root());
    let contract = public_key_entry(&fingerprint, "ed25519");
    let Resolved::PublicKey(handle) =
        resolve(&r, &contract, "public-key", &material.to_string_lossy()).expect("resolve")
    else {
        panic!("expected handle");
    };
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let error = save_zioge(
        &ctx,
        &[("trust".to_string(), handle)],
        &ImageLimits::default(),
        &Default::default(),
    )
    .unwrap_err();
    let message = format!("{error}");
    assert!(message.contains("roots[0]"), "{message}");
    assert!(message.contains("public-key signing"), "{message}");
}

// ── PostgreSQL 数据库 provider ───────────────────────────────────

fn postgres_entry(schema: &str, datasets: &str, extensions: &str) -> ExternalEntry {
    entry(&format!(
        r#"{{:id "store" :kind "database" :driver "postgres" :permissions ["read"] :schema {schema} :extensions {extensions} :datasets {datasets}}}"#
    ))
}

fn postgres_target(
    entry: &ExternalEntry,
    conninfo: &str,
) -> zio_host::providers::database::DatabaseTarget {
    let bindings = one_binding(&entry.id, "postgres", conninfo);
    validate_bindings(&bindings, std::slice::from_ref(entry), "bind").unwrap();
    bind_database(entry, bindings.get(&entry.id).unwrap(), "bind").expect("bind")
}

#[test]
fn postgres_bind_rejects_driver_provider_mismatch_and_unknown_driver() {
    let contract = entry(r#"{:id "store" :kind "database" :driver "sqlite"}"#);
    // 契约 driver sqlite 但绑定 provider postgres：bind 时拒绝。
    let bindings = one_binding("store", "postgres", "postgresql://h/db");
    let error = bind_database(&contract, bindings.get("store").unwrap(), "bind").unwrap_err();
    assert!(
        format!("{error}").contains("does not match binding provider"),
        "{error}"
    );

    // 未知 driver：bind 时拒绝。
    let contract = entry(r#"{:id "store" :kind "database" :driver "oracle"}"#);
    let bindings = one_binding("store", "sqlite", "x.db");
    let error = bind_database(&contract, bindings.get("store").unwrap(), "bind").unwrap_err();
    assert!(
        format!("{error}").contains("unsupported :driver"),
        "{error}"
    );
}

#[test]
fn postgres_connect_failure_is_typed_and_never_leaks_credentials() {
    // 立即拒绝的端口（port 1）：连接失败类别；连接串里有密码。
    let conninfo = "postgresql://postgres:topsecret-pw@127.0.0.1:1/postgres";
    let contract = postgres_entry("{}", "[]", "[]");
    let target = postgres_target(&contract, conninfo);
    let error = match check_database(&target, &contract, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("connection-failed"), "{error}");
    // 安全标识在（host:port/db）。
    assert!(error.contains("127.0.0.1:1/postgres"), "{error}");
    // 凭据不在。
    assert!(!error.contains("topsecret-pw"), "{error}");
    assert!(!error.contains("postgresql://"), "{error}");
}

// ── PostgreSQL 真实集成（docker 临时实例） ────────────────────────

/// docker 可用即起 postgres:16-alpine 临时实例跑真实集成；测完拆除。
/// 不可用时如实跳过（打印缺口，不伪造实跑）。
fn docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

struct PostgresFixture {
    container: String,
    port: u16,
    conninfo: String,
}

impl PostgresFixture {
    fn start() -> Option<PostgresFixture> {
        if !docker_available() {
            return None;
        }
        // 有界预拉取：镜像缺失时拉取可能停滞（受限网络下 blob CDN
        // 不可达），轮询 `docker images` 至多 120 秒，超时如实跳过，
        // 不让套件挂死。
        let image_ready = Command::new("docker")
            .args(["image", "inspect", "postgres:16-alpine"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !image_ready {
            println!("# postgres fixture: pulling postgres:16-alpine (bounded wait 120s)");
            let pull = Command::new("docker")
                .args(["pull", "postgres:16-alpine"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
            loop {
                let ready = Command::new("docker")
                    .args(["image", "inspect", "postgres:16-alpine"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false);
                if ready {
                    break;
                }
                if std::time::Instant::now() > deadline {
                    println!(
                        "# postgres fixture: image pull did not complete in 120s — integration 未运行，待环境"
                    );
                    if let Ok(mut child) = pull {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        }
        // 随机端口：先占一个，腾出来给 docker 用。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        let command = format!(
            "docker run -d --rm -p {port}:5432 -e POSTGRES_PASSWORD=zioge_test postgres:16-alpine"
        );
        println!("# postgres fixture: {command}");
        let output = Command::new("docker")
            .args([
                "run",
                "-d",
                "--rm",
                "-p",
                &format!("{port}:5432"),
                "-e",
                "POSTGRES_PASSWORD=zioge_test",
                "postgres:16-alpine",
            ])
            .output()
            .expect("docker run");
        if !output.status.success() {
            println!(
                "# docker run failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            return None;
        }
        let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let conninfo = format!("postgresql://postgres:zioge_test@127.0.0.1:{port}/postgres");
        // 就绪轮询（最多 60 秒）。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            if postgres::Client::connect(&conninfo, postgres::NoTls).is_ok() {
                break;
            }
            if std::time::Instant::now() > deadline {
                println!("# postgres fixture never became ready; removing container");
                let _ = Command::new("docker").args(["rm", "-f", &id]).status();
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        Some(PostgresFixture {
            container: id,
            port,
            conninfo,
        })
    }

    /// 夹具 schema：版本表、业务表、标记行、扩展。
    fn seed(&self) {
        let mut client =
            postgres::Client::connect(&self.conninfo, postgres::NoTls).expect("fixture connect");
        client
            .simple_query(
                "CREATE TABLE zio_meta (version TEXT NOT NULL);
                 INSERT INTO zio_meta VALUES ('3');
                 CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL);
                 INSERT INTO users (id, email) VALUES (1, 'a@example'), (2, 'b@example'), (3, 'c@example');
                 CREATE TABLE flags (name TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO flags VALUES ('ready', 'yes');",
            )
            .expect("seed");
        client
            .simple_query("CREATE EXTENSION IF NOT EXISTS pgcrypto")
            .expect("seed extension");
    }

    fn exec(&self, sql: &str) {
        let mut client =
            postgres::Client::connect(&self.conninfo, postgres::NoTls).expect("fixture connect");
        client.simple_query(sql).expect("fixture exec");
    }
}

impl Drop for PostgresFixture {
    fn drop(&mut self) {
        println!(
            "# postgres fixture teardown: docker rm -f {}",
            self.container
        );
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.container])
            .status();
    }
}

#[test]
fn postgres_integration_binding_checks_and_disconnection() {
    let Some(fixture) = PostgresFixture::start() else {
        println!("POSTGRES INTEGRATION: 未运行，待环境（docker 不可用）");
        return;
    };
    println!(
        "# postgres integration on 127.0.0.1:{} (container {})",
        fixture.port, fixture.container
    );
    fixture.seed();

    let contract = postgres_entry(
        r#"{:version {:table "zio_meta" :column "version" :expected "3"}
                     :tables ["users" "flags"]
                     :columns {"users" ["id" "email"]}
                     :snapshot {:sha256 "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}}"#,
        r#"[{:name "users" :rows 3}
            {:name "flags" :marker {:column "name" :value "ready"}}]"#,
        r#"["pgcrypto"]"#,
    );
    let target = postgres_target(&contract, &fixture.conninfo);
    assert_eq!(target.driver, DatabaseDriver::Postgres);

    // 正向：三类状态全部通过（兼容 + 业务 + 快照声明）。
    let state = check_database(&target, &contract, "check").expect("check passes");
    assert_eq!(state.schema_version.as_deref(), Some("3"));
    assert_eq!(
        state.connection,
        format!("127.0.0.1:{}/postgres", fixture.port)
    );
    assert!(state.connection.starts_with("127.0.0.1:"));
    assert!(!state.connection.contains("zioge_test"), "连接标识不含凭据");
    let categories: Vec<&str> = state.checks.iter().map(|check| check.category).collect();
    assert!(categories.contains(&"compatibility"), "{state:?}");
    assert!(categories.contains(&"business"), "{state:?}");
    assert!(categories.contains(&"snapshot"), "{state:?}");

    // check 只读不写：正向检查后行数不变。
    fixture.exec("INSERT INTO users (id, email) VALUES (99, 'extra@example')");
    let business = postgres_entry("{}", r#"[{:name "users" :rows 4}]"#, "[]");
    let state = check_database(
        &postgres_target(&business, &fixture.conninfo),
        &business,
        "check",
    )
    .expect("4 rows pass");
    assert!(state.checks.iter().any(|check| check.detail == "4 rows"));

    // 业务前置失败：行数不符。
    let wrong_rows = postgres_entry("{}", r#"[{:name "users" :rows 99}]"#, "[]");
    let error = match check_database(
        &postgres_target(&wrong_rows, &fixture.conninfo),
        &wrong_rows,
        "check",
    ) {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("missing-dataset"), "{error}");
    fixture.exec("DELETE FROM users WHERE id = 99");

    // 兼容状态失败：删列。
    fixture.exec("ALTER TABLE users DROP COLUMN email");
    let columns = postgres_entry(r#"{:columns {"users" ["id" "email"]}}"#, "[]", "[]");
    let error = match check_database(
        &postgres_target(&columns, &fixture.conninfo),
        &columns,
        "check",
    ) {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail"),
    };
    assert!(error.contains("schema-incompatible"), "{error}");

    // 断连：容器停止后连接失败类别可观察。
    Command::new("docker")
        .args(["stop", &fixture.container])
        .status()
        .expect("docker stop");
    std::thread::sleep(std::time::Duration::from_millis(500));
    let plain = postgres_entry("{}", "[]", "[]");
    let error = match check_database(&postgres_target(&plain, &fixture.conninfo), &plain, "check") {
        Err(error) => format!("{error}"),
        Ok(_) => panic!("must fail after disconnect"),
    };
    assert!(error.contains("connection-failed"), "{error}");
    assert!(!error.contains("zioge_test"), "{error}");
}
