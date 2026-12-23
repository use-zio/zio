//! ADR-091 Effect-First IO 基座合同：IoHost 流句柄与 stat/list/mkdir/
//! remove/rename/atomic 面（内存虚拟实现 + 能力门）。
//!
//! 真实 OS 面的授权合同（最终打开对象、rename 两端、atomic 提交点）
//! 不在这里：zio-core 不留按路径字符串重查的平行授权实现，真实文件
//! 只经 contribs/native/host 的 `Authority` openat 描述符边界——那份
//! 端对端合同在 `contribs/native/host/tests/authority_stream_contract.rs`。
//!
//! 这里覆盖两层：
//!
//! 1. *内存虚拟实现*（`BufferIoHost`）：FS 面语义——五种打开模式、
//!    seek/EOF、句柄关闭与回收、stat/list/mkdir/remove/rename、
//!    `:atomic` 唯一提交点（配额 breach 拒绝且原文件字节级完整）。
//! 2. *能力门*（`CapabilityEnforcingIoHost`）：不扩权限位——FileRead/
//!    FileWrite 按模式与操作门控，未授权一律 typed `CapabilityDenied`。
//!
//! 错误类约定：`artifact-unavailable`（不存在）、`already-exists`、
//! `invalid-input`（形状错误）、`stream-closed`（句柄关闭后使用）。

use std::sync::Arc;

use zio_core::harness::CapabilityEnforcingIoHost;
use zio_core::io::{BufferIoHost, EntryKind, IoHost, OpenMode, StreamPos};
use zio_core::{Capability, CapabilitySet};

fn assert_class(error: &zio_core::error::EvalError, class: &str) {
    let text = error.to_string();
    assert!(
        text.contains(class),
        "expected error class {class:?} in: {text}"
    );
}

/// `open_file` refusals without requiring `Debug` on the handle type.
fn refused_open(host: &dyn IoHost, path: &str, mode: OpenMode) -> zio_core::error::EvalError {
    match host.open_file(path, mode) {
        Ok(_) => panic!("open {path} under {mode:?} must be refused"),
        Err(error) => error,
    }
}

// ── 内存虚拟实现：FS 面语义 ──────────────────────────────────────

#[test]
fn virtual_stream_modes_seek_eof_and_close_reclaim() {
    let host = BufferIoHost::new();

    // :write truncates and creates; the handle writes at its cursor.
    let out = host.open_file("/log.txt", OpenMode::Write).unwrap();
    assert_eq!(out.write(b"hello ").unwrap(), 6);
    out.flush().unwrap();
    out.close().unwrap();
    // Close is idempotent.
    out.close().unwrap();
    assert!(out.is_closed());

    // Every operation on a closed handle is a typed refusal.
    assert_class(&out.read(4).unwrap_err(), "stream-closed");
    assert_class(&out.write(b"x").unwrap_err(), "stream-closed");
    assert_class(&out.seek(StreamPos::Start(0)).unwrap_err(), "stream-closed");

    // :append continues from the end.
    let append = host.open_file("/log.txt", OpenMode::Append).unwrap();
    assert_eq!(append.write(b"world").unwrap(), 5);
    append.close().unwrap();

    // :read sees the whole file; an over-large read is EOF, not an error.
    let input = host.open_file("/log.txt", OpenMode::Read).unwrap();
    assert_eq!(input.read(64).unwrap(), b"hello world");
    assert!(input.read(4).unwrap().is_empty());

    // :seek repositions from all three whences.
    assert_eq!(input.seek(StreamPos::Start(6)).unwrap(), 6);
    assert_eq!(input.read(5).unwrap(), b"world");
    assert_eq!(input.seek(StreamPos::End(-5)).unwrap(), 6);
    assert_eq!(input.read(8).unwrap(), b"world");
    input.close().unwrap();

    // :read-write opens without truncating and does both directions.
    let rw = host.open_file("/log.txt", OpenMode::ReadWrite).unwrap();
    assert_eq!(rw.seek(StreamPos::Start(0)).unwrap(), 0);
    assert_eq!(rw.write(b"HELLO").unwrap(), 5);
    assert_eq!(rw.seek(StreamPos::Start(0)).unwrap(), 0);
    assert_eq!(rw.read(5).unwrap(), b"HELLO");
    rw.close().unwrap();

    // :create-new refuses an existing target and succeeds on a fresh one.
    assert_class(
        &refused_open(&host, "/log.txt", OpenMode::CreateNew),
        "already-exists",
    );
    assert!(host.open_file("/fresh.txt", OpenMode::CreateNew).is_ok());

    // A read-mode handle refuses writes.
    let reader = host.open_file("/log.txt", OpenMode::Read).unwrap();
    assert_class(&reader.write(b"x").unwrap_err(), "invalid-input");
}

