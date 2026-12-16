// The WASI runtime — the only target that depends on nothing but WASI
// imports. It never opens the browser `wasm` feature, so no js-sys or
// globalThis ends up in the module. The application payload is injected
// into a reserved data segment by `zio build --target wasm-wasi`, since
// WASI gives a module no way to read its own file; that keeps the
// artifact a single self-contained .wasm.
//
// File authority is descriptor-relative, like the native host's openat
// boundary: walk every path component from an ambient preopen down to
// the granted root and the target with path_open, never by re-resolving
// a path string. A `--grant` can therefore only narrow the preopen.
// std has no directory-relative open on WASI preview1, so the few calls
// the boundary needs are imported directly instead of pulling a crate.
use std::fs::File;
use std::io::{Read as _, Seek as _, Write as _};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use zio_core::bundle::{fnv1a, run_payload_with};
use zio_core::error::EvalError;
use zio_core::io::{EntryKind, EntryMeta, HostStream, IoHost, OpenMode, StreamPos};

// wasm-ld defines the initial allocator heap as [__heap_base, __heap_end).
// `zio build --target wasm-wasi` raises the module's initial memory to
// cover the payload placed above __heap_end, so the only other place the
// allocator can draw from is memory.grow, whose base is the current
// memory end, at or above payload_end.
unsafe extern "C" {
    static __heap_base: u8;
    static __heap_end: u8;
}

/// Filled by `zio build --target wasm-wasi` with the payload's linear
/// memory offset, length and FNV-1a checksum. Kept as initialized data
/// so the CLI can find the marker and patch this same-sized slot
/// without rebuilding.
#[used]
static PAYLOAD_SLOT: [u8; 24] = *b"ZIOPAYLD\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";

#[derive(Clone, Copy)]
struct PayloadSlot {
    offset: usize,
    len: usize,
    checksum: u64,
}

fn payload_slot() -> PayloadSlot {
    let slot = std::ptr::addr_of!(PAYLOAD_SLOT) as *const u8;
    let mut meta = [0u8; 16];
    // Volatile: the bytes are changed in the wasm data segment, so the
    // compiler must not fold the template's zeros into the binary.
    for (index, byte) in meta.iter_mut().enumerate() {
        *byte = unsafe { std::ptr::read_volatile(slot.add(8 + index)) };
    }
    PayloadSlot {
        offset: u32::from_le_bytes([meta[0], meta[1], meta[2], meta[3]]) as usize,
        len: u32::from_le_bytes([meta[4], meta[5], meta[6], meta[7]]) as usize,
        checksum: u64::from_le_bytes([
            meta[8], meta[9], meta[10], meta[11], meta[12], meta[13], meta[14], meta[15],
        ]),
    }
}

/// Fail closed if the injected payload overlaps the allocator's heap.
/// wasi-libc's allocator starts with [__heap_base, __heap_end) and grows
/// only through memory.grow, whose returned base is the current linear
/// memory end (at or above payload_end once initial memory covers it);
/// the payload lives in the gap above __heap_end, so no allocation can
/// return addresses inside it.
fn verify_payload_region(slot: PayloadSlot) {
    if slot.len == 0 {
        return;
    }
    let heap_base = std::ptr::addr_of!(__heap_base) as usize;
    let heap_end = std::ptr::addr_of!(__heap_end) as usize;
    let mem_end = {
        #[cfg(target_arch = "wasm32")]
        {
            core::arch::wasm32::memory_size(0) * 65536
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            usize::MAX
        }
    };
    let payload_end = slot.offset.checked_add(slot.len);
    if heap_base > heap_end
        || slot.offset < heap_end
        || !payload_end.is_some_and(|end| end <= mem_end)
    {
        eprintln!("zio-wasi: the injected payload overlaps the runtime heap");
        std::process::exit(2);
    }
}

fn payload_text(slot: PayloadSlot) -> &'static str {
    if slot.len == 0 {
        return "";
    }
    let bytes = unsafe { std::slice::from_raw_parts(slot.offset as *const u8, slot.len) };
    std::str::from_utf8(bytes).expect("WASI payload is UTF-8")
}

#[link(wasm_import_module = "wasi_snapshot_preview1")]
unsafe extern "C" {
    fn fd_prestat_get(fd: i32, buf: *mut u8) -> i32;
    fn fd_prestat_dir_name(fd: i32, path: *mut u8, len: i32) -> i32;
    fn fd_fdstat_get(fd: i32, buf: *mut u8) -> i32;
    fn path_open(
        dirfd: i32,
        dirflags: i32,
        path: *const u8,
        path_len: i32,
        oflags: i32,
        rights_base: i64,
        rights_inheriting: i64,
        fdflags: i32,
        opened: *mut i32,
    ) -> i32;
    fn fd_filestat_get(fd: i32, buf: *mut u8) -> i32;
    fn path_filestat_get(
        dirfd: i32,
        flags: i32,
        path: *const u8,
        path_len: i32,
        buf: *mut u8,
    ) -> i32;
    fn path_create_directory(dirfd: i32, path: *const u8, path_len: i32) -> i32;
    fn path_remove_directory(dirfd: i32, path: *const u8, path_len: i32) -> i32;
    fn path_unlink_file(dirfd: i32, path: *const u8, path_len: i32) -> i32;
    fn path_rename(
        old_fd: i32,
        old_path: *const u8,
        old_path_len: i32,
        new_fd: i32,
        new_path: *const u8,
        new_path_len: i32,
    ) -> i32;
}

