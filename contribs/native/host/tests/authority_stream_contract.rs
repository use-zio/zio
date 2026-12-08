//! ADR-091 真实 OS 面合同：`AuthorityIoHost` 的流句柄与 FS 操作，
//! 全部经 `Authority` 的 openat 授权描述符边界（与生产装配同一条
//! 链路：授权根 → external_mounts → VfsHost）。
//!
//! 与 zio-core 的虚拟合同（`langs/core/tests/host_io_contract.rs`）
//! 互补：这里验证的是*授权边界本身*的端对端行为——
//!
//! 1. *打开前的授权*：读面/写面各自独立过 `Authority::entry`，
//!    `ReadWrite` 两端都要通过；最终组件 O_NOFOLLOW，symlink 被拒绝
//!    而不是被解析（没有"打开后再按路径补验"的竞态窗口）。
//! 2. *rename 两端校验*：源/目标各自重新走边界；跨挂载（两个绑定
//!    层）在 VFS 路由层整体拒绝。
//! 3. *atomic 唯一提交点*：临时文件在目标同目录，renameat 即提交；
//!    提交前的失败清理临时文件且原文件字节级完整。
//! 4. *句柄生命周期*：close 精确一次，关闭后一切操作 typed 拒绝。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zio_core::io::{EntryKind, IoHost, OpenMode, StreamPos};
use zio_core::vfs::VfsHost;
use zio_host::{HostPolicy, external_mounts};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "zio-authority-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

