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
}

/// Byte-level file endpoints (I02 protocol). A separate trait, not default
/// methods on [`IoHost`]: hosts that cannot offer byte access simply don't
/// implement it, so wrapper hosts can never silently inherit a refusing
/// default where they meant to delegate. Semantics (spec 2026-11-03 §1):
/// partial counts are returned as-is, `0` means the offset reached end of
/// file, short writes report how much landed, and errors never pretend a
/// full transfer succeeded.
/// Port open modes (Port spec §1): read requires the file to exist,
/// write creates-or-truncates, append positions the cursor at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortMode {
    Read,
    Write,
    Append,
}

/// What a port reads and writes. Native ports hold the file handle;
/// memory ports share the virtual table with [`BufferIoHost`], so a port
/// and `read-bytes` observe the same bytes.
#[derive(Debug)]
pub enum PortSource {
    File(std::fs::File),
    Memory {
        table: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        path: String,
        mode: PortMode,
    },
}

/// The state behind a [`Value::Port`](crate::value::Value::Port): cursor,
/// closed flag, and the underlying source. Port operations are the only
/// writers; `closed` makes double-close and stale-use observable.
#[derive(Debug)]
pub struct PortState {
    pub closed: bool,
    pub cursor: u64,
    pub source: PortSource,
}

