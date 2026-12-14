//! P2 资源文件系统合同（ADR-046 I/O 统一模型）。
//!
//! 四模型落地的行为边界：字节文件保真、镜像只读挂载（不回退宿主、
//! 只读错误与不存在错误分开）、会话工作区配额与隔离、资源读取的
//! 授权分离（镜像数据访问不需要 FileRead）、统一路径规范与模块根
//! 边界（资源≠代码）。每个拒绝都带类型化或具名错误。

use std::sync::Arc;

use zio_core::archive::{ArchiveEntry, ArchiveReader, write_archive};
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
use zio_core::image::ImageLimits;
use zio_core::image::zioge::{SaveSpec, open_zioge, save_zioge};
use zio_core::io::{BufferIoHost, IoHost, StdIoHost};
use zio_core::value::Value;
use zio_core::vfs::{
    ExternalMount, MirrorMount, VfsHost, normalize_entry_name, normalize_vfs_path,
};
use zio_core::{Capability, CapabilitySet, RunResult, Session, SessionDefaults};

// ── Fixtures ─────────────────────────────────────────────────────

/// PNG 签名 + IHDR 头。字节保真合同不关心图片可解码性，只关心
/// 写入什么字节、读回什么字节。
fn png_bytes() -> Vec<u8> {
    let mut bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    bytes.extend_from_slice(&[0, 0, 0, 13]);
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1]);
    bytes.extend_from_slice(&[8, 0, 0, 0]);
    bytes.extend_from_slice(&[0x1F, 0x15, 0xC4, 0x89]);
    bytes
}

fn one_entry_reader() -> ArchiveReader {
    let bytes = write_archive(&[ArchiveEntry::new("res/a.txt", b"a")], "mirror").unwrap();
    ArchiveReader::open(bytes, "mirror").unwrap()
}

fn test_mirror(mount_point: &str) -> MirrorMount {
    let entries = vec![
        ArchiveEntry::new("res/readme.txt", b"hello mirror"),
        ArchiveEntry::new("res/x.png", png_bytes()),
        ArchiveEntry::new("assets/i18n.json", b"{\"greeting\":\"hola\"}"),
    ];
    let bytes = write_archive(&entries, "mirror").unwrap();
    let reader = ArchiveReader::open(bytes, "mirror").unwrap();
    MirrorMount::new(reader, mount_point).unwrap()
}

fn mounted_session(caps: CapabilitySet, mount_point: &str) -> Session {
    Session::new(caps, SessionDefaults::default())
        .with_mounts(Some(test_mirror(mount_point)), Vec::new())
        .expect("mounts attach")
}

fn expect_value(result: RunResult) -> Value {
    assert!(result.error.is_none(), "run failed: {:?}", result.error);
    result.value.expect("run must return a value")
}

fn expect_error(result: RunResult) -> EvalError {
    result.error.expect("run must fail")
}

fn buffer_bytes(value: &Value) -> Vec<u8> {
    match value {
        Value::Buffer(b) => b.lock().clone(),
        other => panic!("expected a byte buffer, got {other}"),
    }
}

fn string_vector(value: &Value) -> Vec<String> {
    match value {
        Value::Vector(items) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => panic!("expected strings, got {other}"),
            })
            .collect(),
        other => panic!("expected a vector, got {other}"),
    }
}

// ── 字节文件：二进制保真 ─────────────────────────────────────────

#[test]
fn buffer_host_byte_fidelity_roundtrip() {
    let io = BufferIoHost::new();
    io.write_file_bytes("img.png", &png_bytes()).unwrap();
    assert_eq!(io.read_file_bytes("img.png").unwrap(), png_bytes());
    assert!(io.file_exists("img.png").unwrap());
    // 文本 API 对非 UTF-8 字节有名拒绝，不做有损替换。
    let err = io.read_file("img.png").unwrap_err();
    assert!(matches!(err, EvalError::EncodingError { .. }), "{err}");
}