const ERRNO_SUCCESS: i32 = 0;
const ERRNO_ACCES: i32 = 2;
const ERRNO_EXIST: i32 = 20;
const ERRNO_ISDIR: i32 = 31;
const ERRNO_LOOP: i32 = 32;
const ERRNO_NOENT: i32 = 44;
const ERRNO_NOTDIR: i32 = 54;
const ERRNO_PERM: i32 = 63;
const ERRNO_NOTCAPABLE: i32 = 76;
const ERRNO_NOTEMPTY: i32 = 55;

/// Offsets inside the preview1 `filestat` record: dev, ino, filetype,
/// nlink, size, atim, mtim, ctim.
const FILETYPE_INDEX: usize = 16;
const FILESTAT_SIZE_INDEX: usize = 32;
const FILESTAT_MTIM_INDEX: usize = 48;

const OFLAGS_CREAT: i32 = 1;
const OFLAGS_DIRECTORY: i32 = 2;
const OFLAGS_EXCL: i32 = 4;
const OFLAGS_TRUNC: i32 = 8;
const FDFLAGS_APPEND: i32 = 1;
const LOOKUP_NOFOLLOW: i32 = 0;
const FILETYPE_DIRECTORY: u8 = 3;
const FILETYPE_REGULAR_FILE: u8 = 4;
const FILETYPE_SYMBOLIC_LINK: u8 = 7;

const FD_DATASYNC: i64 = 1 << 0;
const FD_READ: i64 = 1 << 1;
const FD_SEEK: i64 = 1 << 2;
const FD_FDSTAT_SET_FLAGS: i64 = 1 << 3;
const FD_SYNC: i64 = 1 << 4;
const FD_TELL: i64 = 1 << 5;
const FD_WRITE: i64 = 1 << 6;
const FD_ALLOCATE: i64 = 1 << 8;
const PATH_CREATE_DIRECTORY: i64 = 1 << 9;
const PATH_CREATE_FILE: i64 = 1 << 10;
const PATH_OPEN: i64 = 1 << 13;
const FD_READDIR: i64 = 1 << 14;
const PATH_RENAME_SOURCE: i64 = 1 << 16;
const PATH_RENAME_TARGET: i64 = 1 << 17;
const PATH_FILESTAT_GET: i64 = 1 << 18;
const PATH_FILESTAT_SET_SIZE: i64 = 1 << 19;
const FD_FILESTAT_GET: i64 = 1 << 21;
const FD_FILESTAT_SET_SIZE: i64 = 1 << 22;
const PATH_REMOVE_DIRECTORY: i64 = 1 << 25;
const PATH_UNLINK_FILE: i64 = 1 << 26;

/// Rights a directory fd itself needs to open and inspect children.
/// Data rights (FD_READ/FD_WRITE/FD_DATASYNC) stay out: a directory has
/// no byte stream, and runtimes map them to a read-write directory open.
const DIR_RIGHTS: i64 = FD_READDIR
    | FD_FILESTAT_GET
    | FD_FDSTAT_SET_FLAGS
    | PATH_OPEN
    | PATH_FILESTAT_GET
    | PATH_CREATE_FILE
    | PATH_CREATE_DIRECTORY
    | PATH_UNLINK_FILE
    | PATH_REMOVE_DIRECTORY
    | PATH_RENAME_SOURCE
    | PATH_RENAME_TARGET
    | PATH_FILESTAT_SET_SIZE;

/// Rights handed down to children; intersected with the preopen's
/// inheriting set, so this is a ceiling and never a widening.
const CHILD_RIGHTS: i64 = DIR_RIGHTS
    | FD_DATASYNC
    | FD_READ
    | FD_SEEK
    | FD_SYNC
    | FD_TELL
    | FD_WRITE
    | FD_ALLOCATE
    | FD_FILESTAT_SET_SIZE;

const FILE_READ_RIGHTS: i64 =
    FD_READ | FD_SEEK | FD_TELL | FD_FILESTAT_GET | FD_FDSTAT_SET_FLAGS | FD_SYNC | FD_DATASYNC;
const FILE_WRITE_RIGHTS: i64 = FD_WRITE
    | FD_SEEK
    | FD_TELL
    | FD_FILESTAT_GET
    | FD_FILESTAT_SET_SIZE
    | FD_FDSTAT_SET_FLAGS
    | FD_SYNC
    | FD_DATASYNC
    | FD_ALLOCATE;

/// One ambient WASI preopen: its guest name and the rights it may hand
/// to children. The fd itself is runtime-owned; grants open below it.
struct Preopen {
    name: PathBuf,
    fd: i32,
    inheriting: i64,
}

struct WasiIoHost {
    grants: Vec<PathBuf>,
    preopens: Vec<Preopen>,
}

/// WASI writes u64 fields into filestat/fdstat; the ABI requires the
/// out-pointer to be 8-byte aligned, so a bare `[u8; N]` is not enough.
#[repr(C, align(8))]
struct Aligned([u8; 64]);