impl PortState {
    /// Read up to `len` bytes at the cursor, advancing it by the count.
    pub fn read(&mut self, len: usize) -> Result<Vec<u8>, EvalError> {
        if self.closed {
            return Err(EvalError::custom("port operation on closed port"));
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        match &mut self.source {
            PortSource::File(file) => {
                use std::io::{Read, Seek, SeekFrom};
                file.seek(SeekFrom::Start(self.cursor))
                    .map_err(|e| EvalError::custom(format!("port read: {e}")))?;
                let mut buf = vec![0u8; len];
                let mut total = 0;
                while total < len {
                    match file.read(&mut buf[total..]) {
                        Ok(0) => break,
                        Ok(n) => total += n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(EvalError::custom(format!("port read: {e}"))),
                    }
                }
                buf.truncate(total);
                self.cursor += total as u64;
                Ok(buf)
            }
            PortSource::Memory { table, path, .. } => {
                let t = table.lock();
                let data = t
                    .get(path)
                    .ok_or_else(|| EvalError::custom(format!("port read: {path}: no such file")))?;
                let start = usize::try_from(self.cursor).unwrap_or(data.len());
                if start >= data.len() {
                    return Ok(Vec::new());
                }
                let end = (start + len).min(data.len());
                let out = data[start..end].to_vec();
                self.cursor += (end - start) as u64;
                Ok(out)
            }
        }
    }

    /// Write all bytes at the cursor (append ports re-anchor to the end
    /// first), advancing the cursor by the count.
    pub fn write(&mut self, bytes: &[u8]) -> Result<usize, EvalError> {
        if self.closed {
            return Err(EvalError::custom("port operation on closed port"));
        }
        if bytes.is_empty() {
            return Ok(0);
        }
        match &mut self.source {
            PortSource::File(file) => {
                use std::io::{Seek, SeekFrom, Write};
                file.seek(SeekFrom::Start(self.cursor))
                    .map_err(|e| EvalError::custom(format!("port write: {e}")))?;
                file.write_all(bytes)
                    .map_err(|e| EvalError::custom(format!("port write: {e}")))?;
                file.flush()
                    .map_err(|e| EvalError::custom(format!("port write: {e}")))?;
                self.cursor += bytes.len() as u64;
                Ok(bytes.len())
            }
            PortSource::Memory { table, path, mode } => {
                let mut t = table.lock();
                if *mode == PortMode::Read {
                    return Err(EvalError::custom(format!(
                        "port write: {path} is open read-only"
                    )));
                }
                let data = t.entry(path.clone()).or_default();
                if *mode == PortMode::Append {
                    self.cursor = data.len() as u64;
                }
                let start = usize::try_from(self.cursor).map_err(|_| {
                    EvalError::custom(format!("port write: {path}: cursor beyond range"))
                })?;
                if start > data.len() {
                    data.resize(start, 0);
                }
                let end = start + bytes.len();
                if end > data.len() {
                    data.resize(end, 0);
                }
                data[start..end].copy_from_slice(bytes);
                self.cursor = end as u64;
                Ok(bytes.len())
            }
        }
    }

    /// Close idempotently; `true` on the first close, `false` when
    /// already closed (observable, never a repeated release).
    pub fn close(&mut self) -> bool {
        if self.closed {
            return false;
        }
        self.closed = true;
        true
    }
}

pub trait ByteFileHost: IoHost {
    /// Read at most `buf.len()` bytes starting at `offset`; returns the
    /// number actually read (0 once at or past end of file).
    fn read_bytes(&self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, EvalError>;
    /// Write `bytes` starting at `offset`; returns the number actually
    /// written. Overwrites in place; extending is backend-defined.
    fn write_bytes(&self, path: &str, offset: u64, bytes: &[u8]) -> Result<usize, EvalError>;
    /// Current byte length of the file.
    fn file_length(&self, path: &str) -> Result<u64, EvalError>;
    /// Open a cursor-typed port over the same storage the byte endpoints
    /// address (Port spec §1).
    fn open_port(&self, path: &str, mode: PortMode) -> Result<PortState, EvalError>;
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
}

impl ByteFileHost for StdIoHost {
    fn read_bytes(&self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, EvalError> {
        use std::io::{Read, Seek, SeekFrom};
        if buf.is_empty() {
            return Ok(0);
        }
        let mut file = std::fs::File::open(path)
            .map_err(|e| EvalError::custom(format!("cannot read {path}: {e}")))?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| EvalError::custom(format!("cannot seek {path}: {e}")))?;
        let mut total = 0;
        while total < buf.len() {
            match file.read(&mut buf[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(EvalError::custom(format!("cannot read {path}: {e}"))),
            }
        }
        Ok(total)
    }

    fn write_bytes(&self, path: &str, offset: u64, bytes: &[u8]) -> Result<usize, EvalError> {
        use std::io::{Seek, SeekFrom, Write};
        // Opening happens even for an empty write: a 0-byte write is the
        // documented way to create (or truncate nothing of) a target.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| EvalError::custom(format!("cannot write {path}: {e}")))?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| EvalError::custom(format!("cannot seek {path}: {e}")))?;
        if bytes.is_empty() {
            return file
                .flush()
                .map_err(|e| EvalError::custom(format!("cannot write {path}: {e}")))
                .map(|_| 0);
        }
        let mut total = 0;
        while total < bytes.len() {
            match file.write(&bytes[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(EvalError::custom(format!("cannot write {path}: {e}"))),
            }
        }
        file.flush()
            .map_err(|e| EvalError::custom(format!("cannot write {path}: {e}")))?;
        Ok(total)
    }

    fn file_length(&self, path: &str) -> Result<u64, EvalError> {
        std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| EvalError::custom(format!("cannot read {path}: {e}")))
    }

    fn open_port(&self, path: &str, mode: PortMode) -> Result<PortState, EvalError> {
        let file = match mode {
            PortMode::Read => std::fs::File::open(path),
            PortMode::Write => std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path),
            PortMode::Append => std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path),
        };
        let file =
            file.map_err(|e| EvalError::custom(format!("port-open: cannot open {path}: {e}")))?;
        let cursor = match mode {
            PortMode::Append => file
                .metadata()
                .map(|m| m.len())
                .map_err(|e| EvalError::custom(format!("port-open: cannot size {path}: {e}")))?,
            _ => 0,
        };
        Ok(PortState {
            closed: false,
            cursor,
            source: PortSource::File(file),
        })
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
}

/// In-memory buffered I/O host for unit tests, REPL testing, and sandboxed
/// execution. Files live in a virtual in-memory filesystem — no real
/// filesystem access.
#[derive(Debug, Default, Clone)]
pub struct BufferIoHost {
    output: Arc<Mutex<String>>,
    input: Arc<Mutex<Vec<String>>>,
    /// Virtual file table in raw bytes (I02). The text API is a UTF-8
    /// view over this storage: reading a file that holds non-UTF-8 bytes
    /// is a named error, never a silent replacement.
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl BufferIoHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_input(input_lines: Vec<String>) -> Self {
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(input_lines)),
            files: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Pre-populate the virtual filesystem (path → content).
    pub fn with_files(files: Vec<(String, String)>) -> Self {
        BufferIoHost {
            output: Arc::new(Mutex::new(String::new())),
            input: Arc::new(Mutex::new(Vec::new())),
            files: Arc::new(Mutex::new(
                files
                    .into_iter()
                    .map(|(path, text)| (path, text.into_bytes()))
                    .collect(),
            )),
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
        let bytes = self
            .files
            .lock()
            .get(path)
            .cloned()
            .ok_or_else(|| EvalError::custom(format!("cannot read {path}: no such file")))?;
        String::from_utf8(bytes).map_err(|_| {
            EvalError::custom(format!("cannot read {path}: file holds non-UTF-8 bytes"))
        })
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.files
            .lock()
            .insert(path.to_string(), data.as_bytes().to_vec());
        Ok(())
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self.files.lock().contains_key(path))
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
        Ok(!self.files.lock().contains_key(path))
    }
}

impl ByteFileHost for BufferIoHost {
    fn read_bytes(&self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, EvalError> {
        let files = self.files.lock();
        let data = files
            .get(path)
            .ok_or_else(|| EvalError::custom(format!("cannot read {path}: no such file")))?;
        let Ok(start) = usize::try_from(offset) else {
            return Ok(0);
        };
        if start >= data.len() || buf.is_empty() {
            return Ok(0);
        }
        let end = start.saturating_add(buf.len()).min(data.len());
        buf[..end - start].copy_from_slice(&data[start..end]);
        Ok(end - start)
    }

    fn write_bytes(&self, path: &str, offset: u64, bytes: &[u8]) -> Result<usize, EvalError> {
        // An empty write still creates the entry, mirroring the Native
        // open-and-report-0 semantics.
        let mut files = self.files.lock();
        let data = files.entry(path.to_string()).or_default();
        if bytes.is_empty() {
            return Ok(0);
        }
        let Ok(start) = usize::try_from(offset) else {
            return Err(EvalError::custom(format!(
                "cannot write {path}: offset beyond addressable range"
            )));
        };
        // Zero-fill any gap when writing past the current end (pwrite
        // semantics); overwrite in place otherwise.
        if start > data.len() {
            data.resize(start, 0);
        }
        let end = start + bytes.len();
        if end > data.len() {
            data.resize(end, 0);
        }
        data[start..end].copy_from_slice(bytes);
        Ok(bytes.len())
    }

    fn file_length(&self, path: &str) -> Result<u64, EvalError> {
        let files = self.files.lock();
        files
            .get(path)
            .map(|data| data.len() as u64)
            .ok_or_else(|| EvalError::custom(format!("cannot read {path}: no such file")))
    }

    fn open_port(&self, path: &str, mode: PortMode) -> Result<PortState, EvalError> {
        {
            let mut files = self.files.lock();
            match mode {
                PortMode::Read => {
                    if !files.contains_key(path) {
                        return Err(EvalError::custom(format!(
                            "port-open: cannot open {path}: no such file"
                        )));
                    }
                }
                // Write truncates an existing entry; the file is (re)created
                // on first write, matching the File-based open semantics.
                PortMode::Write => {
                    if let Some(data) = files.get_mut(path) {
                        data.clear();
                    }
                }
                PortMode::Append => {
                    if !files.contains_key(path) {
                        return Err(EvalError::custom(format!(
                            "port-open: cannot open {path}: no such file"
                        )));
                    }
                }
            }
        }
        let cursor = match mode {
            PortMode::Append => self.file_length(path)?,
            _ => 0,
        };
        Ok(PortState {
            closed: false,
            cursor,
            source: PortSource::Memory {
                table: Arc::clone(&self.files),
                path: path.to_string(),
                mode,
            },
        })
    }
}

/// Incremental UTF-8 text adapter over byte chunks (I02 §1). A trailing
/// partial multi-byte sequence stays buffered until its continuation
/// arrives; a definite invalid sequence and an EOF-truncated tail are
/// named errors, never replacement characters. After an error the
/// accumulator's buffer state is unspecified — discard it.
#[derive(Debug, Default)]
pub struct Utf8Accumulator {
    buf: Vec<u8>,
    decoded: usize,
}

impl Utf8Accumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw bytes; returns the text of every byte that is part of a
    /// complete UTF-8 sequence at this point. An incomplete tail is kept
    /// for the next feed.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<String, EvalError> {
        self.buf.extend_from_slice(bytes);
        // One pass suffices: a validated prefix is decoded and drained,
        // leaving either an empty buffer (everything complete) or a tail
        // whose verdict error_len() already knows.
        let mut text = String::new();
        match std::str::from_utf8(&self.buf) {
            Ok(all) => {
                self.decoded += all.len();
                text.push_str(all);
                self.buf.clear();
                Ok(text)
            }
            Err(error) => {
                let valid = error.valid_up_to();
                let chunk = String::from_utf8(self.buf[..valid].to_vec())
                    .expect("validated prefix is valid UTF-8");
                self.decoded += valid;
                text.push_str(&chunk);
                self.buf.drain(..valid);
                match error.error_len() {
                    // Only an incomplete tail remains: wait for more.
                    None => Ok(text),
                    Some(_) => Err(EvalError::custom(format!(
                        "invalid-input: invalid utf-8 byte sequence at decoded offset {}",
                        self.decoded
                    ))),
                }
            }
        }
    }

    /// The stream ended: any buffered bytes were a truncated sequence.
    pub fn finish(&self) -> Result<(), EvalError> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(EvalError::custom(
                "invalid-input: stream ended inside a multi-byte utf-8 sequence",
            ))
        }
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