#[test]
fn text_api_names_non_utf8_bytes() {
    let io = BufferIoHost::new();
    io.write_file_bytes("payload.bin", &[0xFF, 0xFE, 0x00, 0x80])
        .unwrap();
    let err = io.read_file("payload.bin").unwrap_err();
    match &err {
        EvalError::EncodingError { path, .. } => assert_eq!(path, "payload.bin"),
        other => panic!("expected a typed encoding error, got {other:?}"),
    }
    // 字节读回不受影响：文件没有被动过。
    assert_eq!(
        io.read_file_bytes("payload.bin").unwrap(),
        vec![0xFF, 0xFE, 0x00, 0x80]
    );
}

#[test]
fn text_files_still_round_trip_through_the_text_api() {
    // 既有文本 I/O 语义不变：UTF-8 往返，字节 API 看到同一内容。
    let io = BufferIoHost::new();
    io.write_file("notes.txt", "héllo NFC ✓").unwrap();
    assert_eq!(io.read_file("notes.txt").unwrap(), "héllo NFC ✓");
    assert_eq!(
        io.read_file_bytes("notes.txt").unwrap(),
        "héllo NFC ✓".as_bytes()
    );
    io.write_file_bytes("notes.txt", "héllo NFC ✓".as_bytes())
        .unwrap();
    assert_eq!(io.read_file("notes.txt").unwrap(), "héllo NFC ✓");
}