#[test]
fn virtual_stat_list_mkdir_remove_rename_contract() {
    let host = BufferIoHost::new();

    host.write_file_bytes("/z.txt", b"12345").unwrap();
    host.write_file_bytes("/a.txt", b"x").unwrap();
    host.make_dir("/docs", false).unwrap();
    host.make_dir("/docs/deep", true).unwrap();
    host.write_file_bytes("/docs/deep/n.txt", b"n").unwrap();

    // stat: kinds and size; listing is sorted, files and directories.
    let file_meta = host.stat_path("/z.txt").unwrap();
    assert_eq!(file_meta.kind, EntryKind::File);
    assert_eq!(file_meta.size, 5);
    let dir_meta = host.stat_path("/docs").unwrap();
    assert_eq!(dir_meta.kind, EntryKind::Directory);
    assert_eq!(host.list_dir("/").unwrap(), vec!["a.txt", "docs", "z.txt"]);
    assert_eq!(host.list_dir("/docs").unwrap(), vec!["deep"]);

    // Missing stat/list targets are not-found; a file is not a
    // directory to list.
    assert_class(
        &host.stat_path("/absent").unwrap_err(),
        "artifact-unavailable",
    );
    assert_class(&host.list_dir("/z.txt").unwrap_err(), "invalid-input");
    assert_class(
        &host.make_dir("/z.txt", false).unwrap_err(),
        "invalid-input",
    );

    // remove: a non-empty directory without recursive is refused and
    // keeps its children; with recursive it goes away entirely.
    assert_class(
        &host.remove_path("/docs", false).unwrap_err(),
        "invalid-input",
    );
    assert!(host.file_exists("/docs/deep/n.txt").unwrap());
    host.remove_path("/docs", true).unwrap();
    assert!(!host.file_exists("/docs/deep/n.txt").unwrap());
    assert_class(
        &host.remove_path("/docs", true).unwrap_err(),
        "artifact-unavailable",
    );
    host.remove_path("/z.txt", false).unwrap();
    assert_class(
        &host.remove_path("/z.txt", false).unwrap_err(),
        "artifact-unavailable",
    );

    // rename: missing source is not-found; a legal rename preserves
    // the bytes and removes the source.
    assert_class(
        &host.rename_path("/absent.txt", "/moved.txt").unwrap_err(),
        "artifact-unavailable",
    );
    host.rename_path("/a.txt", "/renamed.txt").unwrap();
    assert_eq!(host.read_file_bytes("/renamed.txt").unwrap(), b"x");
    assert!(!host.file_exists("/a.txt").unwrap());
}

#[test]
fn virtual_quota_breach_at_commit_leaves_original_intact() {
    let host = BufferIoHost::with_quota(16);
    host.write_file_bytes("/data.txt", b"original").unwrap();

    // The atomic commit refuses as one step: table untouched, original
    // bytes intact — the in-memory analogue of a failed temp+rename.
    let refused = host
        .write_file_bytes_atomic("/data.txt", b"way too many bytes")
        .unwrap_err();
    assert!(matches!(
        refused,
        zio_core::error::EvalError::QuotaExceeded { .. }
    ));
    assert_eq!(host.read_file_bytes("/data.txt").unwrap(), b"original");

    // Same for the plain write face.
    assert!(matches!(
        host.write_file_bytes("/data.txt", b"also too many bytes!!")
            .unwrap_err(),
        zio_core::error::EvalError::QuotaExceeded { .. }
    ));
    assert_eq!(host.read_file_bytes("/data.txt").unwrap(), b"original");

    // A stream opened :read-write does not truncate; its whole-content
    // commit at close is the single commit point — a quota breach
    // there leaves the original bytes intact, and the handle still
    // closes exactly once.
    let stream = host.open_file("/data.txt", OpenMode::ReadWrite).unwrap();
    stream.write(b"but this overflows the quota").unwrap();
    let commit = stream.close().unwrap_err();
    assert!(matches!(
        commit,
        zio_core::error::EvalError::QuotaExceeded { .. }
    ));
    assert!(stream.is_closed());
    assert_eq!(host.read_file_bytes("/data.txt").unwrap(), b"original");
}

// ── 能力门：同一权限位，无扩权 ──────────────────────────────────

