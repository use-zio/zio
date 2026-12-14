//! Managed foreign block compilation — the `:js` backend of ADR-090's
//! fixed lexical foreign blocks.
//!
//! A foreign block is a parameterised snippet of JavaScript. The compiler
//! wraps the *validated* parameter signature and the raw source body in a
//! fixed module wrapper — `export default (function (p1, p2) { body })` —
//! and nothing else is ever spliced into the source: arguments cross at
//! call time through the same value bridge as every other boundary
//! crossing, so a string argument is data, never code.
//!
//! The wrapper also fixes the coordinate system errors map back through:
//! the body's first line lands on module line 2 and every column is left
//! unchanged, so a QuickJS-reported `module:line:column` becomes the body
//! position `line - 1`, same column. QuickJS's own precision varies by
//! error kind — explicit `throw`s and statement-level failures point at
//! the exact site, while some implicit errors (a method call on `null`
//! inside a `return`, for instance) fall back to the enclosing function's
//! start, which can be the wrapper header itself; those carry no body
//! position (`None`) rather than a fabricated one.
//!
//! Compilation is content-addressed per engine: the same parameter
//! signature and body compile exactly once, and every later request
//! reuses the compiled module.
//!
//! Persistence: an artifact is a self-describing container (magic,
//! format version, QuickJS bytecode version, signature, body, bytecode)
//! and is only ever loaded through a digest a *host* vouches for out of
//! band. A digest recomputed from the bytes in hand proves nothing, so
//! [`TrustedBlockArtifact`] exists to keep the two channels apart — and
//! no `js/*` binding exposes artifact loading to Zio code.

use rquickjs::{Module, WriteOptions};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use rquickjs::Value as JsValue;

use super::{Engine, Handle, JsArg, JsOutcome};
// The crate already carries the zio-core dependency for its bindings;
// the digest is the one primitive taken from it, spelled the same way
// the host's lock spells its digests.
use zio_core::archive::sha256_hex;

/// The bytecode format byte the vendored QuickJS (rquickjs 0.11 bindgen
/// build) writes and demands. `JS_ReadObject` refuses other versions on
/// its own; this check only turns that into a typed refusal earlier.
const BC_VERSION: u8 = 21;

const MAGIC: &[u8; 7] = b"ZJSBLK1";
const FORMAT_VERSION: u8 = 1;

static NEXT_BLOCK: AtomicU64 = AtomicU64::new(1);

/// Where an error happened, in the coordinates of the original block
/// body: 1-based `line`, a best-effort `column` (QuickJS reports exact
/// columns for explicit throws and imprecise ones elsewhere), and the
/// exact byte offset of the error's line start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockPosition {
    pub line: usize,
    pub column: usize,
    pub offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockFailureKind {
    /// The body did not compile (signature or syntax).
    Compile,
    /// The compiled block raised at call time.
    Runtime,
}

impl BlockFailureKind {
    pub fn name(self) -> &'static str {
        match self {
            BlockFailureKind::Compile => "compile",
            BlockFailureKind::Runtime => "runtime",
        }
    }
}

/// Why a block failed, with the body-relative position when QuickJS
/// reported one inside the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockFailure {
    pub kind: BlockFailureKind,
    pub message: String,
    pub position: Option<BlockPosition>,
}

impl BlockFailure {
    pub fn compile(message: impl Into<String>) -> Self {
        BlockFailure {
            kind: BlockFailureKind::Compile,
            message: message.into(),
            position: None,
        }
    }
}

impl fmt::Display for BlockFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} error: {}", self.kind.name(), self.message)?;
        if let Some(position) = self.position {
            write!(
                f,
                " (body line {}, column {}, byte offset {})",
                position.line, position.column, position.offset
            )?;
        }
        Ok(())
    }
}

/// A compiled foreign block: the exported wrapper function plus the
/// metadata needed to map its errors back onto the original body.
#[derive(Debug, Clone)]
pub struct CompiledBlock {
    handle: Handle,
    params: Vec<String>,
    body: String,
    module_name: String,
    bytecode: Vec<u8>,
}

impl CompiledBlock {
    pub fn handle(&self) -> Handle {
        self.handle
    }
    pub fn params(&self) -> &[String] {
        &self.params
    }
    pub fn body(&self) -> &str {
        &self.body
    }
    pub fn module_name(&self) -> &str {
        &self.module_name
    }
}

