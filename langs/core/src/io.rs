use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::error::EvalError;

/// Host I/O interface for decoupling output, input, and file access
/// from std::io. Permits output capturing in tests, WASM embeddings,
/// and sandbox environments (ADR-011).
pub trait IoHost: Send + Sync {
    fn print(&self, msg: &str) -> Result<(), EvalError>;
    fn println(&self, msg: &str) -> Result<(), EvalError>;
    fn read_line(&self) -> Result<String, EvalError>;

    /// Working directory used to resolve relative paths. Sandboxed hosts
    /// may return an error to disallow path resolution.
    fn current_dir(&self) -> Result<String, EvalError>;
    /// Read an entire file as a string.
    fn read_file(&self, path: &str) -> Result<String, EvalError>;
    /// Write a string to a file.
    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError>;
    /// Check whether a file exists.
    fn file_exists(&self, path: &str) -> Result<bool, EvalError>;

    /// Canonical authority identity. Hosts without filesystem authority refuse.
    fn canonicalize_path(&self, _path: &str) -> Result<String, EvalError> {
        Err(EvalError::custom("host does not grant path resolution"))
    }

    fn is_directory(&self, _path: &str) -> Result<bool, EvalError> {
        Err(EvalError::custom(
            "host does not grant directory inspection",
        ))
    }

    // ── Byte files (ADR-046 I/O 统一模型: 字节与文本并重) ────────────
    //
    // The text methods above keep their frozen UTF-8 semantics; these are
    // the byte-faithful counterparts. Like `canonicalize_path`/`is_directory`,
    // the defaults are named refusals: a host that cannot serve bytes says
    // so instead of guessing.

    /// Read an entire file as bytes. Binary payloads (images, fonts,
    /// models) must not pass through a string round trip.
    fn read_file_bytes(&self, _path: &str) -> Result<Vec<u8>, EvalError> {
        Err(EvalError::custom("host does not grant byte file access"))
    }

    /// Write bytes to a file.
    fn write_file_bytes(&self, _path: &str, _data: &[u8]) -> Result<(), EvalError> {
        Err(EvalError::custom("host does not grant byte file write"))
    }

    // ── Mirror resource view (ADR-046 镜像挂载) ──────────────────────
    //
    // Mirror data access, not a filesystem grant: the capability gate
    // passes these through, and only a host that mounts a mirror answers.

    /// Read one mirror resource by archive entry name. A miss is a
    /// not-found error and never falls back to the host filesystem.
    fn read_resource(&self, _name: &str) -> Result<Vec<u8>, EvalError> {
        Err(EvalError::custom("host does not mount a resource mirror"))
    }

    /// Every mirror resource entry name, sorted.
    fn list_resources(&self) -> Result<Vec<String>, EvalError> {
        Err(EvalError::custom("host does not mount a resource mirror"))
    }
}

/// Standard I/O host using std::io stdout/stdin and the real filesystem.
#[derive(Debug, Default, Clone)]
pub struct StdIoHost;

impl IoHost for StdIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        use std::io::Write;
        print!("{msg}");
        std::io::stdout()
            .flush()
            .map_err(|e| EvalError::custom(format!("stdout flush error: {e}")))
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        println!("{msg}");
        Ok(())
    }

    fn read_line(&self) -> Result<String, EvalError> {
        let mut buffer = String::new();
        std::io::stdin()
            .read_line(&mut buffer)
            .map_err(|e| EvalError::custom(format!("stdin read error: {e}")))?;
        Ok(buffer)
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| EvalError::custom(format!("cannot get cwd: {e}")))
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        std::fs::read_to_string(path)
            .map_err(|e| EvalError::custom(format!("cannot read {path}: {e}")))
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        std::fs::write(path, data)
            .map_err(|e| EvalError::custom(format!("cannot write {path}: {e}")))
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(std::path::Path::new(path).exists())
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        std::fs::canonicalize(path)
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| EvalError::custom(format!("cannot canonicalize {path}: {e}")))
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        Ok(std::fs::metadata(path)
            .map_err(|e| EvalError::custom(format!("cannot inspect {path}: {e}")))?
            .is_dir())
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        std::fs::read(path).map_err(|e| EvalError::custom(format!("cannot read {path}: {e}")))
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        std::fs::write(path, data)
            .map_err(|e| EvalError::custom(format!("cannot write {path}: {e}")))
    }
}