#[test]
fn std_host_byte_api_round_trips() {
    let path = std::env::temp_dir().join(format!("zio-vfs-contract-{}.bin", std::process::id()));
    let name = path.to_string_lossy().into_owned();
    let io = StdIoHost;
    io.write_file_bytes(&name, &png_bytes()).unwrap();
    assert_eq!(io.read_file_bytes(&name).unwrap(), png_bytes());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn session_byte_natives_round_trip_across_runs() {
    let caps = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let s = Session::new(caps, SessionDefaults::default());
    let write = expect_value(s.eval(
        "write-it",
        "(spit-bytes \"img.png\" (bytes [137 80 78 71 13 10 26 10]))",
    ));
    assert_eq!(write, Value::Nil);
    let first = expect_value(s.eval("read-first", "(buffer-get (slurp-bytes \"img.png\") 0)"));
    assert_eq!(first, Value::Integer(137));
    let len = expect_value(s.eval("read-len", "(buffer-length (slurp-bytes \"img.png\"))"));
    assert_eq!(len, Value::Integer(8));
    // 同一文件经文本 API 读取：有名编码错误，不是有损替换。
    let err = expect_error(s.eval("read-text", "(slurp \"img.png\")"));
    assert!(matches!(err, EvalError::EncodingError { .. }), "{err}");
}

#[test]
fn byte_natives_respect_the_capability_gate() {
    let s = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let read = expect_error(s.eval("read-it", "(slurp-bytes \"img.png\")"));
    match &read {
        EvalError::CapabilityDenied { capability, .. } => assert_eq!(capability, "FileRead"),
        other => panic!("expected CapabilityDenied FileRead, got {other:?}"),
    }
    let write = expect_error(s.eval("write-it", "(spit-bytes \"img.png\" (bytes \"x\"))"));
    match &write {
        EvalError::CapabilityDenied { capability, .. } => assert_eq!(capability, "FileWrite"),
        other => panic!("expected CapabilityDenied FileWrite, got {other:?}"),
    }
}

// ── 镜像只读挂载 ─────────────────────────────────────────────────

#[test]
fn mirror_mount_serves_exact_bytes_and_text() {
    let mirror = Arc::new(test_mirror("/mirror"));
    let vfs = VfsHost::new(BufferIoHost::new(), Some(mirror), Vec::new()).unwrap();
    assert_eq!(
        vfs.read_file_bytes("/mirror/res/x.png").unwrap(),
        png_bytes()
    );
    assert_eq!(
        vfs.read_file("/mirror/res/readme.txt").unwrap(),
        "hello mirror"
    );
    // 绝对路径先归一（`.`/`..` 解析）再路由。
    assert_eq!(
        vfs.read_file_bytes("/mirror/./res/x.png").unwrap(),
        png_bytes()
    );
    assert!(vfs.file_exists("/mirror/res/x.png").unwrap());
    assert!(!vfs.file_exists("/mirror/res/nope.png").unwrap());
}

#[test]
fn mirror_miss_is_not_found_and_never_falls_back_to_the_host() {
    // 宿主上确实存在这个文件——VFS 不回退宿主文件系统。
    let probe =
        std::env::temp_dir().join(format!("zio-vfs-no-fallback-{}.txt", std::process::id()));
    std::fs::write(&probe, "host bytes").unwrap();
    assert!(probe.exists(), "precondition: host file exists");

    let mirror = Arc::new(test_mirror("/mirror"));
    let vfs = VfsHost::new(BufferIoHost::new(), Some(mirror), Vec::new()).unwrap();
    // 镜像内未命中 → 不存在错误（不是只读错误）。
    let miss = vfs.read_file_bytes("/mirror/res/nope.png").unwrap_err();
    assert!(format!("{miss}").contains("no such file"), "{miss}");
    assert!(!matches!(miss, EvalError::ReadOnlyPath { .. }), "{miss}");
    // 镜像外路径落在内存工作区，同样触不到宿主。
    let outside = vfs
        .read_file_bytes(probe.to_string_lossy().as_ref())
        .unwrap_err();
    assert!(format!("{outside}").contains("no such file"), "{outside}");
    std::fs::remove_file(&probe).unwrap();
}

#[test]
fn mirror_writes_are_typed_read_only_and_workspace_still_writes() {
    let mirror = Arc::new(test_mirror("/mirror"));
    let vfs = VfsHost::new(BufferIoHost::new(), Some(mirror), Vec::new()).unwrap();
    let err = vfs.write_file("/mirror/res/x.png", "junk").unwrap_err();
    match &err {
        EvalError::ReadOnlyPath { path, .. } => assert_eq!(path, "/mirror/res/x.png"),
        other => panic!("expected typed ReadOnlyPath, got {other:?}"),
    }
    // 只读由挂载决定，不由条目存在与否决定。
    let err = vfs
        .write_file_bytes("/mirror/res/new.bin", b"x")
        .unwrap_err();
    assert!(matches!(err, EvalError::ReadOnlyPath { .. }), "{err}");
    // 对照：非挂载路径仍可写。
    vfs.write_file("/notes.txt", "mine").unwrap();
    assert_eq!(vfs.read_file("/notes.txt").unwrap(), "mine");
}

#[test]
fn mirror_paths_are_case_sensitive() {
    let mirror = Arc::new(test_mirror("/mirror"));
    let vfs = VfsHost::new(BufferIoHost::new(), Some(mirror), Vec::new()).unwrap();
    let err = vfs.read_file("/mirror/res/README.txt").unwrap_err();
    assert!(format!("{err}").contains("no such file"), "{err}");
    assert_eq!(
        vfs.read_file("/mirror/res/readme.txt").unwrap(),
        "hello mirror"
    );
}

// ── 资源视图：条目寻址、排序、授权分离 ───────────────────────────

#[test]
fn resource_view_is_entry_addressed_and_sorted() {
    let s = mounted_session(CapabilitySet::empty(), "/mirror");
    let list = expect_value(s.eval("list", "(resource-list)"));
    assert_eq!(
        string_vector(&list),
        vec!["assets/i18n.json", "res/readme.txt", "res/x.png"]
    );
    let read = expect_value(s.eval("read", "(resource-slurp \"res/x.png\")"));
    assert_eq!(buffer_bytes(&read), png_bytes());
    let miss = expect_error(s.eval("miss", "(resource-slurp \"res/nope.png\")"));
    assert!(format!("{miss}").contains("no such file"), "{miss}");
    assert!(!matches!(miss, EvalError::ReadOnlyPath { .. }), "{miss}");
}

#[test]
fn resource_names_follow_the_frozen_path_rules() {
    let mirror = Arc::new(test_mirror("/mirror"));
    let vfs = VfsHost::new(BufferIoHost::new(), Some(mirror), Vec::new()).unwrap();
    // 非 NFC 名称拒绝。
    let nfc = vfs.read_resource("res/bo\u{301}le.png").unwrap_err();
    assert!(format!("{nfc}").contains("NFC"), "{nfc}");
    // 点段拒绝。
    let dots = vfs.read_resource("res/../x.png").unwrap_err();
    assert!(format!("{dots}").contains(".."), "{dots}");
    // 绝对条目名拒绝。
    let abs = vfs.read_resource("/res/x.png").unwrap_err();
    assert!(format!("{abs}").contains("absolute"), "{abs}");
}

#[test]
fn resource_reads_need_no_file_capability_but_host_fs_reads_do() {
    // 空能力会话：镜像资源读取可用（镜像数据访问，ADR-046）。
    let s = mounted_session(CapabilitySet::empty(), "/mirror");
    let read = expect_value(s.eval("read", "(resource-slurp \"res/readme.txt\")"));
    assert_eq!(buffer_bytes(&read), b"hello mirror");
    // 同一资源走统一 VFS 文本路径：被 FileRead 门拒绝。
    let denied = expect_error(s.eval("denied", "(slurp \"/mirror/res/readme.txt\")"));
    match &denied {
        EvalError::CapabilityDenied { capability, .. } => assert_eq!(capability, "FileRead"),
        other => panic!("expected CapabilityDenied FileRead, got {other:?}"),
    }
    // 授予 FileRead 后统一 VFS 路径命中同一资源（文本）。
    let s2 = mounted_session(CapabilitySet::with(Capability::FileRead), "/mirror");
    let ok = expect_value(s2.eval("ok", "(slurp \"/mirror/res/readme.txt\")"));
    assert_eq!(ok, Value::String("hello mirror".into()));
    // 字节资源经文本 API 是编码错误，不是替换。
    let err = expect_error(s2.eval("bytes", "(slurp \"/mirror/res/x.png\")"));
    assert!(matches!(err, EvalError::EncodingError { .. }), "{err}");
}

#[test]
fn resource_view_without_a_mirror_is_a_named_refusal() {
    let s = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let read = expect_error(s.eval("read", "(resource-slurp \"res/x.png\")"));
    assert!(format!("{read}").contains("resource mirror"), "{read}");
    let list = expect_error(s.eval("list", "(resource-list)"));
    assert!(format!("{list}").contains("resource mirror"), "{list}");
}

// ── 会话工作区：配额与隔离 ───────────────────────────────────────

#[test]
fn quota_refuses_writes_with_typed_errors() {
    let ws = BufferIoHost::with_quota(32);
    ws.write_file_bytes("a.bin", &[0u8; 20]).unwrap();
    let err = ws.write_file_bytes("b.bin", &[0u8; 20]).unwrap_err();
    match &err {
        EvalError::QuotaExceeded { used, quota, .. } => {
            assert_eq!(*used, 20);
            assert_eq!(*quota, 32);
        }
        other => panic!("expected typed QuotaExceeded, got {other:?}"),
    }
    // 覆盖同路径按增量记账。
    ws.write_file_bytes("a.bin", &[0u8; 10]).unwrap();
    ws.write_file_bytes("c.bin", &[0u8; 22]).unwrap();
    let err = ws.write_file_bytes("d.bin", b"x").unwrap_err();
    assert!(
        matches!(err, EvalError::QuotaExceeded { used: 32, .. }),
        "{err}"
    );
    // 文本写入同样受限。
    let err = ws
        .write_file("e.txt", "this text is definitely longer than four bytes")
        .unwrap_err();
    assert!(matches!(err, EvalError::QuotaExceeded { .. }), "{err}");
    // fork 共享同一份文件表与配额。
    let fork = ws.fork_with_shared_files();
    let err = fork.write_file("f.txt", "ok").unwrap_err();
    assert!(matches!(err, EvalError::QuotaExceeded { .. }), "{err}");
}

#[test]
fn session_workspace_quota_surfaces_through_spit() {
    let caps = CapabilitySet::with(Capability::FileWrite);
    let s =
        Session::new(caps, SessionDefaults::default()).with_workspace(BufferIoHost::with_quota(8));
    let ok = expect_value(s.eval("write-small", "(spit \"a.txt\" \"12345\")"));
    assert_eq!(ok, Value::Nil);
    let over = expect_error(s.eval("write-over", "(spit \"b.txt\" \"123456\")"));
    assert!(matches!(over, EvalError::QuotaExceeded { .. }), "{over}");
}

#[test]
fn session_substrate_sharing_and_isolation_survive_mounts() {
    let caps = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let s = mounted_session(caps.clone(), "/mirror");
    // 同一会话跨 run：run1 写字节，run2 读回（#31 会话级基座保持）。
    let write = expect_value(s.eval("write-it", "(spit-bytes \"wb.bin\" (bytes [1 2 3]))"));
    assert_eq!(write, Value::Nil);
    let read = expect_value(s.eval("read-it", "(buffer-get (slurp-bytes \"wb.bin\") 2)"));
    assert_eq!(read, Value::Integer(3));
    // 另一会话看不到。
    let s2 = mounted_session(caps, "/mirror");
    let leak = expect_error(s2.eval("leak", "(slurp-bytes \"wb.bin\")"));
    assert!(format!("{leak}").contains("no such file"), "{leak}");
}

// ── 外部挂载：显式宿主绑定，授予范围之外即拒绝 ───────────────────

#[test]
fn mount_conflicts_are_rejected() {
    let mirror = test_mirror("/res");
    let external = ExternalMount {
        mount_point: "/res/sub".to_string(),
        host: Arc::new(BufferIoHost::new()),
    };
    let err =
        VfsHost::new(BufferIoHost::new(), Some(Arc::new(mirror)), vec![external]).unwrap_err();
    assert!(format!("{err}").contains("mount conflict"), "{err}");
    let dup1 = ExternalMount {
        mount_point: "/host".to_string(),
        host: Arc::new(BufferIoHost::new()),
    };
    let dup2 = ExternalMount {
        mount_point: "/host".to_string(),
        host: Arc::new(BufferIoHost::new()),
    };
    let err = VfsHost::new(BufferIoHost::new(), None, vec![dup1, dup2]).unwrap_err();
    assert!(format!("{err}").contains("mount conflict"), "{err}");
    // 非法挂载点同样拒绝。
    let bad = ExternalMount {
        mount_point: "relative".to_string(),
        host: Arc::new(BufferIoHost::new()),
    };
    let err = VfsHost::new(BufferIoHost::new(), None, vec![bad]).unwrap_err();
    assert!(format!("{err}").contains("absolute"), "{err}");
    let err = MirrorMount::new(one_entry_reader(), "relative").unwrap_err();
    assert!(format!("{err}").contains("absolute"), "{err}");
}

#[test]
fn external_mount_delegates_within_its_scope() {
    let backing = BufferIoHost::with_files(vec![("data.txt".to_string(), "host data".to_string())]);
    let external = ExternalMount {
        mount_point: "/host".to_string(),
        host: Arc::new(backing),
    };
    let vfs = VfsHost::new(BufferIoHost::new(), None, vec![external]).unwrap();
    assert_eq!(vfs.read_file("/host/data.txt").unwrap(), "host data");
    vfs.write_file("/host/out.txt", "written").unwrap();
    assert_eq!(vfs.read_file("/host/out.txt").unwrap(), "written");
    assert!(vfs.is_directory("/host").unwrap());
    // 归一化后的逃逸路径不再落在外部挂载里。
    let escaped = vfs.read_file("/host/../outside.txt").unwrap_err();
    assert!(format!("{escaped}").contains("no such file"), "{escaped}");
    // 挂载点之外是工作区，与外部宿主无关。
    vfs.write_file("/local.txt", "workspace").unwrap();
    assert_eq!(vfs.read_file("/local.txt").unwrap(), "workspace");
}

#[test]
fn mount_only_refuses_everything_outside_the_mounts() {
    let backing = BufferIoHost::with_files(vec![("data.txt".to_string(), "host data".to_string())]);
    let external = ExternalMount {
        mount_point: "/host".to_string(),
        host: Arc::new(backing),
    };
    let vfs = VfsHost::new_mount_only(vec![external]).unwrap();
    assert!(vfs.is_mount_only());
    assert_eq!(vfs.read_file("/host/data.txt").unwrap(), "host data");
    // Nothing falls back to the in-memory workspace: an absolute path under
    // no mount point and every relative path are typed refusals, so an app
    // cannot make a write outside its grants look successful.
    let outside = vfs.read_file("/etc/passwd").unwrap_err();
    assert!(
        format!("{outside}").contains("capability-denied"),
        "{outside}"
    );
    let relative = vfs.read_file("data.txt").unwrap_err();
    assert!(
        format!("{relative}").contains("capability-denied"),
        "{relative}"
    );
    let write = vfs.write_file("/local.txt", "x").unwrap_err();
    assert!(format!("{write}").contains("capability-denied"), "{write}");
}

#[test]
fn mount_points_match_at_segment_boundaries() {
    let mirror = Arc::new(test_mirror("/mirror"));
    let external = ExternalMount {
        mount_point: "/host".to_string(),
        host: Arc::new(BufferIoHost::with_files(vec![(
            "data.txt".to_string(),
            "host data".to_string(),
        )])),
    };
    let vfs = VfsHost::new(BufferIoHost::new(), Some(mirror), vec![external]).unwrap();
    // "/mirrorx" 不是 "/mirror" 下的路径——不进镜像，落回工作区。
    let err = vfs.read_file("/mirrorres/x.png").unwrap_err();
    assert!(format!("{err}").contains("no such file"), "{err}");
    // "/hostage.txt" 同理不进外部挂载。
    let err = vfs.read_file("/hostage.txt").unwrap_err();
    assert!(format!("{err}").contains("no such file"), "{err}");
    // 挂载点本身不是文件条目。
    let err = vfs.read_file("/mirror").unwrap_err();
    assert!(format!("{err}").contains("no such file"), "{err}");
    // 但目录判定成立。
    assert!(vfs.is_directory("/mirror").unwrap());
    assert!(vfs.is_directory("/host").unwrap());
}

// ── 路径规范与模块根边界 ─────────────────────────────────────────

#[test]
fn path_rules_are_frozen_and_named() {
    assert_eq!(normalize_vfs_path("/a/./b/../c.txt").unwrap(), "/a/c.txt");
    assert_eq!(normalize_vfs_path("/res/").unwrap(), "/res");
    assert_eq!(normalize_vfs_path("/").unwrap(), "/");
    // 相对路径不是 VFS 路径。
    let err = normalize_vfs_path("relative.txt").unwrap_err();
    assert!(format!("{err}").contains("absolute"), "{err}");
    // 逃逸拒绝。
    let err = normalize_vfs_path("/../escape").unwrap_err();
    assert!(format!("{err}").contains("root"), "{err}");
    // 非 NFC 拒绝。
    let err = normalize_vfs_path("/res/bo\u{301}le.txt").unwrap_err();
    assert!(format!("{err}").contains("NFC"), "{err}");
    // 条目名同规范（相对）。
    assert_eq!(normalize_entry_name("res/x.png").unwrap(), "res/x.png");
    let err = normalize_entry_name("/abs.txt").unwrap_err();
    assert!(format!("{err}").contains("absolute"), "{err}");
    let err = normalize_entry_name("a/../b.txt").unwrap_err();
    assert!(format!("{err}").contains(".."), "{err}");
    let err = normalize_entry_name("").unwrap_err();
    assert!(format!("{err}").contains("empty"), "{err}");
}

#[test]
fn module_names_follow_the_same_path_rules() {
    let io = BufferIoHost::new();
    let roots = ModuleRoots::empty();
    // 非 NFC 模块名按同一规范拒绝（在 not-found 之前给出名字）。
    let err = roots.resolve_with_io("cafe\u{301}.mod", &io).unwrap_err();
    assert!(format!("{err}").contains("NFC"), "{err}");
    // NFC 名字仍走普通解析：空根下是 not-found，不是路径错误。
    let err = roots.resolve_with_io("cafe.mod", &io).unwrap_err();
    assert!(format!("{err}").contains("module not found"), "{err}");
}

#[test]
fn require_never_loads_code_from_the_mirror() {
    // 资源≠代码：镜像挂载不成为 require 根。
    let entries = vec![
        ArchiveEntry::new("res/evil.zio", b"(def hacked 1)\n"),
        ArchiveEntry::new("res/x.png", png_bytes()),
    ];
    let bytes = write_archive(&entries, "boundary").unwrap();
    let mirror =
        MirrorMount::new(ArchiveReader::open(bytes, "boundary").unwrap(), "/mirror").unwrap();
    let caps = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let s = Session::new(caps, SessionDefaults::default())
        .with_mounts(Some(mirror), Vec::new())
        .expect("mounts attach");
    let err = expect_error(s.eval("require-it", "(require [res/evil])"));
    assert!(format!("{err}").contains("module not found"), "{err}");
    assert!(format!("{err}").contains("granted roots"), "{err}");
    // 数据面可见，代码面不可加载：缺的是模块根，不是文件。
    let present = expect_value(s.eval("data", "(resource-slurp \"res/evil.zio\")"));
    assert_eq!(buffer_bytes(&present), b"(def hacked 1)\n");
}

// ── 端到端：zioge 产物挂载 ───────────────────────────────────────

#[test]
fn zioge_product_mounts_and_serves_resources_end_to_end() {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let root = bootstrap::eval_source(&ctx, "r.zio", "[1 2 3]").unwrap();
    let spec = SaveSpec {
        extra_entries: vec![
            ArchiveEntry::new("res/x.png", png_bytes()),
            ArchiveEntry::new("res/readme.txt", b"product readme"),
        ],
        ..SaveSpec::default()
    };
    let bytes = save_zioge(
        &ctx,
        &[("root".to_string(), root)],
        &ImageLimits::default(),
        &spec,
    )
    .expect("save");
    let product = open_zioge(bytes, &ImageLimits::default(), "e2e").expect("open");
    // 挂载在根：条目名直接成为 VFS 路径。
    let mirror = MirrorMount::new(product.archive, "/").expect("mount");
    let caps = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let s = Session::new(caps, SessionDefaults::default())
        .with_mounts(Some(mirror), Vec::new())
        .expect("mounts attach");

    let res = expect_value(s.eval("res", "(resource-slurp \"res/x.png\")"));
    assert_eq!(buffer_bytes(&res), png_bytes());
    let text = expect_value(s.eval("text", "(slurp \"/res/readme.txt\")"));
    assert_eq!(text, Value::String("product readme".into()));
    // 挂载根内任意路径写都是只读错误（FileWrite 已授予，错误来自 VFS）。
    let ro = expect_error(s.eval("ro", "(spit \"/res/x.png\" \"junk\")"));
    assert!(matches!(ro, EvalError::ReadOnlyPath { .. }), "{ro}");
    let ro2 = expect_error(s.eval("ro2", "(spit \"/manifest.zio\" \"junk\")"));
    assert!(matches!(ro2, EvalError::ReadOnlyPath { .. }), "{ro2}");
    // 相对路径落在会话工作区，不被镜像吞掉。
    let ws = expect_value(s.eval("ws", "(spit \"notes.txt\" \"mine\")"));
    assert_eq!(ws, Value::Nil);
    let back = expect_value(s.eval("ws2", "(slurp \"notes.txt\")"));
    assert_eq!(back, Value::String("mine".into()));
}