#[test]
fn capability_gate_covers_the_fs_face_without_new_bits() {
    let inner: Arc<dyn IoHost> = Arc::new(BufferIoHost::new());
    inner.write_file_bytes("/f.txt", b"seed").unwrap();
    let target = "/f.txt";

    // Empty set: every read-shaped call is FileRead, every
    // write-shaped call is FileWrite.
    let none = CapabilityEnforcingIoHost::new(inner.clone(), CapabilitySet::empty());
    assert_eq!(
        refused_open(&none, target, OpenMode::Read).to_string(),
        "capability-denied: FileRead"
    );
    assert_eq!(
        none.stat_path(target).unwrap_err().to_string(),
        "capability-denied: FileRead"
    );
    assert_eq!(
        none.list_dir("/").unwrap_err().to_string(),
        "capability-denied: FileRead"
    );
    assert_eq!(
        none.make_dir("/d", false).unwrap_err().to_string(),
        "capability-denied: FileWrite"
    );
    assert_eq!(
        none.remove_path(target, false).unwrap_err().to_string(),
        "capability-denied: FileWrite"
    );
    assert_eq!(
        none.rename_path(target, "/g.txt").unwrap_err().to_string(),
        "capability-denied: FileWrite"
    );
    assert_eq!(
        none.write_file_bytes_atomic(target, b"x")
            .unwrap_err()
            .to_string(),
        "capability-denied: FileWrite"
    );

    // ReadWrite needs both bits at once.
    let read_only = CapabilityEnforcingIoHost::new(
        inner.clone(),
        CapabilitySet::from_bits([Capability::FileRead]),
    );
    assert!(read_only.open_file(target, OpenMode::Read).is_ok());
    assert_eq!(
        refused_open(&read_only, target, OpenMode::ReadWrite).to_string(),
        "capability-denied: FileWrite"
    );

    // With both bits the gate forwards; the substrate underneath still
    // answers with its own semantics.
    let both = CapabilityEnforcingIoHost::new(
        inner,
        CapabilitySet::from_bits([Capability::FileRead, Capability::FileWrite]),
    );
    // `f.txt` already exists, so the gate-forwarded :create-new comes
    // back as the substrate's own typed refusal — proof the call
    // actually reached the layer underneath the gate.
    let refused = refused_open(&both, target, OpenMode::CreateNew);
    assert!(refused.to_string().contains("already-exists"));
    assert!(both.stat_path(target).is_ok());
    assert!(both.make_dir("/d", false).is_ok());
    assert!(both.list_dir("/").unwrap().contains(&"d".to_string()));
}

// ── ADR-091 §3.2: context-owned handle registry（防跨会话）─────────
//
// The registry contract itself is the unit under test here, against
// two live same-process contexts — and the real bridge is exercised
// directly below: a `perform` through the installed root handler mints
// the private-class handle and binds it in the opener's registry (no
// manually inserted integer), a foreign context's bridge refuses it
// typed, and the registry drop commits the open buffer. The CLI
// battery covers the same path end to end through the launcher.

#[test]
fn host_stream_handles_are_context_owned_and_dropped_with_the_context() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    let make = || {
        language_context_with_io(
            ModuleRoots::empty(),
            Arc::new(zio_core::io::BufferIoHost::new()) as Arc<dyn IoHost>,
        )
        .unwrap()
    };
    let a = make();
    let b = make();

    // The bridge's open path: a stream bound under a minted identity in
    // the OPENING context's registry.
    let stream = a.io.open_file("/log.txt", OpenMode::Write).unwrap();
    a.host_stream_put(7, Arc::clone(&stream));

    // (1) The original handle resolves and operates in its own context.
    assert!(a.host_stream(7).is_some());
    assert_eq!(a.host_stream(7).unwrap().write(b"ok").unwrap(), 2);

    // (2) A foreign context — or any identity that was never minted
    // into it — sees nothing: no lookup, no take, no oracle difference.
    assert!(b.host_stream(7).is_none());
    assert!(b.host_stream_take(7).is_none());
    assert!(a.host_stream(8).is_none());

    // Close takes the entry out; a later lookup is the typed refusal
    // the bridge raises.
    assert!(a.host_stream_take(7).is_some());
    assert!(a.host_stream(7).is_none());

    // (3) Context exit actually drops the BACKEND reference, not just a
    // registry field. The observer is a Weak — it holds no strong
    // reference, so it cannot disturb the count it observes — and it
    // goes dead exactly when the context drops. The release is also
    // observable at the resource itself: the never-closed write buffer
    // commits on that drop, so the bytes land in the host's table.
    let host = Arc::new(BufferIoHost::new());
    let ctx = language_context_with_io(ModuleRoots::empty(), Arc::clone(&host) as Arc<dyn IoHost>)
        .unwrap();
    let stream = ctx.io.open_file("/x.txt", OpenMode::Write).unwrap();
    stream.write(b"payload").unwrap();
    let observer = Arc::downgrade(&stream);
    ctx.host_stream_put(9, stream);
    drop(ctx);
    assert!(
        observer.upgrade().is_none(),
        "context exit must release the stream backend"
    );
    assert_eq!(host.read_file("/x.txt").unwrap(), "payload");
}