impl Aligned {
    fn zeroed() -> Self {
        Aligned([0u8; 64])
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

fn normalize(path: &str) -> Result<PathBuf, EvalError> {
    let candidate = Path::new(path);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| EvalError::custom(format!("cannot get cwd: {error}")))?
            .join(candidate)
    };
    // Lexical normalization: wasi-libc's canonicalize needs capabilities
    // a plain preopen does not always grant. The descriptor walk that
    // follows decides authority, so this only routes a request to a
    // preopen and a grant; it never opens anything.
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

fn read_preopens() -> Vec<Preopen> {
    let mut out = Vec::new();
    for fd in 3..=1024 {
        let mut prestat = Aligned::zeroed();
        if unsafe { fd_prestat_get(fd, prestat.as_mut_ptr()) } != ERRNO_SUCCESS {
            break;
        }
        // Only dir preopens exist in preview1 (tag 0); anything else is
        // not a filesystem root this host can walk.
        if prestat.0[0] != 0 {
            continue;
        }
        let len = u32::from_le_bytes(prestat.0[4..8].try_into().expect("4 bytes")) as usize;
        if len == 0 || len > 4096 {
            continue;
        }
        let mut name = vec![0u8; len];
        if unsafe { fd_prestat_dir_name(fd, name.as_mut_ptr(), len as i32) } != ERRNO_SUCCESS {
            continue;
        }
        let Ok(name) = String::from_utf8(name) else {
            continue;
        };
        let Ok(name) = normalize(&name) else {
            continue;
        };
        let mut fdstat = Aligned::zeroed();
        if unsafe { fd_fdstat_get(fd, fdstat.as_mut_ptr()) } != ERRNO_SUCCESS {
            continue;
        }
        let inheriting = i64::from_le_bytes(fdstat.0[16..24].try_into().expect("8 bytes"));
        out.push(Preopen {
            name,
            fd,
            inheriting,
        });
    }
    out
}

fn open_error(path: &str, errno: i32) -> EvalError {
    match errno {
        ERRNO_EXIST => EvalError::custom(format!("already-exists: open: {path}")),
        ERRNO_NOENT => EvalError::custom(format!("artifact-unavailable: open: {path}")),
        ERRNO_LOOP | ERRNO_NOTDIR | ERRNO_ACCES | ERRNO_PERM | ERRNO_ISDIR | ERRNO_NOTCAPABLE => {
            EvalError::custom(format!(
                "capability-denied: open {path}: wasi errno {errno}"
            ))
        }
        _ => EvalError::custom(format!("backend-failed: open {path}: wasi errno {errno}")),
    }
}

/// The FS-face error classes, mapped from a preview1 errno. The
/// vocabulary matches the native host (`contribs/native/host/src/
/// storage_fs.rs`): `artifact-unavailable` for a missing path,
/// `already-exists` for a collision, `capability-denied` for a
/// boundary or a symlink, `invalid-input` for a shape refusal and
/// `backend-failed` for everything else.
fn fs_error(op: &str, path: &str, errno: i32) -> EvalError {
    match errno {
        ERRNO_NOENT => EvalError::custom(format!("artifact-unavailable: {op}: {path}")),
        ERRNO_EXIST => EvalError::custom(format!("already-exists: {op}: {path}")),
        ERRNO_NOTEMPTY => EvalError::custom(format!("invalid-input: {path} is not empty")),
        ERRNO_ISDIR => EvalError::custom(format!("invalid-input: {path} is a directory")),
        ERRNO_NOTDIR => EvalError::custom(format!("invalid-input: {path} is not a directory")),
        ERRNO_ACCES | ERRNO_PERM | ERRNO_NOTCAPABLE | ERRNO_LOOP => EvalError::custom(format!(
            "capability-denied: {op} {path}: wasi errno {errno}"
        )),
        _ => EvalError::custom(format!("backend-failed: {op} {path}: wasi errno {errno}")),
    }
}

/// One `path_filestat_get` on a nofollow lookup, returning the whole
/// record the FS face needs: the entry kind, the size and the mtime.
struct StatRecord {
    kind: u8,
    size: u64,
    modified_ms: Option<i64>,
}

fn stat_at(dirfd: i32, name: &str, path: &str) -> Result<Option<StatRecord>, EvalError> {
    let mut stat = Aligned::zeroed();
    let errno = unsafe {
        path_filestat_get(
            dirfd,
            LOOKUP_NOFOLLOW,
            name.as_ptr(),
            name.len() as i32,
            stat.as_mut_ptr(),
        )
    };
    match errno {
        ERRNO_SUCCESS => {}
        ERRNO_NOENT => return Ok(None),
        _ => return Err(fs_error("stat", path, errno)),
    }
    let kind = stat.0[FILETYPE_INDEX];
    let size = u64::from_le_bytes(
        stat.0[FILESTAT_SIZE_INDEX..FILESTAT_SIZE_INDEX + 8]
            .try_into()
            .expect("8 bytes"),
    );
    // preview1 timestamps are nanoseconds since the epoch; the FS face
    // reports milliseconds.
    let mtime_ns = u64::from_le_bytes(
        stat.0[FILESTAT_MTIM_INDEX..FILESTAT_MTIM_INDEX + 8]
            .try_into()
            .expect("8 bytes"),
    );
    let modified_ms = i64::try_from(mtime_ns / 1_000_000).ok();
    Ok(Some(StatRecord {
        kind,
        size,
        modified_ms,
    }))
}

/// The same record via `fd_filestat_get` on an already-authorized
/// descriptor — the preopen root has no parent to look it up from.
fn stat_fd(file: &File) -> Result<StatRecord, EvalError> {
    let mut stat = Aligned::zeroed();
    let errno = unsafe { fd_filestat_get(file.as_raw_fd(), stat.as_mut_ptr()) };
    if errno != ERRNO_SUCCESS {
        return Err(EvalError::custom(format!(
            "backend-failed: stat descriptor: wasi errno {errno}"
        )));
    }
    let size = u64::from_le_bytes(
        stat.0[FILESTAT_SIZE_INDEX..FILESTAT_SIZE_INDEX + 8]
            .try_into()
            .expect("8 bytes"),
    );
    let mtime_ns = u64::from_le_bytes(
        stat.0[FILESTAT_MTIM_INDEX..FILESTAT_MTIM_INDEX + 8]
            .try_into()
            .expect("8 bytes"),
    );
    Ok(StatRecord {
        kind: stat.0[FILETYPE_INDEX],
        size,
        modified_ms: i64::try_from(mtime_ns / 1_000_000).ok(),
    })
}

/// `path_create_directory` that reports the raw errno, so the caller
/// can tell an existing entry (EEXIST) from every other refusal.
fn create_directory_at(dirfd: i32, name: &str) -> Result<(), i32> {
    let errno = unsafe { path_create_directory(dirfd, name.as_ptr(), name.len() as i32) };
    if errno != ERRNO_SUCCESS {
        return Err(errno);
    }
    Ok(())
}

fn unlink_file_at(dirfd: i32, name: &str, path: &str) -> Result<(), EvalError> {
    let errno = unsafe { path_unlink_file(dirfd, name.as_ptr(), name.len() as i32) };
    if errno != ERRNO_SUCCESS {
        return Err(fs_error("remove", path, errno));
    }
    Ok(())
}

fn rename_at(
    from_fd: i32,
    from_name: &str,
    to_fd: i32,
    to_name: &str,
    path: &str,
) -> Result<(), EvalError> {
    let errno = unsafe {
        path_rename(
            from_fd,
            from_name.as_ptr(),
            from_name.len() as i32,
            to_fd,
            to_name.as_ptr(),
            to_name.len() as i32,
        )
    };
    if errno != ERRNO_SUCCESS {
        return Err(fs_error("rename", path, errno));
    }
    Ok(())
}

fn stream_closed(path: &str) -> EvalError {
    EvalError::custom(format!("stream-closed: {path}"))
}

fn io_error(op: &str, path: &str, error: std::io::Error) -> EvalError {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        EvalError::custom(format!("capability-denied: {op} {path}: {error}"))
    } else {
        EvalError::custom(format!("backend-failed: {op} {path}: {error}"))
    }
}