impl Engine {
    /// Compile a block body once and hand back a reusable block. The
    /// same validated signature and body return the identical compiled
    /// module on every later call.
    pub fn compile_block(
        &self,
        params: &[String],
        body: &str,
    ) -> Result<CompiledBlock, BlockFailure> {
        validate_params(params)?;
        let key = (params.to_vec(), body.to_string());
        if let Some(hit) = self.blocks.lock().expect("block cache").get(&key) {
            return Ok(hit.clone());
        }
        let module_name = format!(
            "zio:js-block/{}-{}",
            self.id,
            NEXT_BLOCK.fetch_add(1, Ordering::SeqCst)
        );
        let source = wrapper_source(params, body);
        let _serialized = self.context_lock.lock().map_err(poisoned_block)?;
        let context = &self.context;
        context.with(|ctx| -> Result<CompiledBlock, BlockFailure> {
            let ctx = &ctx;
            let declared =
                Module::declare(ctx.clone(), module_name.clone(), source).map_err(|error| {
                    self.block_failure(ctx, BlockFailureKind::Compile, error, &module_name, body)
                })?;
            // Serialize while the module is still only declared:
            // QuickJS refuses to write bytecode of an evaluated module.
            let bytecode = declared.write(WriteOptions::default()).map_err(|error| {
                BlockFailure::compile(format!("cannot serialize the compiled block: {error}"))
            })?;
            let (evaluated, _promise) = declared.eval().map_err(|error| {
                self.block_failure(ctx, BlockFailureKind::Compile, error, &module_name, body)
            })?;
            let exported: JsValue = evaluated.get("default").map_err(|error| {
                BlockFailure::compile(format!("block wrapper produced no default export: {error}"))
            })?;
            if exported.as_function().is_none() {
                return Err(BlockFailure::compile(
                    "block wrapper did not produce a function",
                ));
            }
            let handle = self.intern(ctx, exported);
            let block = CompiledBlock {
                handle,
                params: params.to_vec(),
                body: body.to_string(),
                module_name,
                bytecode,
            };
            self.blocks
                .lock()
                .expect("block cache")
                .insert(key, block.clone());
            Ok(block)
        })
    }

    /// Call a compiled block: arguments cross through the value bridge,
    /// and a JS failure comes back as a [`BlockFailure`] carrying the
    /// body-relative position QuickJS reported.
    pub fn call_block(
        &self,
        block: &CompiledBlock,
        args: &[JsArg],
    ) -> Result<JsOutcome, BlockFailure> {
        let _serialized = self.context_lock.lock().map_err(poisoned_block)?;
        let context = &self.context;
        context.with(|ctx| -> Result<JsOutcome, BlockFailure> {
            let ctx = &ctx;
            let target = self
                .resolve(ctx, block.handle)
                .map_err(|error| BlockFailure::compile(error.to_string()))?;
            let function = target
                .as_function()
                .cloned()
                .ok_or_else(|| BlockFailure::compile("block handle is not a JS function"))?;
            let mut call_args = rquickjs::function::Args::new(ctx.clone(), args.len());
            for arg in args {
                let value = arg.to_js_in(ctx, self).map_err(|error| {
                    BlockFailure::compile(format!("js argument refused: {error}"))
                })?;
                call_args.push_arg(value).map_err(|error| {
                    BlockFailure::compile(format!("js argument refused: {error}"))
                })?;
            }
            let returned: JsValue = function.call_arg(call_args).map_err(|error| {
                self.block_failure(
                    ctx,
                    BlockFailureKind::Runtime,
                    error,
                    &block.module_name,
                    &block.body,
                )
            })?;
            self.take_callback_error()
                .map_err(|error| BlockFailure::compile(error.to_string()))?;
            self.outcome(ctx, returned)
                .map_err(|error| BlockFailure::compile(error.to_string()))
        })
    }

