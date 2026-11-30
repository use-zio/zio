//! P2-b 外部挂载合同（ADR-046 外部挂载: 宿主绑定授予范围）：既有授权
//! 目录经 `external_mounts` 适配为 VFS 外部挂载后——授予范围内可读可写
//! （写走原子提交）、读根写入被能力边界拒绝、授权范围之外的路径到不了
//! 绑定宿主、会话装配与授权门照常工作。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zio_core::io::{BufferIoHost, IoHost};
use zio_core::value::Value;
use zio_core::vfs::VfsHost;
use zio_core::{Capability, CapabilitySet, RunResult, Session, SessionDefaults};
use zio_host::{HostPolicy, external_mounts};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "zio-mount-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str, content: &str) {
        std::fs::write(self.0.join(name), content).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mounts_for(read: &Path, write: &Path) -> Vec<zio_core::vfs::ExternalMount> {
    let policy = HostPolicy {
        read_roots: vec![read.to_path_buf()],
        write_roots: vec![write.to_path_buf()],
        ..Default::default()
    };
    external_mounts(&policy).unwrap()
}

fn mount_point(mounts: &[zio_core::vfs::ExternalMount], root: &Path) -> String {
    mounts
        .iter()
        .map(|m| m.mount_point.clone())
        .find(|point| Path::new(point) == root)
        .unwrap_or_else(|| panic!("root {root:?} must be mounted"))
}

fn expect_error(result: RunResult) -> String {
    let error = result.error.expect("run must fail");
    format!("{error}")
}

#[test]
fn granted_directories_read_and_write_through_the_mount() {
    let write_root = Scratch::new();
    let read_root = Scratch::new();
    write_root.file("data.txt", "host data");
    read_root.file("secret.txt", "read only");
    let mounts = mounts_for(&read_root.0, &write_root.0);
    let vfs = VfsHost::new(BufferIoHost::new(), None, mounts.clone()).unwrap();

    let write_point = mount_point(&mounts, &write_root.0);
    let read_point = mount_point(&mounts, &read_root.0);
    // 读：绑定宿主按剥离后的相对路径服务。
    assert_eq!(
        vfs.read_file(&format!("{write_point}/data.txt")).unwrap(),
        "host data"
    );
    assert_eq!(
        vfs.read_file(&format!("{read_point}/secret.txt")).unwrap(),
        "read only"
    );
    // 写：走原子提交落到真实文件。
    vfs.write_file(&format!("{write_point}/out.txt"), "written")
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(write_root.0.join("out.txt")).unwrap(),
        "written"
    );
    // 字节面同一内容。
    assert_eq!(
        vfs.read_file_bytes(&format!("{write_point}/out.txt"))
            .unwrap(),
        b"written"
    );
    // 目录判定：挂载点本身与根内目录成立。
    assert!(vfs.is_directory(&write_point).unwrap());
    assert!(vfs.file_exists(&format!("{write_point}/data.txt")).unwrap());
    assert!(!vfs.file_exists(&format!("{write_point}/nope.txt")).unwrap());
}

#[test]
fn read_roots_refuse_writes() {
    let write_root = Scratch::new();
    let read_root = Scratch::new();
    read_root.file("secret.txt", "read only");
    let mounts = mounts_for(&read_root.0, &write_root.0);
    let vfs = VfsHost::new(BufferIoHost::new(), None, mounts.clone()).unwrap();
    let read_point = mount_point(&mounts, &read_root.0);
    let error = vfs
        .write_file(&format!("{read_point}/nope.txt"), "junk")
        .unwrap_err();
    assert!(format!("{error}").contains("capability-denied"), "{error}");
    // 原文件未被触碰。
    assert_eq!(
        std::fs::read_to_string(read_root.0.join("secret.txt")).unwrap(),
        "read only"
    );
}

#[test]
fn paths_outside_every_grant_never_reach_the_binding_host() {
    let write_root = Scratch::new();
    let read_root = Scratch::new();
    write_root.file("data.txt", "host data");
    // 授权范围之外真实存在的文件。
    let outside = Scratch::new();
    outside.file("outside.txt", "not granted");
    let mounts = mounts_for(&read_root.0, &write_root.0);
    let vfs = VfsHost::new(BufferIoHost::new(), None, mounts).unwrap();

    let path = format!("{}/outside.txt", outside.0.to_string_lossy());
    assert!(
        Path::new(&path).exists(),
        "precondition: outside file exists"
    );
    let error = vfs.read_file(&path).unwrap_err();
    assert!(format!("{error}").contains("no such file"), "{error}");
    // 授权根内的父遍历在归一化后只能落回授权范围：/write/../x 不是
    // 逃逸，而是被解析后的绝对路径重新路由。
    let escaped = vfs.read_file(&format!(
        "{}/../{}",
        write_root.0.to_string_lossy(),
        "data.txt"
    ));
    assert!(escaped.is_err(), "normalized path leaves the mount");
}

#[test]
fn sessions_assemble_the_mounts_behind_the_capability_gate() {
    let write_root = Scratch::new();
    let read_root = Scratch::new();
    write_root.file("data.txt", "host data");
    let mounts = mounts_for(&read_root.0, &write_root.0);
    let write_point = mount_point(&mounts, &write_root.0);
    let read_point = mount_point(&mounts, &read_root.0);

    // 空能力会话：资源面拒绝（无镜像），文件面被授权门拒绝。
    let denied = Session::new(CapabilitySet::empty(), SessionDefaults::default())
        .with_mounts(None, mounts.clone())
        .unwrap();
    let error = expect_error(denied.eval("read", &format!("(slurp \"{write_point}/data.txt\")")));
    assert!(error.contains("capability denied: FileRead"), "{error}");

    // 授予读写能力后照常工作。
    let caps = CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]);
    let s = Session::new(caps.clone(), SessionDefaults::default())
        .with_mounts(None, mounts.clone())
        .unwrap();
    let text = s
        .eval("read", &format!("(slurp \"{write_point}/data.txt\")"))
        .value
        .unwrap();
    assert_eq!(text, Value::String("host data".into()));
    let bytes = s
        .eval(
            "bytes",
            &format!("(slurp-bytes \"{write_point}/data.txt\")"),
        )
        .value
        .unwrap();
    match &bytes {
        Value::Buffer(buf) => assert_eq!(buf.lock()[0], b'h'),
        other => panic!("expected a buffer, got {other}"),
    }
    // 写根可写、读根写入被能力边界拒绝。
    let write = s.eval(
        "write",
        &format!("(spit \"{write_point}/out.txt\" \"via session\")"),
    );
    assert!(write.error.is_none(), "{:?}", write.error);
    assert_eq!(
        std::fs::read_to_string(write_root.0.join("out.txt")).unwrap(),
        "via session"
    );
    let refused = expect_error(s.eval("refused", &format!("(spit \"{read_point}/no.txt\" \"x\")")));
    assert!(refused.contains("capability-denied"), "{refused}");

    // 无镜像挂载的资源面是类型化拒绝，而不是把授权目录冒充镜像。
    let no_mirror = expect_error(s.eval("resources", "(resource-list)"));
    assert!(no_mirror.contains("resource mirror"), "{no_mirror}");
}