/// StdIoHost that records what the program prints instead of forwarding
/// it to the real stdout. The framed runner's envelope carries the output,
/// so a worker consuming frames reads a stream whose every line is a
/// frame — a noisy candidate cannot pollute it, and its output is not
/// lost either.
#[derive(Debug, Default, Clone)]
pub struct CapturingIoHost {
    output: Arc<Mutex<String>>,
}

impl CapturingIoHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything the program printed so far, in print order.
    pub fn text(&self) -> String {
        self.output.lock().clone()
    }
}

impl IoHost for CapturingIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.output.lock().push_str(msg);
        Ok(())
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        let mut output = self.output.lock();
        output.push_str(msg);
        output.push('\n');
        Ok(())
    }

    fn read_line(&self) -> Result<String, EvalError> {
        StdIoHost.read_line()
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        StdIoHost.current_dir()
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        StdIoHost.read_file(path)
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        StdIoHost.write_file(path, data)
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        StdIoHost.file_exists(path)
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        StdIoHost.canonicalize_path(path)
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        StdIoHost.is_directory(path)
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        StdIoHost.read_file_bytes(path)
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        StdIoHost.write_file_bytes(path, data)
    }
}

/// The session substrate's file table: bytes plus the workspace quota
/// state (ADR-046 会话工作区: 可写、限额). The quota and the running
/// total live inside the shared table so every fork of the host — and
/// therefore every run of the session — accounts against the same budget.
#[derive(Debug, Default, Clone)]
struct FileTable {
    entries: HashMap<String, Vec<u8>>,
    /// Total-bytes ceiling across the table. `None` = unbounded (the
    /// historical sandbox behavior).
    quota: Option<u64>,
    /// Total bytes currently stored.
    used: u64,
}

impl FileTable {
    /// Charge `incoming` bytes for `path`, accounting for a replacement.
    /// Typed [`EvalError::QuotaExceeded`] on breach; the table is left
    /// untouched on refusal.
    fn checked_insert(&mut self, path: &str, data: Vec<u8>) -> Result<(), EvalError> {
        let Some(quota) = self.quota else {
            self.used += data.len() as u64;
            self.entries.insert(path.to_string(), data);
            return Ok(());
        };
        let replaced = self
            .entries
            .get(path)
            .map(|old| old.len() as u64)
            .unwrap_or(0);
        let after = self.used - replaced + data.len() as u64;
        if after > quota {
            return Err(EvalError::quota_exceeded(self.used, quota));
        }
        self.used = after;
        self.entries.insert(path.to_string(), data);
        Ok(())
    }
}

/// In-memory buffered I/O host for unit tests, REPL testing, and sandboxed
/// execution. Files live in a virtual in-memory filesystem — no real
/// filesystem access. The table stores bytes (ADR-046 字节文件); the text
/// methods are UTF-8 wrappers over it, so a byte file read through
/// `read_file` is a typed [`EvalError::EncodingError`], never a lossy
/// replacement.
#[derive(Debug, Default, Clone)]
pub struct BufferIoHost {
    output: Arc<Mutex<String>>,
    input: Arc<Mutex<Vec<String>>>,
    files: Arc<Mutex<FileTable>>,
}