/// `open_file` refusals without requiring `Debug` on the handle type.
fn refused_open(host: &dyn IoHost, path: &str, mode: OpenMode) -> zio_core::error::EvalError {
    match host.open_file(path, mode) {
        Ok(_) => panic!("open {path} under {mode:?} must be refused"),
        Err(error) => error,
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

fn assert_class(error: &zio_core::error::EvalError, class: &str) {
    let text = error.to_string();
    assert!(
        text.contains(class),
        "expected error class {class:?} in: {text}"
    );
}

#[test]
fn authority_stream_modes_seek_eof_and_close() {
    let root = Scratch::new();
    let mounts = mounts_for(&root.0, &root.0);
    let host = VfsHost::new(zio_core::io::BufferIoHost::new(), None, mounts.clone()).unwrap();
    let point = mount_point(&mounts, &root.0);
    let log = format!("{point}/log.txt");

    // :write creates and truncates; writes land through the descriptor.
    let out = host.open_file(&log, OpenMode::Write).unwrap();
    assert_eq!(out.write(b"hello ").unwrap(), 6);
    out.flush().unwrap();
    out.close().unwrap();
    out.close().unwrap();
    assert!(out.is_closed());
    assert_class(&out.read(4).unwrap_err(), "stream-closed");
    assert_class(&out.write(b"x").unwrap_err(), "stream-closed");
    assert_class(&out.seek(StreamPos::Start(0)).unwrap_err(), "stream-closed");

    // :append continues from the end, through the same boundary.
    let append = host.open_file(&log, OpenMode::Append).unwrap();
    assert_eq!(append.write(b"world").unwrap(), 5);
    append.close().unwrap();

    // :read sees everything; oversize reads are EOF, not errors.
    let input = host.open_file(&log, OpenMode::Read).unwrap();
    assert_eq!(input.read(64).unwrap(), b"hello world");
    assert!(input.read(4).unwrap().is_empty());
    assert_eq!(input.seek(StreamPos::Start(6)).unwrap(), 6);
    assert_eq!(input.read(5).unwrap(), b"world");
    assert_eq!(input.seek(StreamPos::End(-5)).unwrap(), 6);
    input.close().unwrap();

    // :read-write opens without truncating and does both directions.
    let rw = host.open_file(&log, OpenMode::ReadWrite).unwrap();
    assert_eq!(rw.seek(StreamPos::Start(0)).unwrap(), 0);
    assert_eq!(rw.write(b"HELLO").unwrap(), 5);
    assert_eq!(rw.seek(StreamPos::Start(0)).unwrap(), 0);
    assert_eq!(rw.read(5).unwrap(), b"HELLO");
    rw.close().unwrap();

    // :create-new refuses an existing target and creates a fresh one.
    assert_class(
        &refused_open(&host, &log, OpenMode::CreateNew),
        "already-exists",
    );
    let created = host
        .open_file(&format!("{point}/fresh.txt"), OpenMode::CreateNew)
        .unwrap();
    created.close().unwrap();
    assert!(host.file_exists(&format!("{point}/fresh.txt")).unwrap());

    // Missing targets are not-found; directories are not regular files.
    assert_class(
        &refused_open(&host, &format!("{point}/absent.txt"), OpenMode::Read),
        "artifact-unavailable",
    );
    host.make_dir(&format!("{point}/dir"), false).unwrap();
    assert_class(
        &refused_open(&host, &format!("{point}/dir"), OpenMode::Read),
        "invalid-input",
    );
}

#[test]
fn authority_read_write_mode_needs_both_grant_faces() {
    let read_root = Scratch::new();
    let write_root = Scratch::new();
    std::fs::write(read_root.0.join("r.txt"), b"readonly").unwrap();

    // The read root and the write root are different grants. The read
    // face passes for the read-root file; the write face does not —
    // the two authorizations are validated separately.
    let mounts = mounts_for(&read_root.0, &write_root.0);
    let host = VfsHost::new(zio_core::io::BufferIoHost::new(), None, mounts.clone()).unwrap();
    let read_point = mount_point(&mounts, &read_root.0);
    let write_point = mount_point(&mounts, &write_root.0);

    let reader = host
        .open_file(&format!("{read_point}/r.txt"), OpenMode::Read)
        .unwrap();
    assert_eq!(reader.read(16).unwrap(), b"readonly");
    reader.close().unwrap();
    assert_class(
        &refused_open(&host, &format!("{read_point}/r.txt"), OpenMode::ReadWrite),
        "capability-denied",
    );
    assert_class(
        &refused_open(&host, &format!("{read_point}/r.txt"), OpenMode::Write),
        "capability-denied",
    );

    // Inside the write root both faces pass, and the handle really
    // reads back what it wrote.
    let rw = host
        .open_file(&format!("{write_point}/rw.txt"), OpenMode::ReadWrite)
        .unwrap();
    rw.write(b"both-faces").unwrap();
    rw.seek(StreamPos::Start(0)).unwrap();
    assert_eq!(rw.read(16).unwrap(), b"both-faces");
    rw.close().unwrap();
    assert_eq!(
        std::fs::read(write_root.0.join("rw.txt")).unwrap(),
        b"both-faces"
    );

    // A rename is one substrate operation: crossing the two bindings
    // is refused by the router before either end is touched.
    assert_class(
        &host
            .rename_path(
                &format!("{read_point}/r.txt"),
                &format!("{write_point}/moved.txt"),
            )
            .unwrap_err(),
        "invalid-input",
    );
    assert!(Path::new(&read_root.0.join("r.txt")).exists());
}

#[cfg(unix)]
#[test]
fn authority_final_object_boundary_refuses_symlink_escape() {
    let root = Scratch::new();
    let outside = Scratch::new();
    std::fs::write(outside.0.join("secret.txt"), b"outside").unwrap();

    let mounts = mounts_for(&root.0, &root.0);
    let host = VfsHost::new(zio_core::io::BufferIoHost::new(), None, mounts.clone()).unwrap();
    let point = mount_point(&mounts, &root.0);

    // A symlink inside the granted root pointing outside: O_NOFOLLOW
    // refuses the final component — the link is never resolved, so no
    // check-then-open race exists.
    std::os::unix::fs::symlink(outside.0.join("secret.txt"), root.0.join("escape")).unwrap();
    assert_class(
        &refused_open(&host, &format!("{point}/escape"), OpenMode::Read),
        "capability-denied",
    );
    assert_class(
        &host
            .read_file_bytes(&format!("{point}/escape"))
            .unwrap_err(),
        "capability-denied",
    );
    assert_class(
        &host
            .write_file_bytes(&format!("{point}/escape"), b"x")
            .unwrap_err(),
        "capability-denied",
    );
    assert_class(
        &host.stat_path(&format!("{point}/escape")).unwrap_err(),
        "capability-denied",
    );

    // A symlinked intermediate directory is equally refused: the
    // boundary walks intermediate components with directory
    // descriptors, and a symlink there fails the walk.
    let outside_dir = outside.0.clone();
    std::os::unix::fs::symlink(&outside_dir, root.0.join("dirlink")).unwrap();
    assert_class(
        &refused_open(
            &host,
            &format!("{point}/dirlink/secret.txt"),
            OpenMode::Read,
        ),
        "capability-denied",
    );

    // Nothing flowed: the outside file still holds its original bytes.
    assert_eq!(
        std::fs::read(outside_dir.join("secret.txt")).unwrap(),
        b"outside"
    );
}

#[test]
fn authority_rename_and_fs_ops_within_the_grant() {
    let root = Scratch::new();
    let mounts = mounts_for(&root.0, &root.0);
    let host = VfsHost::new(zio_core::io::BufferIoHost::new(), None, mounts.clone()).unwrap();
    let point = mount_point(&mounts, &root.0);

    host.write_file_bytes(&format!("{point}/a.txt"), b"payload")
        .unwrap();

    // Missing source: not-found, nothing moved.
    assert_class(
        &host
            .rename_path(&format!("{point}/missing.txt"), &format!("{point}/b.txt"))
            .unwrap_err(),
        "artifact-unavailable",
    );

    // An existing directory as target: the OS refuses, nothing moves,
    // original bytes intact.
    host.make_dir(&format!("{point}/destdir"), false).unwrap();
    assert_class(
        &host
            .rename_path(&format!("{point}/a.txt"), &format!("{point}/destdir"))
            .unwrap_err(),
        "backend-failed",
    );
    assert_eq!(std::fs::read(root.0.join("a.txt")).unwrap(), b"payload");

    // A legal rename preserves the bytes and removes the source.
    host.rename_path(&format!("{point}/a.txt"), &format!("{point}/b.txt"))
        .unwrap();
    assert!(!host.file_exists(&format!("{point}/a.txt")).unwrap());
    assert_eq!(std::fs::read(root.0.join("b.txt")).unwrap(), b"payload");

    // stat / list shapes.
    host.write_file_bytes(&format!("{point}/z.txt"), b"12345")
        .unwrap();
    host.make_dir(&format!("{point}/sub"), false).unwrap();
    host.write_file_bytes(&format!("{point}/sub/n.txt"), b"n")
        .unwrap();
    let file_meta = host.stat_path(&format!("{point}/z.txt")).unwrap();
    assert_eq!(file_meta.kind, EntryKind::File);
    assert_eq!(file_meta.size, 5);
    let dir_meta = host.stat_path(&format!("{point}/sub")).unwrap();
    assert_eq!(dir_meta.kind, EntryKind::Directory);
    assert_eq!(
        host.list_dir(&point).unwrap(),
        vec!["b.txt", "destdir", "sub", "z.txt"]
    );
    assert_class(
        &host.stat_path(&format!("{point}/absent")).unwrap_err(),
        "artifact-unavailable",
    );
    assert_class(
        &host.list_dir(&format!("{point}/z.txt")).unwrap_err(),
        "capability-denied",
    );

    // mkdir: recursive creates missing parents; existing is idempotent.
    host.make_dir(&format!("{point}/deep/deeper"), true)
        .unwrap();
    host.make_dir(&format!("{point}/sub"), false).unwrap();
    assert!(host.file_exists(&format!("{point}/deep/deeper")).unwrap());

    // remove: non-empty without recursive is refused and keeps its
    // children; recursive goes through the boundary level by level.
    assert_class(
        &host
            .remove_path(&format!("{point}/sub"), false)
            .unwrap_err(),
        "invalid-input",
    );
    assert!(host.file_exists(&format!("{point}/sub/n.txt")).unwrap());
    host.remove_path(&format!("{point}/sub"), true).unwrap();
    assert!(!host.file_exists(&format!("{point}/sub/n.txt")).unwrap());
    assert_class(
        &host.remove_path(&format!("{point}/sub"), true).unwrap_err(),
        "artifact-unavailable",
    );
    host.remove_path(&format!("{point}/z.txt"), false).unwrap();
    assert_class(
        &host
            .remove_path(&format!("{point}/z.txt"), false)
            .unwrap_err(),
        "artifact-unavailable",
    );
}

#[test]
fn authority_atomic_commit_point_keeps_original_intact() {
    let root = Scratch::new();
    let mounts = mounts_for(&root.0, &root.0);
    let host = VfsHost::new(zio_core::io::BufferIoHost::new(), None, mounts.clone()).unwrap();
    let point = mount_point(&mounts, &root.0);

    host.write_file_bytes(&format!("{point}/data.txt"), b"original-bytes")
        .unwrap();

    // The commit is the rename: new bytes appear whole.
    host.write_file_bytes_atomic(&format!("{point}/data.txt"), b"replaced")
        .unwrap();
    assert_eq!(std::fs::read(root.0.join("data.txt")).unwrap(), b"replaced");

    // A refusal before the commit point (target is a directory) never
    // disturbs anything and leaves no temporary litter behind.
    host.make_dir(&format!("{point}/adir"), false).unwrap();
    assert!(
        host.write_file_bytes_atomic(&format!("{point}/adir"), b"x")
            .is_err()
    );
    let litter: Vec<_> = std::fs::read_dir(&root.0)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".zio-atomic-"))
        .collect();
    assert!(litter.is_empty(), "temporary file leaked: {litter:?}");

    // The committed content is what remains.
    assert_eq!(std::fs::read(root.0.join("data.txt")).unwrap(), b"replaced");
}