fn raw_open_at(
    dirfd: i32,
    name: &str,
    label: &str,
    oflags: i32,
    follow: bool,
    rights_base: i64,
    rights_inheriting: i64,
    fdflags: i32,
) -> Result<File, EvalError> {
    let mut fd = -1i32;
    let errno = unsafe {
        path_open(
            dirfd,
            if follow { 1 } else { LOOKUP_NOFOLLOW },
            name.as_ptr(),
            name.len() as i32,
            oflags,
            rights_base,
            rights_inheriting,
            fdflags,
            &mut fd,
        )
    };
    if errno != ERRNO_SUCCESS {
        return Err(open_error(label, errno));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// `path_open` that reports the raw errno, so a caller that CREATES a
/// missing component can tell "not there yet" from every other
/// refusal (a boundary, a wrong shape) without parsing a message.
fn raw_open_at_errno(
    dirfd: i32,
    name: &str,
    oflags: i32,
    rights_base: i64,
    rights_inheriting: i64,
) -> Result<File, i32> {
    let mut fd = -1i32;
    let errno = unsafe {
        path_open(
            dirfd,
            LOOKUP_NOFOLLOW,
            name.as_ptr(),
            name.len() as i32,
            oflags,
            rights_base,
            rights_inheriting,
            0,
            &mut fd,
        )
    };
    if errno != ERRNO_SUCCESS {
        return Err(errno);
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn file_type(file: &File) -> Result<u8, EvalError> {
    let mut stat = Aligned::zeroed();
    let errno = unsafe { fd_filestat_get(file.as_raw_fd(), stat.as_mut_ptr()) };
    if errno != ERRNO_SUCCESS {
        return Err(EvalError::custom(format!(
            "backend-failed: stat opened stream: wasi errno {errno}"
        )));
    }
    Ok(stat.0[16])
}

fn lstat_at(dirfd: i32, name: &str) -> Result<Option<u8>, EvalError> {
    let mut stat = Aligned::zeroed();
    let errno = unsafe {
        path_filestat_get(
            dirfd,
            LOOKUP_NOFOLLOW,
            name.as_ptr(),
            name.len() as i32,
            stat.as_mut_ptr(),
        )
    };
    match errno {
        ERRNO_SUCCESS => Ok(Some(stat.0[16])),
        ERRNO_NOENT => Ok(None),
        _ => Err(open_error(name, errno)),
    }
}

/// Refuse a component that is a symbolic link before opening it. The
/// lookupflag already covers compliant runtimes atomically; this
/// pre-check is what keeps static symlink escapes closed where the
/// runtime ignores the flag (Node/uvwasi). It is not race-free there,
/// so such a runtime is a smoke surface, not the supported authority.
fn refuse_symlink(dirfd: i32, name: &str, op: &str, path: &str) -> Result<(), EvalError> {
    if let Some(FILETYPE_SYMBOLIC_LINK) = lstat_at(dirfd, name)? {
        return Err(EvalError::custom(format!(
            "capability-denied: {op} {path}: the path resolves through a symbolic link"
        )));
    }
    Ok(())
}

/// Open `components` as directories below `preopen`, one nofollow
/// path_open per component, and return the last directory plus the
/// inheriting rights it was opened with.
fn walk_dirs(
    preopen: &Preopen,
    components: &[String],
    path: &str,
) -> Result<(File, i64), EvalError> {
    let mut inherit = preopen.inheriting;
    let mut dir = raw_open_at(
        preopen.fd,
        ".",
        path,
        OFLAGS_DIRECTORY,
        false,
        DIR_RIGHTS & inherit,
        CHILD_RIGHTS & inherit,
        0,
    )?;
    inherit &= CHILD_RIGHTS;
    for component in components {
        refuse_symlink(dir.as_raw_fd(), component, "open", path)?;
        let next = raw_open_at(
            dir.as_raw_fd(),
            component,
            path,
            OFLAGS_DIRECTORY,
            false,
            DIR_RIGHTS & inherit,
            CHILD_RIGHTS & inherit,
            0,
        )?;
        if file_type(&next)? != FILETYPE_DIRECTORY {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is not a directory"
            )));
        }
        dir = next;
        inherit &= CHILD_RIGHTS;
    }
    Ok((dir, inherit))
}

impl WasiIoHost {
    fn check(&self, path: &str) -> Result<PathBuf, EvalError> {
        let resolved = normalize(path)?;
        if self.grants.iter().any(|root| resolved.starts_with(root)) {
            return Ok(resolved);
        }
        Err(EvalError::custom(format!(
            "file access denied: {path} is outside every granted root"
        )))
    }

    /// Route a granted guest path to the longest matching preopen and
    /// its components. The grant check is unchanged from the lexical
    /// host; the preopen match is what makes the descriptor walk
    /// start at ambient authority the runtime actually granted.
    fn route(&self, path: &str) -> Result<(&Preopen, Vec<String>), EvalError> {
        let resolved = self.check(path)?;
        let mut best: Option<&Preopen> = None;
        for preopen in &self.preopens {
            if resolved.starts_with(&preopen.name)
                && best
                    .map(|current| {
                        preopen.name.components().count() > current.name.components().count()
                    })
                    .unwrap_or(true)
            {
                best = Some(preopen);
            }
        }
        let Some(preopen) = best else {
            return Err(EvalError::custom(format!(
                "capability-denied: {path} is not reachable through any WASI preopen"
            )));
        };
        let relative = resolved.strip_prefix(&preopen.name).map_err(|_| {
            EvalError::custom(format!("capability-denied: {path} is outside the preopen"))
        })?;
        let mut components = Vec::new();
        for component in relative.components() {
            match component {
                Component::Normal(name) => match name.to_str() {
                    Some(name) => components.push(name.to_string()),
                    None => {
                        return Err(EvalError::custom(format!(
                            "capability-denied: {path} is not valid UTF-8"
                        )));
                    }
                },
                _ => {
                    return Err(EvalError::custom(format!(
                        "capability-denied: {path} carries a non-normal path component"
                    )));
                }
            }
        }
        Ok((preopen, components))
    }

    fn open_stream(&self, path: &str, mode: OpenMode) -> Result<WasiStream, EvalError> {
        let (preopen, components) = self.route(path)?;
        let Some((name, parents)) = components.split_last() else {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is a directory, not a file"
            )));
        };
        let (dir, inherit) = walk_dirs(preopen, parents, path)?;
        refuse_symlink(dir.as_raw_fd(), name, "open", path)?;
        let (oflags, fdflags, rights) = match mode {
            OpenMode::Read => (0, 0, FILE_READ_RIGHTS & inherit),
            OpenMode::Write => (OFLAGS_CREAT | OFLAGS_TRUNC, 0, FILE_WRITE_RIGHTS & inherit),
            OpenMode::Append => (OFLAGS_CREAT, FDFLAGS_APPEND, FILE_WRITE_RIGHTS & inherit),
            OpenMode::ReadWrite => (
                OFLAGS_CREAT,
                0,
                (FILE_READ_RIGHTS | FILE_WRITE_RIGHTS) & inherit,
            ),
            OpenMode::CreateNew => (OFLAGS_CREAT | OFLAGS_EXCL, 0, FILE_WRITE_RIGHTS & inherit),
        };
        let file = raw_open_at(
            dir.as_raw_fd(),
            name,
            path,
            oflags,
            false,
            rights,
            0,
            fdflags,
        )?;
        if file_type(&file)? != FILETYPE_REGULAR_FILE {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is not a regular file"
            )));
        }
        let writable = !matches!(mode, OpenMode::Read);
        Ok(WasiStream {
            file: Mutex::new(Some(file)),
            path: path.to_string(),
            writable,
        })
    }

    fn entry_type(&self, path: &str) -> Result<Option<u8>, EvalError> {
        let (preopen, components) = self.route(path)?;
        let Some((name, parents)) = components.split_last() else {
            return Ok(Some(FILETYPE_DIRECTORY));
        };
        let (dir, _) = walk_dirs(preopen, parents, path)?;
        lstat_at(dir.as_raw_fd(), name)
    }

    /// The parent directory of `path` plus the final component, routed
    /// and walked the same way every other operation walks: one
    /// nofollow `path_open` per component below the preopen.
    fn parent_of(&self, path: &str) -> Result<(File, i64, String), EvalError> {
        let (preopen, components) = self.route(path)?;
        let Some((name, parents)) = components.split_last() else {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is a directory, not a path entry"
            )));
        };
        let (dir, inherit) = walk_dirs(preopen, parents, path)?;
        Ok((dir, inherit, name.clone()))
    }

    /// Metadata for `path`, read through a nofollow `path_filestat_get`
    /// on the walked parent — never through a re-resolved path string.
    fn stat_entry(&self, path: &str) -> Result<EntryMeta, EvalError> {
        let (preopen, components) = self.route(path)?;
        let Some((name, parents)) = components.split_last() else {
            // The path IS the preopen root: report the directory itself.
            let (dir, _) = walk_dirs(preopen, &[], path)?;
            let stat = stat_fd(&dir)?;
            return Ok(EntryMeta {
                kind: EntryKind::Directory,
                size: stat.size,
                readonly: false,
                modified_ms: stat.modified_ms,
            });
        };
        let (dir, _) = walk_dirs(preopen, parents, path)?;
        refuse_symlink(dir.as_raw_fd(), name, "stat", path)?;
        let stat = stat_at(dir.as_raw_fd(), name, path)?
            .ok_or_else(|| EvalError::custom(format!("artifact-unavailable: stat: {path}")))?;
        Ok(EntryMeta {
            kind: match stat.kind {
                FILETYPE_DIRECTORY => EntryKind::Directory,
                FILETYPE_REGULAR_FILE => EntryKind::File,
                _ => EntryKind::Other,
            },
            size: stat.size,
            // Write permission is decided by the capability boundary at
            // every write call, not by a file mode bit: the host does
            // not pretend to serve readonly metadata.
            readonly: false,
            modified_ms: stat.modified_ms,
        })
    }

    /// Open `components` as directories below `preopen`, CREATING the
    /// components that do not exist yet. The walk is the same nofollow
    /// walk as [`walk_dirs`]: every component is refused when it is a
    /// symlink, and a created component is opened with the same
    /// nofollow `path_open` — creating a parent never widens the
    /// boundary and never resolves through a link.
    fn walk_dirs_creating(
        preopen: &Preopen,
        components: &[String],
        path: &str,
    ) -> Result<File, EvalError> {
        let mut inherit = preopen.inheriting;
        let mut dir = raw_open_at(
            preopen.fd,
            ".",
            path,
            OFLAGS_DIRECTORY,
            false,
            DIR_RIGHTS & inherit,
            CHILD_RIGHTS & inherit,
            0,
        )?;
        inherit &= CHILD_RIGHTS;
        for component in components {
            refuse_symlink(dir.as_raw_fd(), component, "mkdir", path)?;
            let next = match raw_open_at_errno(
                dir.as_raw_fd(),
                component,
                OFLAGS_DIRECTORY,
                DIR_RIGHTS & inherit,
                CHILD_RIGHTS & inherit,
            ) {
                Ok(next) => next,
                Err(ERRNO_NOENT) => {
                    // Only a MISSING component is created; every other
                    // refusal (a boundary, a wrong shape) stands.
                    create_directory_at(dir.as_raw_fd(), component)
                        .map_err(|errno| fs_error("mkdir", path, errno))?;
                    raw_open_at(
                        dir.as_raw_fd(),
                        component,
                        path,
                        OFLAGS_DIRECTORY,
                        false,
                        DIR_RIGHTS & inherit,
                        CHILD_RIGHTS & inherit,
                        0,
                    )?
                }
                Err(errno) => return Err(fs_error("mkdir", path, errno)),
            };
            if file_type(&next)? != FILETYPE_DIRECTORY {
                return Err(EvalError::custom(format!(
                    "invalid-input: {path} is not a directory"
                )));
            }
            dir = next;
            inherit &= CHILD_RIGHTS;
        }
        Ok(dir)
    }

    /// Whether `path` names a boundary root itself: a granted root or
    /// the preopen root. Such a path keeps its identity — a rename
    /// that would replace it, or move it, is refused before anything
    /// is touched.
    fn is_boundary_root(&self, path: &str) -> bool {
        let Ok(resolved) = normalize(path) else {
            return false;
        };
        self.grants.contains(&resolved)
            || self.preopens.iter().any(|preopen| resolved == preopen.name)
    }

    fn make_dir_entry(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        let (preopen, components) = self.route(path)?;
        let Some((name, parents)) = components.split_last() else {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is a directory, not a path entry"
            )));
        };
        let dir = if recursive {
            Self::walk_dirs_creating(preopen, parents, path)?
        } else {
            walk_dirs(preopen, parents, path)?.0
        };
        refuse_symlink(dir.as_raw_fd(), name, "mkdir", path)?;
        match create_directory_at(dir.as_raw_fd(), name) {
            Ok(()) => Ok(()),
            // The native host tolerates an existing DIRECTORY (`mkdirat`
            // EEXIST) and refuses an existing non-directory.
            Err(ERRNO_EXIST) => match stat_at(dir.as_raw_fd(), name, path)? {
                Some(stat) if stat.kind == FILETYPE_DIRECTORY => Ok(()),
                _ => Err(EvalError::custom(format!(
                    "invalid-input: {path} already exists and is not a directory"
                ))),
            },
            Err(errno) => Err(fs_error("mkdir", path, errno)),
        }
    }

    fn remove_entry(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        // A granted root or the preopen root keeps its identity: the
        // mount point is not a removable entry.
        if self.is_boundary_root(path) {
            return Err(EvalError::custom(format!(
                "capability-denied: remove {path}: a granted root keeps its identity"
            )));
        }
        let (preopen, components) = self.route(path)?;
        let Some((name, parents)) = components.split_last() else {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is a directory, not a path entry"
            )));
        };
        let (dir, _) = walk_dirs(preopen, parents, path)?;
        refuse_symlink(dir.as_raw_fd(), name, "remove", path)?;
        let stat = stat_at(dir.as_raw_fd(), name, path)?
            .ok_or_else(|| EvalError::custom(format!("artifact-unavailable: remove: {path}")))?;
        if stat.kind == FILETYPE_DIRECTORY {
            // A recursive tree removal is deliberately not served: it
            // would need a directory walk over every descendant, and
            // this host's boundary is one descriptor per component. An
            // empty directory still goes.
            let errno =
                unsafe { path_remove_directory(dir.as_raw_fd(), name.as_ptr(), name.len() as i32) };
            if errno == ERRNO_NOTEMPTY {
                return Err(EvalError::custom(format!(
                    "invalid-input: {path} is not empty{}",
                    if recursive {
                        "; the WASI host does not remove a tree"
                    } else {
                        ""
                    }
                )));
            }
            if errno != ERRNO_SUCCESS {
                return Err(fs_error("remove", path, errno));
            }
            return Ok(());
        }
        unlink_file_at(dir.as_raw_fd(), name, path)
    }

    fn rename_entry(&self, from: &str, to: &str) -> Result<(), EvalError> {
        // BOTH ends are routed and grant-checked BEFORE anything moves:
        // a rename is one substrate operation, so a refusal on either
        // end leaves the filesystem untouched.
        let (from_preopen, from_components) = self.route(from)?;
        let (to_preopen, to_components) = self.route(to)?;
        if self.is_boundary_root(from) || self.is_boundary_root(to) {
            return Err(EvalError::custom(format!(
                "capability-denied: rename {from} {to}: a granted root keeps its identity"
            )));
        }
        let Some((from_name, from_parents)) = from_components.split_last() else {
            return Err(EvalError::custom(format!(
                "invalid-input: {from} is a directory, not a path entry"
            )));
        };
        let Some((to_name, to_parents)) = to_components.split_last() else {
            return Err(EvalError::custom(format!(
                "invalid-input: {to} is a directory, not a path entry"
            )));
        };
        let (from_dir, _) = walk_dirs(from_preopen, from_parents, from)?;
        let (to_dir, _) = walk_dirs(to_preopen, to_parents, to)?;
        refuse_symlink(from_dir.as_raw_fd(), from_name, "rename", from)?;
        refuse_symlink(to_dir.as_raw_fd(), to_name, "rename", to)?;
        // The source must exist: a rename of nothing is a missing
        // artifact, not a silent success.
        if stat_at(from_dir.as_raw_fd(), from_name, from)?.is_none() {
            return Err(EvalError::custom(format!(
                "artifact-unavailable: rename source: {from}"
            )));
        }
        rename_at(
            from_dir.as_raw_fd(),
            from_name,
            to_dir.as_raw_fd(),
            to_name,
            from,
        )
    }
}