impl BufferIoHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_input(input_lines: Vec<String>) -> Self {
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(input_lines)),
            files: Arc::new(Mutex::new(FileTable::default())),
        }
    }

    /// Pre-populate the virtual filesystem (path → content).
    pub fn with_files(files: Vec<(String, String)>) -> Self {
        let mut table = FileTable::default();
        for (path, content) in files {
            table.entries.insert(path, content.into_bytes());
        }
        table.used = table.entries.values().map(|bytes| bytes.len() as u64).sum();
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(Vec::new())),
            files: Arc::new(Mutex::new(table)),
        }
    }

    /// An empty workspace with a total-bytes quota (ADR-046 会话工作区:
    /// 可写、限额). Every write — text or bytes, on this host or any fork
    /// sharing its table — accounts against the same ceiling; a breach is
    /// the typed [`EvalError::QuotaExceeded`], and the refused write
    /// leaves the table untouched.
    pub fn with_quota(max_bytes: u64) -> Self {
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(Vec::new())),
            files: Arc::new(Mutex::new(FileTable {
                quota: Some(max_bytes),
                ..FileTable::default()
            })),
        }
    }

    /// The configured byte quota, if any.
    pub fn quota(&self) -> Option<u64> {
        self.files.lock().quota
    }

    /// A fork that keeps this host's virtual filesystem but starts from
    /// clean output and input buffers. The harness uses this to make the
    /// file map a session-level substrate while every run of the session
    /// still begins with empty stdout capture and an empty stdin queue —
    /// files persist across runs, streams never do. The quota state rides
    /// in the shared table, so forks of one workspace are one budget.
    pub fn fork_with_shared_files(&self) -> Self {
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(Vec::new())),
            files: Arc::clone(&self.files),
        }
    }

    pub fn get_output(&self) -> String {
        self.output.lock().clone()
    }

    pub fn clear_output(&self) {
        self.output.lock().clear();
    }

    pub fn push_input(&self, line: impl Into<String>) {
        self.input.lock().push(line.into());
    }
}

impl IoHost for BufferIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.output.lock().push_str(msg);
        Ok(())
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        let mut out = self.output.lock();
        out.push_str(msg);
        out.push('\n');
        Ok(())
    }

    fn read_line(&self) -> Result<String, EvalError> {
        let mut in_queue = self.input.lock();
        if in_queue.is_empty() {
            Err(EvalError::custom("BufferIoHost: end of input stream"))
        } else {
            Ok(in_queue.remove(0))
        }
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        Err(EvalError::custom(
            "BufferIoHost: sandboxed, no working directory",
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
        Ok(self.files.lock().entries.contains_key(path))
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        self.files
            .lock()
            .entries
            .get(path)
            .cloned()
            .ok_or_else(|| EvalError::custom(format!("cannot read {path}: no such file")))
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        self.files.lock().checked_insert(path, data.to_vec())
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        if !path.starts_with('/') {
            return Err(EvalError::custom("virtual paths must be absolute"));
        }
        let mut components = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if components.pop().is_none() {
                        return Err(EvalError::custom("virtual path escapes root"));
                    }
                }
                part => components.push(part),
            }
        }
        if components.is_empty() {
            Ok("/".into())
        } else {
            Ok(format!("/{}", components.join("/")))
        }
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        self.canonicalize_path(path)?;
        Ok(!self.files.lock().entries.contains_key(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_buffer_io_host() {
        let io = BufferIoHost::with_input(vec!["hello\n".to_string()]);
        io.print("Foo ").unwrap();
        io.println("Bar").unwrap();

        assert_eq!(io.get_output(), "Foo Bar\n");
        assert_eq!(io.read_line().unwrap(), "hello\n");
        assert!(io.read_line().is_err());
    }

    #[test]
    fn test_buffer_io_host_virtual_files() {
        let io = BufferIoHost::new();
        assert!(!io.file_exists("v.zio").unwrap());
        io.write_file("v.zio", "(def x 1)").unwrap();
        assert!(io.file_exists("v.zio").unwrap());
        assert_eq!(io.read_file("v.zio").unwrap(), "(def x 1)");
        assert!(io.current_dir().is_err(), "sandboxed host has no cwd");
    }
}

#[test]
fn virtual_paths_are_canonicalized_independently_of_host_os() {
    let io = BufferIoHost::new();
    assert_eq!(
        io.canonicalize_path("/zio/apps/demo/../site/./index.zio")
            .unwrap(),
        "/zio/apps/site/index.zio"
    );
    assert_eq!(io.canonicalize_path("/").unwrap(), "/");
    assert!(io.canonicalize_path("zio/apps").is_err());
    assert!(io.canonicalize_path("/../escape").is_err());
}