// ── ADR-091 §3.1: the fallback gate sits at the resolution seam ──────

/// The shipped std.io library, verbatim — the same file the CLI battery
/// resolves through `--lib-dir libs`.
const ZIO_IO_SOURCE: &str = include_str!("../../../libs/std/src/io.zio");

#[test]
fn root_io_installer_takes_the_fallback_only_for_an_absent_library() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    use zio_core::hostio::install_root_io_handler;

    // Absent: no granted roots at all — `std.io` cannot resolve, and
    // the documented no-IO-library fallback stands: the slot stays
    // empty, the first IO perform refuses typed.
    let ctx = language_context_with_io(
        ModuleRoots::empty(),
        Arc::new(BufferIoHost::new()) as Arc<dyn IoHost>,
    )
    .unwrap();
    assert!(install_root_io_handler(&ctx).unwrap().is_none());

    // Broken fixture: `std.io` resolves at a granted root, but its own
    // child module is missing. That is the library being BROKEN, not
    // the library being absent: the child's not-found surfaces as a
    // real installation failure — no fallback, no prefix swallow.
    // The shipped library's own header, plus one header require of a
    // child module that is missing: the library resolves, its own
    // dependency does not.
    let broken = ZIO_IO_SOURCE.replacen(
        "(module std/io",
        "(module std/io (require [std/io/helper])",
        1,
    );
    let host = Arc::new(BufferIoHost::with_files(vec![(
        "/mods/std/src/io.zio".to_string(),
        broken,
    )]));
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();
    let error = install_root_io_handler(&ctx).unwrap_err();
    assert!(
        error.to_string().contains("std.io.helper"),
        "the transitive dependency's not-found must surface, got: {error}"
    );
    assert!(ctx.root_io_handler().is_none());
}

#[test]
fn bundled_io_uses_the_loaded_module_without_filesystem_module_roots() {
    use zio_core::bundle::{Bundle, EntrySpec, run_payload_with};

    let bundle = Bundle {
        format: "zio-bundle".into(),
        version: 2,
        entry: EntrySpec::Source {
            name: "bundle-io.zio".into(),
            text: r#"(require [std/io :as io])
(io/with-file [out "/out.txt" :write]
  (io/write-all out (bytes "payload stream")))"#
                .into(),
        },
        modules: [("std/io".into(), ZIO_IO_SOURCE.to_string())].into(),
        packages: None,
        build: None,
    };
    let host = Arc::new(BufferIoHost::new());
    run_payload_with(
        Arc::clone(&host) as Arc<dyn IoHost>,
        &bundle.encode().unwrap(),
        true,
    )
    .unwrap();
    assert_eq!(host.read_file_bytes("/out.txt").unwrap(), b"payload stream");
}