struct WasiStream {
    file: Mutex<Option<File>>,
    path: String,
    writable: bool,
}

impl WasiStream {
    fn opened(&self) -> Result<std::sync::MutexGuard<'_, Option<File>>, EvalError> {
        let guard = self.file.lock().map_err(|_| {
            EvalError::custom(format!("backend-failed: stream lock: {}", self.path))
        })?;
        if guard.is_none() {
            return Err(stream_closed(&self.path));
        }
        Ok(guard)
    }
}

impl HostStream for WasiStream {
    fn read(&self, max_bytes: usize) -> Result<Vec<u8>, EvalError> {
        let mut guard = self.opened()?;
        let file = guard.as_mut().expect("opened() guarantees Some");
        let mut chunk = vec![0u8; max_bytes];
        let mut filled = 0;
        while filled < max_bytes {
            match file.read(&mut chunk[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(io_error("read", &self.path, error)),
            }
        }
        chunk.truncate(filled);
        Ok(chunk)
    }

    fn write(&self, bytes: &[u8]) -> Result<u64, EvalError> {
        let mut guard = self.opened()?;
        let file = guard.as_mut().expect("opened() guarantees Some");
        if !self.writable {
            return Err(EvalError::custom(format!(
                "invalid-input: {} opened for reading is not writable",
                self.path
            )));
        }
        file.write_all(bytes)
            .map_err(|error| io_error("write", &self.path, error))?;
        Ok(bytes.len() as u64)
    }

    fn flush(&self) -> Result<(), EvalError> {
        let mut guard = self.opened()?;
        let file = guard.as_mut().expect("opened() guarantees Some");
        file.flush()
            .map_err(|error| io_error("flush", &self.path, error))
    }

    fn seek(&self, pos: StreamPos) -> Result<u64, EvalError> {
        let mut guard = self.opened()?;
        let file = guard.as_mut().expect("opened() guarantees Some");
        let target = match pos {
            StreamPos::Start(offset) => std::io::SeekFrom::Start(offset),
            StreamPos::Current(delta) => std::io::SeekFrom::Current(delta),
            StreamPos::End(delta) => std::io::SeekFrom::End(delta),
        };
        file.seek(target)
            .map_err(|error| io_error("seek", &self.path, error))
    }

    fn close(&self) -> Result<(), EvalError> {
        *self.file.lock().map_err(|_| {
            EvalError::custom(format!("backend-failed: stream lock: {}", self.path))
        })? = None;
        Ok(())
    }

    fn is_closed(&self) -> bool {
        matches!(self.file.lock(), Ok(guard) if guard.is_none())
    }
}

impl IoHost for WasiIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        use std::io::Write;
        print!("{msg}");
        std::io::stdout()
            .flush()
            .map_err(|error| EvalError::custom(format!("stdout flush: {error}")))
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        println!("{msg}");
        Ok(())
    }

    fn read_line(&self) -> Result<String, EvalError> {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|error| EvalError::custom(format!("stdin read: {error}")))?;
        Ok(line)
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|error| EvalError::custom(format!("cannot get cwd: {error}")))
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        String::from_utf8(self.read_file_bytes(path)?).map_err(|_| EvalError::encoding_error(path))
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        self.write_file_bytes(path, data.as_bytes())
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        Ok(self.entry_type(path)?.is_some())
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        Ok(self.check(path)?.to_string_lossy().into_owned())
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        Ok(matches!(self.entry_type(path)?, Some(FILETYPE_DIRECTORY)))
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        let stream = self.open_stream(path, OpenMode::Read)?;
        let mut bytes = Vec::new();
        loop {
            let chunk = stream.read(64 * 1024)?;
            if chunk.is_empty() {
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        stream.close()?;
        Ok(bytes)
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        let stream = self.open_stream(path, OpenMode::Write)?;
        stream.write(data)?;
        stream.flush()?;
        stream.close()?;
        Ok(())
    }

    fn open_file(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        Ok(Arc::new(self.open_stream(path, mode)?))
    }

    fn stat_path(&self, path: &str) -> Result<EntryMeta, EvalError> {
        self.stat_entry(path)
    }

    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        self.make_dir_entry(path, recursive)
    }

    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        self.remove_entry(path, recursive)
    }

    fn rename_path(&self, from: &str, to: &str) -> Result<(), EvalError> {
        self.rename_entry(from, to)
    }

    /// The atomic commit point: a temporary file in the TARGET's own
    /// directory, then one rename. The temporary name is exclusive, so
    /// a collision refuses instead of overwriting somebody else's
    /// bytes; the rename is the single commit — before it the original
    /// file is untouched, after it the new bytes are whole.
    fn write_file_bytes_atomic(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        if self.is_boundary_root(path) {
            return Err(EvalError::custom(format!(
                "invalid-input: cannot replace capability root {path}"
            )));
        }
        let (dir, inherit, name) = self.parent_of(path)?;
        let temp = format!("{name}.zio-atomic");
        let mut attempt = 0;
        let mut created = None;
        while attempt < 64 {
            let candidate = if attempt == 0 {
                temp.clone()
            } else {
                format!("{temp}-{attempt}")
            };
            match raw_open_at_errno(
                dir.as_raw_fd(),
                &candidate,
                OFLAGS_CREAT | OFLAGS_EXCL,
                FILE_WRITE_RIGHTS & inherit,
                0,
            ) {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(ERRNO_EXIST) => {
                    attempt += 1;
                    continue;
                }
                Err(errno) => return Err(fs_error("open", path, errno)),
            }
        }
        let Some((temp_name, file)) = created else {
            return Err(EvalError::custom(format!(
                "already-exists: open: {path} (no free temporary name)"
            )));
        };
        let result = (|| {
            let mut file = file;
            file.write_all(data)
                .map_err(|error| io_error("write", &temp_name, error))?;
            file.sync_all()
                .map_err(|error| io_error("fsync", &temp_name, error))?;
            drop(file);
            rename_at(
                dir.as_raw_fd(),
                &temp_name,
                dir.as_raw_fd(),
                &name,
                &temp_name,
            )
        })();
        if result.is_err() {
            // The temporary file is this call's own: removing it
            // leaves the original bytes untouched.
            let _ = unlink_file_at(dir.as_raw_fd(), &temp_name, &temp_name);
        }
        result
    }
}