    /// Load a block artifact whose digest the host vouches for out of
    /// band. Every structural and digest check runs *before* any
    /// bytecode is handed to QuickJS, and the loaded block joins the
    /// same content-addressed cache compiled blocks live in.
    pub fn load_block_artifact(
        &self,
        trusted: &TrustedBlockArtifact,
    ) -> Result<CompiledBlock, BlockFailure> {
        let (params, body, bytecode) = decode_artifact(trusted.artifact())?;
        let actual = sha256_hex(trusted.artifact());
        if actual != trusted.expected_sha256() {
            return Err(BlockFailure::compile(format!(
                "block artifact digest {actual} does not match the digest the host vouches for ({})",
                trusted.expected_sha256()
            )));
        }
        let key = (params.clone(), body.clone());
        if let Some(hit) = self.blocks.lock().expect("block cache").get(&key) {
            return Ok(hit.clone());
        }
        let _serialized = self.context_lock.lock().map_err(poisoned_block)?;
        let context = &self.context;
        context.with(|ctx| -> Result<CompiledBlock, BlockFailure> {
            let ctx = &ctx;
            let declared = unsafe { Module::load(ctx.clone(), &bytecode) }.map_err(|error| {
                BlockFailure::compile(format!("cannot load the block artifact: {error}"))
            })?;
            let module_name = declared.name::<String>().map_err(|error| {
                BlockFailure::compile(format!("block artifact module has no name: {error}"))
            })?;
            let (evaluated, _promise) = declared.eval().map_err(|error| {
                BlockFailure::compile(format!("cannot evaluate the loaded block: {error}"))
            })?;
            let exported: JsValue = evaluated.get("default").map_err(|error| {
                BlockFailure::compile(format!("block artifact has no default export: {error}"))
            })?;
            if exported.as_function().is_none() {
                return Err(BlockFailure::compile(
                    "block artifact did not produce a function",
                ));
            }
            let handle = self.intern(ctx, exported);
            let block = CompiledBlock {
                handle,
                params: params.clone(),
                body: body.clone(),
                module_name,
                bytecode,
            };
            self.blocks
                .lock()
                .expect("block cache")
                .insert(key, block.clone());
            Ok(block)
        })
    }

    /// Turn a rquickjs error into a block failure, taking the pending
    /// exception's message and stack and mapping the first stack frame
    /// of this block's module back into the body. A non-exception
    /// failure (interrupt, conversion refusal) falls back to the
    /// error's own text and carries no position.
    fn block_failure(
        &self,
        ctx: &rquickjs::Ctx<'_>,
        kind: BlockFailureKind,
        error: rquickjs::Error,
        module_name: &str,
        body: &str,
    ) -> BlockFailure {
        let caught = ctx.catch();
        let exception = rquickjs::Exception::from_value(caught).ok();
        let (message, stack) = match &exception {
            Some(exception) => (
                exception.message().unwrap_or_else(|| error.to_string()),
                exception.stack(),
            ),
            None => (error.to_string(), None),
        };
        let position = stack
            .as_deref()
            .and_then(|stack| body_position(module_name, body, stack));
        BlockFailure {
            kind,
            message,
            position,
        }
    }
}

/// The fixed wrapper: signature and body only. A trailing line comment
/// in the body must not swallow the closing brace, so the body is always
/// followed by a newline.
fn wrapper_source(params: &[String], body: &str) -> String {
    let mut out = String::with_capacity(body.len() + 64);
    out.push_str("export default (function (");
    out.push_str(&params.join(", "));
    out.push_str(") {\n");
    out.push_str(body);
    if !body.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("})\n");
    out
}

fn validate_params(params: &[String]) -> Result<(), BlockFailure> {
    for param in params {
        if !is_js_identifier(param) {
            return Err(BlockFailure::compile(format!(
                "'{param}' is not a valid JavaScript parameter name"
            )));
        }
        if RESERVED.contains(&param.as_str()) {
            return Err(BlockFailure::compile(format!(
                "'{param}' is a reserved word and cannot be a block parameter"
            )));
        }
    }
    for (index, param) in params.iter().enumerate() {
        if params[..index].contains(param) {
            return Err(BlockFailure::compile(format!(
                "duplicate block parameter '{param}'"
            )));
        }
    }
    Ok(())
}