#[test]
fn real_bridge_mints_a_context_owned_handle_that_refuses_foreign_use() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    use zio_core::bytecode::run_source;

    let host = Arc::new(BufferIoHost::with_files(vec![(
        "/mods/std/src/io.zio".to_string(),
        ZIO_IO_SOURCE.to_string(),
    )]));
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();

    // The REAL lazy path — nothing installed eagerly. The require loads
    // the authoritative library (canonical module identity in the
    // shared table); the first FSOpen perform falls through the
    // dispatch's no-clause fallback, whose lazy-once gate matches the
    // loaded module's committed IOEffect family, assembles the root
    // handler, and consults it. The FSOpen clause mints the
    // private-class handle object and binds the opened stream in THIS
    // context's registry; the write lands through the same registry
    // membership. The instruction VM runs it — the root-handler
    // fallback is the dispatch's no-clause arm.
    let file = run_source(
        &ctx,
        "bridge-open",
        r#"
(require [std/io :refer [open-file write-all]])
(def f (open-file "/log.txt" :write))
(write-all f (bytes [98 114 105 100 103 101]))
f
"#,
    )
    .unwrap();

    // A foreign context — same library, same virtual filesystem, same
    // thread, its own lazy-once assembly on ITS StreamWrite perform —
    // sees nothing behind the handle: its bridge resolves the identity
    // against ITS OWN registry, finds no entry, and refuses typed with
    // the same class a closed or forged handle gets.
    let foreign_roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let foreign =
        language_context_with_io(foreign_roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();
    foreign.env.set("zio--foreign-file".to_string(), file);
    let error = run_source(
        &foreign,
        "foreign-use",
        r#"
(require [std/io :refer [StreamWrite]])
(perform (make-instance StreamWrite :stream zio--foreign-file :bytes (bytes [120])))
"#,
    )
    .unwrap_err();
    assert_class(&error, "stream-closed");

    // Context exit releases the backend: the registry drop takes the
    // last strong reference, and the never-closed write buffer commits
    // on that drop — the resource is released AND its bytes land.
    drop(ctx);
    assert_eq!(host.read_file("/log.txt").unwrap(), "bridge");
}

#[test]
fn lazy_gate_refuses_unrelated_ops_without_touching_the_library() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    use zio_core::bytecode::run_source;

    // A granted root that COULD resolve the real std.io — the fixture
    // is loadable; the launcher installed nothing.
    let host = Arc::new(BufferIoHost::with_files(vec![(
        "/mods/std/src/io.zio".to_string(),
        ZIO_IO_SOURCE.to_string(),
    )]));
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();

    // An unmatched NON-IO op refuses typed — and the unused IO backend
    // never starts: the canonical `std.io` module is absent from the
    // shared table afterwards (the observable is the module-load state,
    // not source inspection), and the root slot is still empty.
    let error = run_source(&ctx, "unrelated-op", "(perform :not-io)").unwrap_err();
    assert_class(&error, "unhandled effect");
    assert!(
        ctx.modules
            .borrow()
            .find(&["std".into(), "io".into()])
            .is_none(),
        "an unmatched non-IO op must not load the IO library"
    );
    assert!(ctx.root_io_handler().is_none());
}

#[test]
fn lazy_gate_authorizes_only_the_loaded_module_committed_ioeffect() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    use zio_core::bytecode::run_source;

    // (a) A fixture module that does NOT define IOEffect: a same-named
    // user class sits on the module env's PARENT chain. A perform of a
    // user effect under that same-named ancestor must refuse — the
    // parent chain is never the library's authority (owned-env read
    // only), and the IO backend stays unassembled.
    let host = Arc::new(BufferIoHost::with_files(vec![(
        "/mods/std/src/io.zio".to_string(),
        "(module std/io (export [io--stub]))\n(def io--stub true)\n".to_string(),
    )]));
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();
    let error = run_source(
        &ctx,
        "name-impersonation",
        r#"
(defclass IOEffect Effect ())
(defclass FakeOpen IOEffect ((path :required true)))
(require [std/io])
(perform (make-instance FakeOpen :path "/x.txt"))
"#,
    )
    .unwrap_err();
    assert_class(&error, "unhandled effect");
    assert!(ctx.root_io_handler().is_none());

    // (b) The REAL library loaded, but the performed class is a
    // same-named-flavoured user hierarchy: committed class identity
    // decides, the spelling never does — no assembly, typed refusal.
    let host = Arc::new(BufferIoHost::with_files(vec![(
        "/mods/std/src/io.zio".to_string(),
        ZIO_IO_SOURCE.to_string(),
    )]));
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();
    let error = run_source(
        &ctx,
        "same-name-hierarchy",
        r#"
(require [std/io :refer [IOEffect]])
(defclass MyIOEffect Effect ())
(defclass MyOpen MyIOEffect ((path :required true)))
(perform (make-instance MyOpen :path "/x.txt"))
"#,
    )
    .unwrap_err();
    assert_class(&error, "unhandled effect");
    assert!(ctx.root_io_handler().is_none());
}

// ── ADR-091 §2.1: the library's own `:atomic` write face ─────────────
//
// The shipped `std.io` runs `:mode :atomic` as temp-file + rename
// through the effect chain. Its ownership contract: the temp path is
// acquired by the `:create-new` open, so a colliding file (a concurrent
// writer's temp, or a leftover) is refused typed and NEVER removed;
// the rename is the sole commit, and any pre-commit failure removes
// only the temp this call created while the target keeps its bytes.

