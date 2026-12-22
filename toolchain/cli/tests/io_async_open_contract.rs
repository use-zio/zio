//! The async `FSOpen` lane through the REAL CLI entrypoint (ADR-091
//! §3.3): a scheduler fiber performs `FSOpen`, the perform point submits
//! to the launcher's disk worker queue and parks, the VM thread alone
//! decides the outcome, and the other fibers of the same VM keep
//! running.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Cli {
    libs: PathBuf,
    dir: PathBuf,
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("zio package lives at langs/cli below workspace root")
        .to_path_buf()
}

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

impl Cli {
    fn new() -> Self {
        let libs = workspace_root().join("libs");
        assert!(
            libs.join("std/src/io.zio").exists(),
            "std/io user library missing at {}",
            libs.join("std/src/io.zio").display()
        );
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "zio_io_async_contract_{}_{}",
            std::process::id(),
            id
        ));
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        Cli { libs, dir }
    }

    fn run(&self, script: &str) -> (bool, String, String) {
        let path = self.dir.join("script.zio");
        std::fs::write(&path, script).expect("write script");
        let output = Command::new(env!("CARGO_BIN_EXE_zio"))
            .arg("--lib-dir")
            .arg(&self.libs)
            .arg(&path)
            .output()
            .expect("run zio");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

fn expect_lines(name: &str, out: &str, lines: &[&str]) {
    let produced: Vec<&str> = out.lines().collect();
    assert_eq!(
        produced.len(),
        lines.len(),
        "{name}: expected {lines:?}, got {produced:?}"
    );
    for (got, want) in produced.iter().zip(lines.iter()) {
        assert_eq!(got, want, "{name}: expected {lines:?}, got {produced:?}");
    }
}

/// The parked lane end to end: two fibers on one VM — one opens a file
/// (the disk worker does the open), the other keeps running while the
/// open is in flight — then the opened stream reads and closes, and the
/// wait table drains.
#[test]
fn native_cli_async_fsopen_parks_delivers_and_keeps_the_vm_running() {
    let cli = Cli::new();
    std::fs::write(cli.dir.join("data.txt"), b"payload").expect("seed file");
    let (ok, out, err) = cli.run(
        r#"(require [std/io :refer [open-file read-chunk close]])
(def s (scheduler-new))
(def progress 0)
(scheduler-spawn! s (fn () (perform 'sleep 30) (set! progress 1) (println "B-ran")))
(scheduler-spawn! s (fn ()
  (let ((f (open-file "data.txt" :read)))
    (println "A-opened")
    (println (buffer-length (read-chunk f 64)))
    (close f))))
(scheduler-run! s)
(println (if (= progress 1) "progress-ok" "progress-missed"))
(println (count (scheduler-wait-requests s)))
"#,
    );
    assert!(ok, "the async open failed: {out}{err}");
    // The disk worker's open is fast, so the two fibers' print order is
    // scheduling-dependent; what the contract fixes is that BOTH ran to
    // completion on one VM while the open was in flight, the opened
    // stream read the real bytes, and no wait record leaked. (The
    // deterministic same-VM-progress proof is the gated-backend core
    // contract, `async_fs_open_contract.rs`.)
    for marker in ["B-ran", "A-opened", "7", "progress-ok", "0"] {
        assert!(
            out.contains(marker),
            "the transcript must contain {marker:?}, got: {out}"
        );
    }
    assert_eq!(
        std::fs::read(cli.dir.join("data.txt")).expect("seed file"),
        b"payload"
    );
}

/// Write mode through the parked lane, then read back through it: the
/// bytes land and the second fiber's read sees them.
#[test]
fn native_cli_async_fsopen_write_then_read_round_trips_real_bytes() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [std/io :refer [open-file write-all read-chunk close]])
(def w (scheduler-new))
(scheduler-spawn! w (fn ()
  (let ((f (open-file "out.txt" :write)))
    (write-all f (bytes [104 105]))
    (close f))))
(scheduler-run! w)
(def r (scheduler-new))
(scheduler-spawn! r (fn ()
  (let ((f (open-file "out.txt" :read)))
    (println (buffer-length (read-chunk f 8)))
    (close f))))
(scheduler-run! r)
(println "drained")
"#,
    );
    assert!(ok, "the async write/read failed: {out}{err}");
    expect_lines("async-write", &out, &["2", "drained"]);
    assert_eq!(
        std::fs::read(cli.dir.join("out.txt")).expect("written bytes"),
        b"hi"
    );
}

/// A missing file through the parked lane is a TYPED refusal inside the
/// fiber's own `try` — the same class the synchronous substrate raises —
/// and the run still succeeds end to end.
#[test]
fn native_cli_async_fsopen_missing_file_refuses_typed() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [std/io :refer [open-file]])
(def s (scheduler-new))
(def caught nil)
(scheduler-spawn! s (fn ()
  (set! caught
    (try (do (open-file "missing.txt" :read) "opened")
      (catch any e (str e))))))
(scheduler-run! s)
(println caught)
"#,
    );
    assert!(ok, "the refused open failed the run: {out}{err}");
    assert!(
        out.contains("artifact-unavailable"),
        "the typed refusal surfaces, got: {out}"
    );
}