fn main() {
    let slot = payload_slot();
    verify_payload_region(slot);
    let payload = payload_text(slot);
    if payload.is_empty() {
        eprintln!(
            "zio-wasi: this build carries no payload (build it with `zio build --target wasm-wasi`)"
        );
        std::process::exit(2);
    }
    if fnv1a(payload.as_bytes()) != slot.checksum {
        eprintln!("zio-wasi: the injected payload was corrupted before it was read");
        std::process::exit(2);
    }
    let mut grants = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--grant" => match args.next() {
                Some(dir) => match normalize(&dir) {
                    Ok(root) => grants.push(root),
                    Err(error) => {
                        eprintln!("cannot grant {dir}: {error}");
                        std::process::exit(1);
                    }
                },
                None => {
                    eprintln!("--grant needs a directory");
                    std::process::exit(2);
                }
            },
            other => {
                eprintln!("unknown argument {other:?}; usage: zio-wasi [--grant DIR]...");
                std::process::exit(2);
            }
        }
    }
    let host: Arc<dyn IoHost> = Arc::new(WasiIoHost {
        grants,
        preopens: read_preopens(),
    });
    let result = run_payload_with(host, payload, true);
    if fnv1a(payload.as_bytes()) != slot.checksum {
        eprintln!("zio-wasi: the injected payload was overwritten while the app ran");
        std::process::exit(2);
    }
    match result {
        Ok(value) => {
            if !value.is_empty() && value != "nil" {
                println!("{value}");
            }
        }
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
    }
}