/// The first `:atomic` write of a fresh module instance names its temp
/// `<target>.zio-atomic-1` (the module-local monotonic counter), so
/// pre-seeding that exact path is the deterministic collision.
#[test]
fn library_atomic_collision_refuses_and_never_deletes_the_colliding_file() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    use zio_core::bytecode::run_source;

    let host = Arc::new(BufferIoHost::with_files(vec![
        (
            "/mods/std/src/io.zio".to_string(),
            ZIO_IO_SOURCE.to_string(),
        ),
        ("/data.txt".to_string(), "original".to_string()),
        ("/data.txt.zio-atomic-1".to_string(), "foreign".to_string()),
    ]));
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();
    let error = run_source(
        &ctx,
        "atomic-collision",
        r#"
(require [std/io :refer [write-text]])
(write-text "/data.txt" "replacement" :mode :atomic)
"#,
    )
    .unwrap_err();
    assert_class(&error, "already-exists");
    // The colliding file keeps its bytes; the target keeps its bytes —
    // the failed attempt owns nothing, so nothing may be removed.
    assert_eq!(
        host.read_file_bytes("/data.txt.zio-atomic-1").unwrap(),
        b"foreign"
    );
    assert_eq!(host.read_file_bytes("/data.txt").unwrap(), b"original");
}

#[test]
fn library_atomic_commit_is_the_rename_and_leaves_no_temp_behind() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    use zio_core::bytecode::run_source;

    let host = Arc::new(BufferIoHost::with_files(vec![
        (
            "/mods/std/src/io.zio".to_string(),
            ZIO_IO_SOURCE.to_string(),
        ),
        ("/data.txt".to_string(), "original".to_string()),
    ]));
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();
    run_source(
        &ctx,
        "atomic-commit",
        r#"
(require [std/io :refer [write-text]])
(write-text "/data.txt" "replacement" :mode :atomic)
"#,
    )
    .unwrap();
    assert_eq!(host.read_file_bytes("/data.txt").unwrap(), b"replacement");
    // The temp name is consumed by the rename; no `.zio-atomic-*` file
    // survives the commit.
    assert!(!host.file_exists("/data.txt.zio-atomic-1").unwrap());
}

#[test]
fn library_atomic_rename_refusal_cleans_the_temp_it_created() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    use zio_core::bytecode::run_source;

    // The target path is a directory: the temp is created and written,
    // then the rename refuses (invalid-input). The pre-commit failure
    // must remove the temp this call created and leave the directory.
    let host = Arc::new(BufferIoHost::with_files(vec![(
        "/mods/std/src/io.zio".to_string(),
        ZIO_IO_SOURCE.to_string(),
    )]));
    host.make_dir("/dir", false).unwrap();
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();
    let error = run_source(
        &ctx,
        "atomic-rename-refusal",
        r#"
(require [std/io :refer [write-text]])
(write-text "/dir" "replacement" :mode :atomic)
"#,
    )
    .unwrap_err();
    assert_class(&error, "invalid-input");
    assert_eq!(host.stat_path("/dir").unwrap().kind, EntryKind::Directory);
    assert!(!host.file_exists("/dir.zio-atomic-1").unwrap());
}

#[test]
fn library_atomic_write_refusal_cleans_the_temp_it_created() {
    use zio_core::bootstrap::{ModuleRoots, language_context_with_io};
    use zio_core::bytecode::run_source;

    // Quota sized to the module fixture plus the original target only:
    // the temp's flush commit breaches, and the pre-commit failure must
    // remove the temp while the original bytes stay byte-identical.
    let module_bytes = ZIO_IO_SOURCE.len() as u64;
    let host = Arc::new(BufferIoHost::with_quota(module_bytes + 8));
    host.write_file_bytes("/mods/std/src/io.zio", ZIO_IO_SOURCE.as_bytes())
        .unwrap();
    host.write_file_bytes("/data.txt", b"original").unwrap();
    let roots = ModuleRoots::new_with_io(vec!["/mods".into()], host.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, Arc::clone(&host) as Arc<dyn IoHost>).unwrap();
    let error = run_source(
        &ctx,
        "atomic-write-refusal",
        r#"
(require [std/io :refer [write-text]])
(write-text "/data.txt" "replacement" :mode :atomic)
"#,
    )
    .unwrap_err();
    assert_class(&error, "quota exceeded");
    assert_eq!(host.read_file_bytes("/data.txt").unwrap(), b"original");
    assert!(!host.file_exists("/data.txt.zio-atomic-1").unwrap());
}