/// A user handler that forwards `FSOpen` from inside its clause keeps
/// the SYNCHRONOUS root fallback: the async seam never parks under a
/// live pending exit (that would drop the forwarding delivery). The run
/// completing with the forwarded content IS the guard's proof.
#[test]
fn native_cli_async_fsopen_user_forwarding_keeps_the_synchronous_fallback() {
    let cli = Cli::new();
    std::fs::write(cli.dir.join("fwd.txt"), b"forwarded").expect("seed file");
    let (ok, out, err) = cli.run(
        r#"(require [std/io :refer [open-file FSOpen read-chunk close]])
(def s (scheduler-new))
(def kind nil)
(scheduler-spawn! s (fn ()
  (set! kind
    (handle
      (let ((f (open-file "fwd.txt" :read)))
        (let ((chunk (read-chunk f 64)))
          (close f)
          (buffer-length chunk)))
      (FSOpen (ev)
        (resume (perform (make-instance FSOpen
                          :path (slot-value ev :path)
                          :mode (slot-value ev :mode)))))))))
(scheduler-run! s)
(println kind)
"#,
    );
    assert!(ok, "the forwarding run failed: {out}{err}");
    expect_lines("async-forward", &out, &["9"]);
}

/// The REAL read lane (ADR-091 §3.3): the file is opened OUTSIDE the
/// scheduler — the synchronous face, so no `FSOpen` appears in this
/// transcript — and the scheduler fiber reads it through the
/// `read-chunk` generic. The read parks on the disk worker queue, the
/// sibling fiber of the SAME VM keeps running while the read is
/// outstanding, and the read delivers the REAL bytes when it returns.
#[test]
fn native_cli_async_read_chunk_parks_and_delivers_real_bytes() {
    let cli = Cli::new();
    std::fs::write(cli.dir.join("data.txt"), b"payload").expect("seed file");
    let (ok, out, err) = cli.run(
        r#"(require [std/io :refer [open-file read-chunk close]])
(def f (open-file "data.txt" :read))
(def s (scheduler-new))
(def progress 0)
(scheduler-spawn! s (fn ()
  (let ((chunk (read-chunk f 64)))
    (println (if (= progress 1) "progress-ok" "progress-missed"))
    (println (buffer-length chunk))
    (println (buffer->string chunk)))))
(scheduler-spawn! s (fn () (set! progress 1) (println "B-ran")))
(scheduler-run! s)
(close f)
(println (count (scheduler-wait-requests s)))
"#,
    );
    assert!(ok, "the async read failed: {out}{err}");
    // The sibling fiber is ahead of the parked reader in the ready
    // queue, so its progress is a FIXED order: the read cannot return
    // before the sibling ran.
    expect_lines(
        "async-read",
        &out,
        &["B-ran", "progress-ok", "7", "payload", "0"],
    );
    assert_eq!(
        std::fs::read(cli.dir.join("data.txt")).expect("seed file"),
        b"payload"
    );
}

/// The REAL write lane: the file is opened outside the scheduler (the
/// synchronous face, no `FSOpen` in this transcript) and the scheduler
/// fiber writes it through the `write-all` generic. The write parks on
/// the disk worker queue, the sibling fiber of the SAME VM runs while
/// the write is outstanding, and the bytes land on disk.
#[test]
fn native_cli_async_write_all_parks_and_writes_real_bytes() {
    let cli = Cli::new();
    let (ok, out, err) = cli.run(
        r#"(require [std/io :refer [open-file write-all close]])
(def f (open-file "out.txt" :write))
(def s (scheduler-new))
(def progress 0)
(scheduler-spawn! s (fn ()
  (println (write-all f (bytes "hi")))
  (println (if (= progress 1) "progress-ok" "progress-missed"))))
(scheduler-spawn! s (fn () (set! progress 1) (println "B-ran")))
(scheduler-run! s)
(close f)
(println (count (scheduler-wait-requests s)))
"#,
    );
    assert!(ok, "the async write failed: {out}{err}");
    expect_lines("async-write", &out, &["B-ran", "2", "progress-ok", "0"]);
    assert_eq!(
        std::fs::read(cli.dir.join("out.txt")).expect("written bytes"),
        b"hi"
    );
}

/// A DIRECT file-path operation (no stream, no open) through the same
/// VM: `file-exists?` and `stat` are FS effects that park on the disk
/// worker queue. The sibling fiber of the SAME VM runs before the
/// parked path op answers, and the answer is the REAL one — the file
/// exists and its size is the size on disk.
#[test]
fn native_cli_async_path_op_parks_and_delivers_the_real_answer() {
    let cli = Cli::new();
    std::fs::write(cli.dir.join("data.txt"), b"payload").expect("seed file");
    let (ok, out, err) = cli.run(
        r#"(require [std/io :refer [file-exists? stat]])
(def s (scheduler-new))
(def progress 0)
(scheduler-spawn! s (fn ()
  (println (if (file-exists? "data.txt") "exists" "missing"))
  (println (get (stat "data.txt") :size))
  (println (if (= progress 1) "progress-ok" "progress-missed"))))
(scheduler-spawn! s (fn () (set! progress 1) (println "B-ran")))
(scheduler-run! s)
(println (count (scheduler-wait-requests s)))
"#,
    );
    assert!(ok, "the async path op failed: {out}{err}");
    expect_lines(
        "async-path-op",
        &out,
        &["B-ran", "exists", "7", "progress-ok", "0"],
    );
}