fn is_js_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Reserved words cannot be parameter names: module code is strict, and
/// strict parameter lists reject them.
const RESERVED: &[&str] = &[
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

/// Map the first stack frame of `module_name` back into the body. The
/// wrapper puts the body's first line on module line 2, so the body line
/// is `line - 1` and the column carries over unchanged. Frames outside
/// the body (the wrapper header itself) yield `None` instead of a
/// fabricated position.
fn body_position(module_name: &str, body: &str, stack: &str) -> Option<BlockPosition> {
    let needle = format!("{module_name}:");
    for frame in stack.lines() {
        let Some(index) = frame.find(&needle) else {
            continue;
        };
        let coordinates = &frame[index + needle.len()..];
        let mut parts = coordinates.split(':');
        let line = parts.next()?.trim().parse::<usize>().ok()?;
        let column = parts
            .next()
            .and_then(|c| c.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if line < 2 {
            // The wrapper's own header: the error is attributed to the
            // generated function, not to any body line.
            return None;
        }
        let body_line = line - 1;
        let offset = line_start_offset(body, body_line)?;
        return Some(BlockPosition {
            line: body_line,
            column,
            offset,
        });
    }
    None
}

/// Byte offset of the start of `line` (1-based) in `body`.
fn line_start_offset(body: &str, line: usize) -> Option<usize> {
    if line == 0 {
        return None;
    }
    let mut offset = 0;
    for _ in 1..line {
        let end = body[offset..].find('\n')? + 1;
        offset += end;
    }
    if offset > body.len() {
        return None;
    }
    Some(offset)
}

fn poisoned_block<E>(_: E) -> BlockFailure {
    BlockFailure::compile("the JS engine is poisoned by a previous panic")
}

/// The artifact bytes of a compiled block: a self-describing container
/// holding the signature, the original body (so errors keep mapping in
/// the loaded block) and the wrapper bytecode.
pub fn encode_artifact(block: &CompiledBlock) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.push(FORMAT_VERSION);
    out.push(BC_VERSION);
    push_u32(&mut out, block.params.len() as u32);
    for param in &block.params {
        push_u32(&mut out, param.len() as u32);
        out.extend_from_slice(param.as_bytes());
    }
    push_u32(&mut out, block.body.len() as u32);
    out.extend_from_slice(block.body.as_bytes());
    push_u32(&mut out, block.bytecode.len() as u32);
    out.extend_from_slice(&block.bytecode);
    out
}

/// A block artifact plus the digest a *host* vouches for out of band.
///
/// The expected digest must come from the host's own verified lock — a
/// channel the untrusted artifact never writes to. A digest recomputed
/// from the bytes in hand proves nothing, which is exactly why this type
/// keeps the two channels apart: no `js/*` binding exposes artifact
/// loading, so Zio code cannot reach it with a self-chosen digest.
#[derive(Debug, Clone)]
pub struct TrustedBlockArtifact {
    artifact: Vec<u8>,
    expected_sha256: String,
}

impl TrustedBlockArtifact {
    pub fn new(artifact: Vec<u8>, expected_sha256: impl Into<String>) -> Self {
        TrustedBlockArtifact {
            artifact,
            expected_sha256: expected_sha256.into(),
        }
    }
    pub fn artifact(&self) -> &[u8] {
        &self.artifact
    }
    pub fn expected_sha256(&self) -> &str {
        &self.expected_sha256
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn malformed(why: impl fmt::Display) -> BlockFailure {
    BlockFailure::compile(format!("malformed block artifact: {why}"))
}

fn decode_artifact(bytes: &[u8]) -> Result<(Vec<String>, String, Vec<u8>), BlockFailure> {
    let mut reader = Reader { bytes, pos: 0 };
    if reader.take(MAGIC.len())? != &MAGIC[..] {
        return Err(malformed("bad magic"));
    }
    let format = reader.u8()?;
    if format != FORMAT_VERSION {
        return Err(malformed(format!(
            "format version {format} is not supported"
        )));
    }
    let declared_bc = reader.u8()?;
    if declared_bc != BC_VERSION {
        return Err(BlockFailure::compile(format!(
            "block artifact bytecode version {declared_bc} does not match this engine build ({BC_VERSION})"
        )));
    }
    let count = reader.u32()? as usize;
    let mut params = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        params.push(reader.string()?);
    }
    let body = reader.string()?;
    let bytecode_len = reader.u32()? as usize;
    let bytecode = reader.take(bytecode_len)?.to_vec();
    if reader.pos != bytes.len() {
        return Err(malformed("trailing bytes"));
    }
    Ok((params, body, bytecode))
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], BlockFailure> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| malformed("length overflow"))?;
        if end > self.bytes.len() {
            return Err(malformed("truncated"));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, BlockFailure> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, BlockFailure> {
        let raw = self.take(4)?;
        Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }
    fn string(&mut self) -> Result<String, BlockFailure> {
        let len = self.u32()? as usize;
        let raw = self.take(len)?;
        String::from_utf8(raw.to_vec()).map_err(|_| malformed("text is not UTF-8"))
    }
}
