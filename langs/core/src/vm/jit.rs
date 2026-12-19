//! Zero-dependency Tier-1 native x86_64 JIT compiler for pure `i64` hot functions,
//! OSR back-edge loops, and pure `i64 -> i64` vector map callbacks.
//!
//! Safety & semantic invariants:
//! - Gated behind `#[cfg(all(feature = "jit", target_arch = "x86_64", unix))]` so
//!   `--no-default-features`, WASM32, and ESP32-RISCV32 builds carry zero JIT code.
//! - W^X memory discipline: code pages are mapped `PROT_READ | PROT_WRITE` during
//!   emission and flipped to `PROT_READ | PROT_EXEC` via `mprotect` before execution.
//! - Exact numeric tower (ADR-028): every `add`/`sub`/`imul` checks the CPU overflow
//!   flag (`jo deopt`) and falls back cleanly to the bytecode VM for `BigInt` promotion.
//! - Dynamic redefinition safety: every `GlobalCall` resolved at JIT compile time is
//!   recorded in `SlotGuard` and re-verified against `env.generation()` before entry.
//! - ADR-088 / ADR-092 safety: only statically pure `i64`/`bool` bytecode (no `Perform`,
//!   no handlers, no closures, no allocations) is JIT-eligible; fuel ceilings,
//!   observation/teaching hooks, and scheduler preemption slices always stay in the VM.

#![cfg(all(feature = "jit", target_arch = "x86_64", unix))]

use std::collections::HashMap;
use std::sync::Arc;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::gc::Gc;
use crate::value::{Function, NativeKind, Value};
use crate::vm::engine::{BindingCell, LocalSlot};
use crate::vm::{Constant, Instruction, ModuleArtifact};

// ── POSIX mmap / mprotect / munmap (zero external crate deps) ────────────────

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const PROT_EXEC: i32 = 4;
const MAP_PRIVATE: i32 = 0x02;
const MAP_ANONYMOUS: i32 = 0x20;
const MAP_FAILED: *mut u8 = !0usize as *mut u8;

unsafe extern "C" {
    fn mmap(
        addr: *mut u8,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: isize,
    ) -> *mut u8;
    fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

/// Owned W^X executable code buffer.
pub(crate) struct ExecBuf {
    ptr: *mut u8,
    len: usize,
}

// Executable pages are immutable after `mprotect(PROT_READ | PROT_EXEC)`.
unsafe impl Send for ExecBuf {}
unsafe impl Sync for ExecBuf {}

impl ExecBuf {
    fn from_code(code: &[u8]) -> Option<Self> {
        if code.is_empty() {
            return None;
        }
        let page = 4096usize;
        let len = (code.len() + page - 1) & !(page - 1);
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr.is_null() || ptr == MAP_FAILED {
            return None;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr, code.len());
            if mprotect(ptr, len, PROT_READ | PROT_EXEC) != 0 {
                munmap(ptr, len);
                return None;
            }
        }
        Some(Self { ptr, len })
    }

    #[inline]
    fn as_fn_entry(&self) -> JitFnEntry {
        unsafe { std::mem::transmute::<*mut u8, JitFnEntry>(self.ptr) }
    }

    #[inline]
    fn as_loop_entry(&self) -> JitLoopEntry {
        unsafe { std::mem::transmute::<*mut u8, JitLoopEntry>(self.ptr) }
    }
}

impl Drop for ExecBuf {
    fn drop(&mut self) {
        unsafe {
            munmap(self.ptr, self.len);
        }
    }
}

/// Entry for a compiled function:
/// `(args_ptr, out_val, budget, max_depth) -> status (0=Int, 1=Bool, 2=Deopt)`.
type JitFnEntry = unsafe extern "C" fn(*const i64, *mut i64, u64, u64) -> u64;

/// Entry for an OSR back-edge loop:
/// `(locals_ptr, out_exit_pc, budget, out_fuel) -> status (0=Exited, 2=Deopt)`.
type JitLoopEntry = unsafe extern "C" fn(*mut i64, *mut u64, u64, *mut u64) -> u64;

// ── Slot Guards & Cached Entries ─────────────────────────────────────────────

#[derive(Clone, Debug)]
enum ExpectedSlot {
    Native(NativeKind),
    SelfFn(usize),
    /// Pure 1-arg or 2-arg leaf compiled function inlined into the JIT body.
    LeafFn {
        target_mod_ptr: usize,
        target_fn_index: usize,
        op_slot: u32,
        op_kind: NativeKind,
    },
}

#[derive(Clone, Debug)]
struct SlotGuard {
    slot_index: u32,
    expected: ExpectedSlot,
}

impl SlotGuard {
    #[inline]
    fn verify(
        &self,
        module: &Arc<ModuleArtifact>,
        env: &Gc<Env>,
        root_env: &Gc<Env>,
    ) -> bool {
        let Some(slot) = module.slots.get(self.slot_index as usize) else {
            return false;
        };
        match &self.expected {
            ExpectedSlot::Native(kind) => {
                slot.resolve_native_kind_with_root(env, root_env) == Some(*kind)
            }
            ExpectedSlot::SelfFn(expected_idx) => {
                slot.fast_same_module_fn(env, module) == Some(*expected_idx)
            }
            ExpectedSlot::LeafFn {
                target_mod_ptr,
                target_fn_index,
                op_slot,
                op_kind,
            } => {
                let matched = slot
                    .with_resolved_value_with_root(env, root_env, |v| match v {
                        Value::Function(f) => {
                            let c = f.compiled.as_ref()?;
                            if Arc::as_ptr(&c.module) as usize == *target_mod_ptr
                                && c.fn_index == *target_fn_index
                                && c.captures.is_empty()
                            {
                                let op_ok = c
                                    .module
                                    .slots
                                    .get(*op_slot as usize)
                                    .and_then(|s| s.resolve_native_kind_with_root(&f.env, root_env))
                                    == Some(*op_kind);
                                Some(op_ok)
                            } else {
                                Some(false)
                            }
                        }
                        _ => Some(false),
                    })
                    .flatten();
                matched == Some(true)
            }
        }
    }
}

pub(crate) struct CompiledJitFn {
    buf: ExecBuf,
    guards: Vec<SlotGuard>,
    arity: usize,
    returns_bool: bool,
}

pub(crate) struct CompiledJitLoop {
    buf: ExecBuf,
    guards: Vec<SlotGuard>,
    /// Bytecode local indices mapped to `0..local_map.len()` in the loop buffer.
    local_indices: Vec<usize>,
}

#[derive(Clone)]
pub(crate) enum JitFnCacheEntry {
    Rejected,
    Compiled(Arc<CompiledJitFn>),
}

const LOOP_HOT_THRESHOLD: u32 = 256;

#[derive(Clone)]
pub(crate) enum JitLoopCacheEntry {
    Warming(u32),
    Rejected,
    Compiled(Arc<CompiledJitLoop>),
}

#[derive(Clone, Default)]
pub(crate) struct ModuleJitCache {
    fns: Vec<Option<JitFnCacheEntry>>,
    loops: HashMap<(usize, usize), JitLoopCacheEntry>,
}

impl std::fmt::Debug for ModuleJitCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleJitCache")
            .field("fns", &self.fns.len())
            .field("loops", &self.loops.len())
            .finish()
    }
}

// ── Minimal x86_64 Assembler ─────────────────────────────────────────────────

struct Asm {
    code: Vec<u8>,
    /// `(patch_offset, target_label_id)` for 32-bit relative displacements.
    fixups: Vec<(usize, usize)>,
    labels: Vec<Option<usize>>,
}

impl Asm {
    fn new() -> Self {
        Self {
            code: Vec::with_capacity(256),
            fixups: Vec::new(),
            labels: Vec::new(),
        }
    }

    fn new_label(&mut self) -> usize {
        let id = self.labels.len();
        self.labels.push(None);
        id
    }

    fn bind(&mut self, label: usize) {
        self.labels[label] = Some(self.code.len());
    }

    fn emit(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }

    fn emit_u32(&mut self, v: u32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_i32(&mut self, v: i32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_i64(&mut self, v: i64) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_rel32(&mut self, label: usize) {
        let off = self.code.len();
        self.fixups.push((off, label));
        self.emit_i32(0);
    }

    fn finish(mut self) -> Option<ExecBuf> {
        for (off, label) in self.fixups {
            let target = self.labels.get(label).copied().flatten()?;
            let rel = (target as isize) - ((off + 4) as isize);
            let rel32 = i32::try_from(rel).ok()?;
            self.code[off..off + 4].copy_from_slice(&rel32.to_le_bytes());
        }
        ExecBuf::from_code(&self.code)
    }

    // Core instructions
    fn push_rbp(&mut self) { self.emit(&[0x55]); }
    fn mov_rbp_rsp(&mut self) { self.emit(&[0x48, 0x89, 0xE5]); }
    fn mov_rsp_rbp(&mut self) { self.emit(&[0x48, 0x89, 0xEC]); }
    fn pop_rbp(&mut self) { self.emit(&[0x5D]); }
    fn ret(&mut self) { self.emit(&[0xC3]); }

    fn push_rbx(&mut self) { self.emit(&[0x53]); }
    fn pop_rbx(&mut self) { self.emit(&[0x5B]); }
    fn push_r12(&mut self) { self.emit(&[0x41, 0x54]); }
    fn pop_r12(&mut self) { self.emit(&[0x41, 0x5C]); }
    fn push_r13(&mut self) { self.emit(&[0x41, 0x55]); }
    fn pop_r13(&mut self) { self.emit(&[0x41, 0x5D]); }
    fn push_r14(&mut self) { self.emit(&[0x41, 0x56]); }
    fn pop_r14(&mut self) { self.emit(&[0x41, 0x5E]); }
    fn push_r15(&mut self) { self.emit(&[0x41, 0x57]); }
    fn pop_r15(&mut self) { self.emit(&[0x41, 0x5F]); }

    fn push_rax(&mut self) { self.emit(&[0x50]); }
    fn pop_rax(&mut self) { self.emit(&[0x58]); }
    fn pop_rcx(&mut self) { self.emit(&[0x59]); }
    fn pop_rdx(&mut self) { self.emit(&[0x5A]); }
    fn pop_rsi(&mut self) { self.emit(&[0x5E]); }
    fn pop_rdi(&mut self) { self.emit(&[0x5F]); }

    fn add_rsp_imm8(&mut self, n: u8) { self.emit(&[0x48, 0x83, 0xC4, n]); }
    fn sub_rsp_imm32(&mut self, n: i32) { self.emit(&[0x48, 0x81, 0xEC]); self.emit_i32(n); }

    fn mov_rax_imm64(&mut self, v: i64) { self.emit(&[0x48, 0xB8]); self.emit_i64(v); }
    fn mov_rcx_imm64(&mut self, v: i64) { self.emit(&[0x48, 0xB9]); self.emit_i64(v); }
    fn mov_rax_top(&mut self) { self.emit(&[0x48, 0x8B, 0x04, 0x24]); }

    fn load_local(&mut self, slot: usize) {
        let disp = -(((slot + 1) * 8) as i32);
        self.emit(&[0x48, 0x8B, 0x85]);
        self.emit_i32(disp);
    }

    fn store_local_rax(&mut self, slot: usize) {
        let disp = -(((slot + 1) * 8) as i32);
        self.emit(&[0x48, 0x89, 0x85]);
        self.emit_i32(disp);
    }

    fn store_local_arg_reg(&mut self, slot: usize, arg_idx: usize) {
        let disp = -(((slot + 1) * 8) as i32);
        let modrm = match arg_idx {
            0 => 0xBD, // rdi
            1 => 0xB5, // rsi
            2 => 0x95, // rdx
            3 => 0x8D, // rcx
            _ => unreachable!(),
        };
        self.emit(&[0x48, 0x89, modrm]);
        self.emit_i32(disp);
    }

    fn load_rbx_off(&mut self, off: i32) {
        self.emit(&[0x48, 0x8B, 0x83]);
        self.emit_i32(off);
    }

    fn store_rbx_off_rax(&mut self, off: i32) {
        self.emit(&[0x48, 0x89, 0x83]);
        self.emit_i32(off);
    }

    fn add_rax_rcx(&mut self) { self.emit(&[0x48, 0x01, 0xC8]); }
    fn sub_rax_rcx(&mut self) { self.emit(&[0x48, 0x29, 0xC8]); }
    fn imul_rax_rcx(&mut self) { self.emit(&[0x48, 0x0F, 0xAF, 0xC1]); }
    fn add_rax_imm32(&mut self, v: i32) { self.emit(&[0x48, 0x05]); self.emit_i32(v); }
    fn cmp_rax_rcx(&mut self) { self.emit(&[0x48, 0x39, 0xC8]); }

    fn setcc_al(&mut self, cc: u8) { self.emit(&[0x0F, cc, 0xC0]); }
    fn movzx_rax_al(&mut self) { self.emit(&[0x48, 0x0F, 0xB6, 0xC0]); }
    fn test_rax_rax(&mut self) { self.emit(&[0x48, 0x85, 0xC0]); }

    fn xor_r15d(&mut self) { self.emit(&[0x45, 0x31, 0xFF]); }
    fn xor_r13d(&mut self) { self.emit(&[0x45, 0x31, 0xED]); }
    fn add_r13_imm32(&mut self, imm: i32) {
        if imm == 0 {
            return;
        }
        if (-128..=127).contains(&imm) {
            self.emit(&[0x49, 0x83, 0xC5, imm as i8 as u8]);
        } else {
            self.emit(&[0x49, 0x81, 0xC5]);
            self.code.extend_from_slice(&imm.to_le_bytes());
        }
    }
    fn set_r15_one(&mut self) { self.emit(&[0x41, 0xBF]); self.emit_u32(1); }
    fn test_r15(&mut self) { self.emit(&[0x4D, 0x85, 0xFF]); }

    fn dec_r12(&mut self) { self.emit(&[0x49, 0xFF, 0xCC]); }
    fn dec_r13(&mut self) { self.emit(&[0x49, 0xFF, 0xCD]); }
    fn inc_r13(&mut self) { self.emit(&[0x49, 0xFF, 0xC5]); }

    fn jmp(&mut self, label: usize) { self.emit(&[0xE9]); self.emit_rel32(label); }
    fn call(&mut self, label: usize) { self.emit(&[0xE8]); self.emit_rel32(label); }
    fn jcc(&mut self, cc: u8, label: usize) { self.emit(&[0x0F, cc]); self.emit_rel32(label); }
    fn jo(&mut self, label: usize) { self.jcc(0x80, label); }
    fn jz(&mut self, label: usize) { self.jcc(0x84, label); }
    fn jnz(&mut self, label: usize) { self.jcc(0x85, label); }
}

// ── Leaf Function Pattern Detection (for inlining e.g. `(defun a1 (x) (+ x 1))`) ──

#[derive(Clone, Debug)]
enum LeafOperand {
    Arg(usize),
    Const(i64),
}

#[derive(Clone, Debug)]
struct LeafSpec {
    argc: usize,
    op_kind: NativeKind,
    op1: LeafOperand,
    op2: LeafOperand,
}

fn match_leaf_fn(
    f: &Function,
    root_env: &Gc<Env>,
) -> Option<(LeafSpec, usize, usize, u32)> {
    let closure = f.compiled.as_ref()?;
    let target = closure.module.functions.get(closure.fn_index)?;
    let argc = target.params.len();
    if target.rest.is_some() || !target.state_locals.is_empty() || (argc != 1 && argc != 2) {
        return None;
    }
    let (op_slot, i1, i2) = match &target.code[..] {
        [Instruction::GlobalCall(s), a, b, Instruction::TailCall(2)]
        | [Instruction::GlobalCall(s), a, b, Instruction::TailCall(2), Instruction::Return]
        | [Instruction::GlobalCall(s), a, b, Instruction::Call(2), Instruction::Return] => (*s, a, b),
        _ => return None,
    };
    let op_kind = closure
        .module
        .slots
        .get(op_slot as usize)?
        .resolve_native_kind_with_root(&f.env, root_env)?;
    if !is_jit_binary_op(op_kind) {
        return None;
    }
    let parse_op = |instr: &Instruction| -> Option<LeafOperand> {
        match instr {
            Instruction::Local(i) if *i < argc => Some(LeafOperand::Arg(*i)),
            Instruction::Const(c) => match closure.module.constants.get(*c) {
                Some(Constant::Integer(n)) => Some(LeafOperand::Const(*n)),
                _ => None,
            },
            _ => None,
        }
    };
    let op1 = parse_op(i1)?;
    let op2 = parse_op(i2)?;
    Some((
        LeafSpec {
            argc,
            op_kind,
            op1,
            op2,
        },
        Arc::as_ptr(&closure.module) as usize,
        closure.fn_index,
        op_slot,
    ))
}

#[inline]
fn is_jit_binary_op(kind: NativeKind) -> bool {
    matches!(
        kind,
        NativeKind::Add
            | NativeKind::Sub
            | NativeKind::Mul
            | NativeKind::Lt
            | NativeKind::Le
            | NativeKind::Gt
            | NativeKind::Ge
            | NativeKind::NumEq
    )
}

#[inline]
fn is_cmp_op(kind: NativeKind) -> bool {
    matches!(
        kind,
        NativeKind::Lt | NativeKind::Le | NativeKind::Gt | NativeKind::Ge | NativeKind::NumEq
    )
}

fn cmp_setcc(kind: NativeKind) -> u8 {
    match kind {
        NativeKind::Lt => 0x9C,
        NativeKind::Le => 0x9E,
        NativeKind::Gt => 0x9F,
        NativeKind::Ge => 0x9D,
        NativeKind::NumEq => 0x94,
        _ => unreachable!(),
    }
}

/// Inverted `jcc` opcode for fusing `<cmp> ; JumpFalse(target)`.
fn cmp_inv_jcc(kind: NativeKind) -> u8 {
    match kind {
        NativeKind::Lt => 0x8D,    // jge
        NativeKind::Le => 0x8F,    // jg
        NativeKind::Gt => 0x8E,    // jle
        NativeKind::Ge => 0x8C,    // jl
        NativeKind::NumEq => 0x85, // jne
        _ => unreachable!(),
    }
}

// ── Static Type Verifier + Codegen ───────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
enum CalleeKind {
    Native(NativeKind),
    SelfFn,
    Leaf(usize), // index into `leaves`
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ValType {
    Int,
    Bool,
    Callee(CalleeKind),
}

struct CompileCtx<'a> {
    module: &'a Arc<ModuleArtifact>,
    env: &'a Gc<Env>,
    root_env: &'a Gc<Env>,
    engine: &'a dyn EvalEngine,
    fn_index: usize,
    guards: Vec<SlotGuard>,
    leaves: Vec<LeafSpec>,
}

impl<'a> CompileCtx<'a> {
    fn resolve_global_call(&mut self, slot_index: u32) -> Option<CalleeKind> {
        let slot = self.module.slots.get(slot_index as usize)?;
        if slot.fast_env_id.get() == 0 && slot.evidence.borrow().is_none() {
            let _ = slot.resolve_with_root(self.env, self.root_env, self.engine);
        }
        if let Some(kind) = slot.resolve_native_kind_with_root(self.env, self.root_env) {
            if is_jit_binary_op(kind) || kind == NativeKind::OnePlus {
                self.push_guard(slot_index, ExpectedSlot::Native(kind));
                return Some(CalleeKind::Native(kind));
            }
        }
        if slot.fast_same_module_fn(self.env, self.module) == Some(self.fn_index) {
            self.push_guard(slot_index, ExpectedSlot::SelfFn(self.fn_index));
            return Some(CalleeKind::SelfFn);
        }
        // Check pure i64 leaf compiled function (e.g. `(defun a1 (x) (+ x 1))`).
        let leaf = slot
            .with_resolved_value_with_root(self.env, self.root_env, |v| match v {
                Value::Function(f) => match_leaf_fn(f, self.root_env),
                _ => None,
            })
            .flatten();
        if let Some((spec, target_mod_ptr, target_fn_index, op_slot)) = leaf {
            let op_kind = spec.op_kind;
            let leaf_id = self.leaves.len();
            self.leaves.push(spec);
            self.push_guard(
                slot_index,
                ExpectedSlot::LeafFn {
                    target_mod_ptr,
                    target_fn_index,
                    op_slot,
                    op_kind,
                },
            );
            return Some(CalleeKind::Leaf(leaf_id));
        }
        None
    }

    fn push_guard(&mut self, slot_index: u32, expected: ExpectedSlot) {
        if !self.guards.iter().any(|g| g.slot_index == slot_index) {
            self.guards.push(SlotGuard {
                slot_index,
                expected,
            });
        }
    }
}

fn emit_binary_op(
    asm: &mut Asm,
    kind: NativeKind,
    deopt: usize,
    fused_jump_false: Option<usize>,
) {
    match kind {
        NativeKind::Add => {
            asm.add_rax_rcx();
            asm.jo(deopt);
            asm.push_rax();
        }
        NativeKind::Sub => {
            asm.sub_rax_rcx();
            asm.jo(deopt);
            asm.push_rax();
        }
        NativeKind::Mul => {
            asm.imul_rax_rcx();
            asm.jo(deopt);
            asm.push_rax();
        }
        k if is_cmp_op(k) => {
            asm.cmp_rax_rcx();
            if let Some(target) = fused_jump_false {
                asm.jcc(cmp_inv_jcc(k), target);
            } else {
                asm.setcc_al(cmp_setcc(k));
                asm.movzx_rax_al();
                asm.push_rax();
            }
        }
        _ => unreachable!(),
    }
}

fn emit_leaf_inline(
    asm: &mut Asm,
    spec: &LeafSpec,
    deopt: usize,
    fused_jump_false: Option<usize>,
) {
    // Pop args from hardware stack: arg0 in rdi (or rax), arg1 in rsi (or rcx).
    if spec.argc == 2 {
        asm.pop_rsi();
        asm.pop_rdi();
    } else {
        asm.pop_rdi();
    }
    // Load op1 into rax
    match spec.op1 {
        LeafOperand::Arg(0) => asm.emit(&[0x48, 0x89, 0xF8]), // mov rax, rdi
        LeafOperand::Arg(1) => asm.emit(&[0x48, 0x89, 0xF0]), // mov rax, rsi
        LeafOperand::Const(c) => asm.mov_rax_imm64(c),
        _ => unreachable!(),
    }
    // Load op2 into rcx
    match spec.op2 {
        LeafOperand::Arg(0) => asm.emit(&[0x48, 0x89, 0xF9]), // mov rcx, rdi
        LeafOperand::Arg(1) => asm.emit(&[0x48, 0x89, 0xF1]), // mov rcx, rsi
        LeafOperand::Const(c) => asm.mov_rcx_imm64(c),
        _ => unreachable!(),
    }
    emit_binary_op(asm, spec.op_kind, deopt, fused_jump_false);
}

// ── Whole-Function JIT Compiler ──────────────────────────────────────────────

fn compile_fn(
    module: &Arc<ModuleArtifact>,
    fn_index: usize,
    env: &Gc<Env>,
    root_env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Option<CompiledJitFn> {
    let record = module.functions.get(fn_index)?;
    let arity = record.params.len();
    if record.rest.is_some()
        || !record.state_locals.is_empty()
        || arity > 4
        || record.locals > 32
        || record.code.is_empty()
    {
        return None;
    }
    let code = &record.code;
    let n = code.len();
    let mut ctx = CompileCtx {
        module,
        env,
        root_env,
        engine,
        fn_index,
        guards: Vec::new(),
        leaves: Vec::new(),
    };

    // Pass 1: abstract type-stack verification across all reachable PCs.
    let mut entry_stacks: Vec<Option<Vec<ValType>>> = vec![None; n];
    let mut resolved_callees: Vec<Option<CalleeKind>> = vec![None; n];
    let mut returns_bool: Option<bool> = None;
    let mut worklist: Vec<usize> = vec![0];
    entry_stacks[0] = Some(Vec::new());

    let merge_edge = |target: usize,
                      st: &[ValType],
                      entry_stacks: &mut [Option<Vec<ValType>>],
                      worklist: &mut Vec<usize>|
     -> bool {
        if target >= entry_stacks.len() {
            return false;
        }
        match &entry_stacks[target] {
            None => {
                entry_stacks[target] = Some(st.to_vec());
                worklist.push(target);
                true
            }
            Some(existing) => existing.as_slice() == st,
        }
    };

    while let Some(pc) = worklist.pop() {
        let mut st = entry_stacks[pc].clone()?;
        let instr = &code[pc];
        match instr {
            Instruction::Const(idx) => {
                match module.constants.get(*idx)? {
                    Constant::Integer(_) => st.push(ValType::Int),
                    Constant::Boolean(_) => st.push(ValType::Bool),
                    _ => return None,
                }
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Local(i) => {
                if *i >= record.locals {
                    return None;
                }
                st.push(ValType::Int);
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Bind(i) => {
                if *i >= record.locals {
                    return None;
                }
                if st.pop()? != ValType::Int {
                    return None;
                }
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Store(i) | Instruction::SetLocal(i) => {
                if *i >= record.locals {
                    return None;
                }
                if st.last()? != &ValType::Int {
                    return None;
                }
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Pop => {
                let top = st.pop()?;
                if matches!(top, ValType::Callee(_)) {
                    return None;
                }
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Dup => {
                let top = st.last()?.clone();
                if matches!(top, ValType::Callee(_)) {
                    return None;
                }
                st.push(top);
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::MvSeal => {
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Jump(target) => {
                if !merge_edge(*target, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::JumpFalse(target) | Instruction::JumpTrue(target) => {
                if st.pop()? != ValType::Bool {
                    return None;
                }
                if !merge_edge(*target, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::GlobalCall(slot_idx) => {
                let callee = if let Some(c) = &resolved_callees[pc] {
                    c.clone()
                } else {
                    let c = ctx.resolve_global_call(*slot_idx)?;
                    resolved_callees[pc] = Some(c.clone());
                    c
                };
                st.push(ValType::Callee(callee));
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Call(argc) | Instruction::TailCall(argc) => {
                let is_tail = matches!(instr, Instruction::TailCall(_));
                let argc = *argc;
                for _ in 0..argc {
                    if st.pop()? != ValType::Int {
                        return None;
                    }
                }
                let ValType::Callee(callee) = st.pop()? else {
                    return None;
                };
                let res_ty = match callee {
                    CalleeKind::Native(kind) => {
                        if kind == NativeKind::OnePlus {
                            if argc != 1 {
                                return None;
                            }
                            ValType::Int
                        } else if is_jit_binary_op(kind) {
                            if argc != 2 {
                                return None;
                            }
                            if is_cmp_op(kind) {
                                ValType::Bool
                            } else {
                                ValType::Int
                            }
                        } else {
                            return None;
                        }
                    }
                    CalleeKind::Leaf(leaf_id) => {
                        let spec = &ctx.leaves[leaf_id];
                        if argc != spec.argc {
                            return None;
                        }
                        if is_cmp_op(spec.op_kind) {
                            ValType::Bool
                        } else {
                            ValType::Int
                        }
                    }
                    CalleeKind::SelfFn => {
                        if argc != arity {
                            return None;
                        }
                        if is_tail {
                            // Tail self-call returns whatever the function returns; no return-type constraint here.
                            if !st.is_empty() {
                                return None;
                            }
                            continue;
                        }
                        // Non-tail self-call (e.g. `fib`): require int-returning function.
                        if returns_bool == Some(true) {
                            return None;
                        }
                        returns_bool = Some(false);
                        ValType::Int
                    }
                };
                if is_tail {
                    let rb = res_ty == ValType::Bool;
                    if let Some(prev) = returns_bool {
                        if prev != rb {
                            return None;
                        }
                    } else {
                        returns_bool = Some(rb);
                    }
                } else {
                    st.push(res_ty);
                    if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                        return None;
                    }
                }
            }
            Instruction::Return => {
                let top = st.pop()?;
                let rb = match top {
                    ValType::Int => false,
                    ValType::Bool => true,
                    ValType::Callee(_) => return None,
                };
                if let Some(prev) = returns_bool {
                    if prev != rb {
                        return None;
                    }
                } else {
                    returns_bool = Some(rb);
                }
            }
            _ => return None,
        }
    }

    let returns_bool = returns_bool?;

    // Pass 2: emit x86_64 machine code.
    let mut asm = Asm::new();
    let internal_fn = asm.new_label();
    let internal_body = asm.new_label();
    let wrapper_deopt = asm.new_label();
    let fn_deopt = asm.new_label();
    let pc_labels: Vec<usize> = (0..n).map(|_| asm.new_label()).collect();

    // ── Wrapper Entry (System V ABI: rdi=args, rsi=out_val, rdx=budget, rcx=depth) ──
    // Saves 6 regs (rbp, rbx, r12..r15) = 48B + 8B return addr = 56B; sub 8B => 16B aligned.
    asm.push_rbp();
    asm.mov_rbp_rsp();
    asm.push_rbx();
    asm.push_r12();
    asm.push_r13();
    asm.push_r14();
    asm.push_r15();
    asm.sub_rsp_imm32(8);

    // rbx = args_ptr, r14 = out_val, r12 = budget, r13 = depth, r15 = 0 (deopt flag)
    asm.emit(&[0x48, 0x89, 0xFB]); // mov rbx, rdi
    asm.emit(&[0x49, 0x89, 0xF6]); // mov r14, rsi
    asm.emit(&[0x49, 0x89, 0xD4]); // mov r12, rdx
    asm.emit(&[0x49, 0x89, 0xCD]); // mov r13, rcx
    asm.xor_r15d();

    // Load 0..=4 i64 arguments from [rbx + i*8] into rdi, rsi, rdx, rcx.
    if arity >= 1 {
        asm.emit(&[0x48, 0x8B, 0x7B, 0]); // mov rdi, [rbx + 0]
    }
    if arity >= 2 {
        asm.emit(&[0x48, 0x8B, 0x73, 8]); // mov rsi, [rbx + 8]
    }
    if arity >= 3 {
        asm.emit(&[0x48, 0x8B, 0x53, 16]); // mov rdx, [rbx + 16]
    }
    if arity >= 4 {
        asm.emit(&[0x48, 0x8B, 0x4B, 24]); // mov rcx, [rbx + 24]
    }

    asm.call(internal_fn);
    asm.test_r15();
    asm.jnz(wrapper_deopt);
    asm.emit(&[0x49, 0x89, 0x06]); // mov [r14], rax
    asm.mov_rax_imm64(if returns_bool { 1 } else { 0 });
    asm.add_rsp_imm8(8);
    asm.pop_r15();
    asm.pop_r14();
    asm.pop_r13();
    asm.pop_r12();
    asm.pop_rbx();
    asm.pop_rbp();
    asm.ret();

    asm.bind(wrapper_deopt);
    asm.mov_rax_imm64(2); // DEOPT
    asm.add_rsp_imm8(8);
    asm.pop_r15();
    asm.pop_r14();
    asm.pop_r13();
    asm.pop_r12();
    asm.pop_rbx();
    asm.pop_rbp();
    asm.ret();

    // ── Internal Function Entry ──
    asm.bind(internal_fn);
    asm.push_rbp();
    asm.mov_rbp_rsp();
    let frame_bytes = (((record.locals.max(1) * 8) + 15) & !15) as i32;
    asm.sub_rsp_imm32(frame_bytes);
    for arg_i in 0..arity {
        asm.store_local_arg_reg(arg_i, arg_i);
    }
    asm.bind(internal_body);

    let mut pc = 0usize;
    while pc < n {
        asm.bind(pc_labels[pc]);
        if entry_stacks[pc].is_none() {
            pc += 1;
            continue;
        }
        let st = entry_stacks[pc].as_ref().unwrap();
        let instr = &code[pc];
        match instr {
            Instruction::Const(idx) => {
                let val = match &module.constants[*idx] {
                    Constant::Integer(v) => *v,
                    Constant::Boolean(b) => i64::from(*b),
                    _ => unreachable!(),
                };
                asm.mov_rax_imm64(val);
                asm.push_rax();
            }
            Instruction::Local(i) => {
                asm.load_local(*i);
                asm.push_rax();
            }
            Instruction::Bind(i) => {
                asm.pop_rax();
                asm.store_local_rax(*i);
            }
            Instruction::Store(i) | Instruction::SetLocal(i) => {
                asm.mov_rax_top();
                asm.store_local_rax(*i);
            }
            Instruction::Pop => {
                asm.add_rsp_imm8(8);
            }
            Instruction::Dup => {
                asm.mov_rax_top();
                asm.push_rax();
            }
            Instruction::MvSeal | Instruction::GlobalCall(_) => {
                // No-op in native codegen; GlobalCall was statically resolved.
            }
            Instruction::Jump(target) => {
                if *target <= pc {
                    asm.dec_r12();
                    asm.jz(fn_deopt);
                }
                asm.jmp(pc_labels[*target]);
            }
            Instruction::JumpFalse(target) => {
                asm.pop_rax();
                asm.test_rax_rax();
                asm.jz(pc_labels[*target]);
            }
            Instruction::JumpTrue(target) => {
                asm.pop_rax();
                asm.test_rax_rax();
                asm.jnz(pc_labels[*target]);
            }
            Instruction::Call(argc) | Instruction::TailCall(argc) => {
                let is_tail = matches!(instr, Instruction::TailCall(_));
                let argc = *argc;
                let callee_pos = st.len() - argc - 1;
                let ValType::Callee(callee) = &st[callee_pos] else {
                    unreachable!();
                };
                // Peephole: fuse `<cmp> ; JumpFalse(target)` when not tail.
                let fused_jf = if !is_tail {
                    match code.get(pc + 1) {
                        Some(Instruction::JumpFalse(target)) => Some(*target),
                        _ => None,
                    }
                } else {
                    None
                };

                match callee {
                    CalleeKind::Native(kind) => {
                        if *kind == NativeKind::OnePlus {
                            asm.pop_rax();
                            asm.add_rax_imm32(1);
                            asm.jo(fn_deopt);
                            if is_tail {
                                asm.mov_rsp_rbp();
                                asm.pop_rbp();
                                asm.ret();
                            } else {
                                asm.push_rax();
                            }
                        } else {
                            asm.pop_rcx();
                            asm.pop_rax();
                            if is_tail {
                                emit_binary_op(&mut asm, *kind, fn_deopt, None);
                                asm.pop_rax();
                                asm.mov_rsp_rbp();
                                asm.pop_rbp();
                                asm.ret();
                            } else if is_cmp_op(*kind) && fused_jf.is_some() {
                                let target = fused_jf.unwrap();
                                emit_binary_op(&mut asm, *kind, fn_deopt, Some(pc_labels[target]));
                                pc += 2;
                                continue;
                            } else {
                                emit_binary_op(&mut asm, *kind, fn_deopt, None);
                            }
                        }
                    }
                    CalleeKind::Leaf(leaf_id) => {
                        let spec = &ctx.leaves[*leaf_id];
                        if is_tail {
                            emit_leaf_inline(&mut asm, spec, fn_deopt, None);
                            asm.pop_rax();
                            asm.mov_rsp_rbp();
                            asm.pop_rbp();
                            asm.ret();
                        } else if is_cmp_op(spec.op_kind) && fused_jf.is_some() {
                            let target = fused_jf.unwrap();
                            emit_leaf_inline(&mut asm, spec, fn_deopt, Some(pc_labels[target]));
                            pc += 2;
                            continue;
                        } else {
                            emit_leaf_inline(&mut asm, spec, fn_deopt, None);
                        }
                    }
                    CalleeKind::SelfFn => {
                        if is_tail {
                            for arg_i in (0..arity).rev() {
                                asm.pop_rax();
                                asm.store_local_rax(arg_i);
                            }
                            asm.dec_r12();
                            asm.jz(fn_deopt);
                            asm.jmp(internal_body);
                        } else {
                            if arity >= 4 {
                                asm.pop_rcx();
                            }
                            if arity >= 3 {
                                asm.pop_rdx();
                            }
                            if arity >= 2 {
                                asm.pop_rsi();
                            }
                            if arity >= 1 {
                                asm.pop_rdi();
                            }
                            asm.dec_r12();
                            asm.jz(fn_deopt);
                            asm.dec_r13();
                            asm.jz(fn_deopt);
                            asm.call(internal_fn);
                            asm.inc_r13();
                            asm.test_r15();
                            asm.jnz(fn_deopt);
                            asm.push_rax();
                        }
                    }
                }
            }
            Instruction::Return => {
                asm.pop_rax();
                asm.mov_rsp_rbp();
                asm.pop_rbp();
                asm.ret();
            }
            _ => unreachable!(),
        }
        pc += 1;
    }

    asm.bind(fn_deopt);
    asm.set_r15_one();
    asm.mov_rsp_rbp();
    asm.pop_rbp();
    asm.ret();

    let buf = asm.finish()?;
    Some(CompiledJitFn {
        buf,
        guards: ctx.guards,
        arity,
        returns_bool,
    })
}

// ── OSR Back-Edge Loop JIT Compiler ──────────────────────────────────────────

fn compile_loop(
    module: &Arc<ModuleArtifact>,
    fn_index: usize,
    loop_start: usize,
    loop_end: usize,
    env: &Gc<Env>,
    root_env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Option<CompiledJitLoop> {
    let record = module.functions.get(fn_index)?;
    let code = &record.code;
    if loop_start >= loop_end || loop_end >= code.len() {
        return None;
    }
    let len = loop_end - loop_start + 1;
    let mut ctx = CompileCtx {
        module,
        env,
        root_env,
        engine,
        fn_index,
        guards: Vec::new(),
        leaves: Vec::new(),
    };

    // Collect referenced local indices inside `[loop_start..=loop_end]`.
    let mut local_indices: Vec<usize> = Vec::new();
    let mut register_local = |idx: usize| -> Option<usize> {
        if let Some(pos) = local_indices.iter().position(|&x| x == idx) {
            return Some(pos);
        }
        if local_indices.len() >= 16 {
            return None;
        }
        local_indices.push(idx);
        Some(local_indices.len() - 1)
    };

    // Pass 1: verify self-contained pure i64 region `[loop_start..=loop_end]`.
    let mut entry_stacks: Vec<Option<Vec<ValType>>> = vec![None; len];
    let mut resolved_callees: Vec<Option<CalleeKind>> = vec![None; len];
    let mut exit_targets: Vec<usize> = Vec::new();
    let mut worklist: Vec<usize> = vec![0];
    entry_stacks[0] = Some(Vec::new());

    let merge_rel = |abs_target: usize,
                     st: &[ValType],
                     entry_stacks: &mut [Option<Vec<ValType>>],
                     exit_targets: &mut Vec<usize>,
                     worklist: &mut Vec<usize>|
     -> bool {
        if abs_target < loop_start {
            return false; // jumps before loop header -> not self-contained
        }
        if abs_target > loop_end {
            // Loop exit: must leave operand stack empty so VM resumes cleanly at `abs_target`.
            if !st.is_empty() {
                return false;
            }
            if !exit_targets.contains(&abs_target) {
                exit_targets.push(abs_target);
            }
            return true;
        }
        let rel = abs_target - loop_start;
        match &entry_stacks[rel] {
            None => {
                entry_stacks[rel] = Some(st.to_vec());
                worklist.push(rel);
                true
            }
            Some(existing) => existing.as_slice() == st,
        }
    };

    while let Some(rel) = worklist.pop() {
        let abs_pc = loop_start + rel;
        let mut st = entry_stacks[rel].clone()?;
        let instr = &code[abs_pc];
        match instr {
            Instruction::Const(idx) => {
                match module.constants.get(*idx)? {
                    Constant::Integer(_) => st.push(ValType::Int),
                    Constant::Boolean(_) => st.push(ValType::Bool),
                    _ => return None,
                }
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::Local(i) => {
                register_local(*i)?;
                st.push(ValType::Int);
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::Bind(i) => {
                register_local(*i)?;
                if st.pop()? != ValType::Int {
                    return None;
                }
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::Store(i) | Instruction::SetLocal(i) => {
                register_local(*i)?;
                if st.last()? != &ValType::Int {
                    return None;
                }
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::Pop => {
                let top = st.pop()?;
                if matches!(top, ValType::Callee(_)) {
                    return None;
                }
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::Dup => {
                let top = st.last()?.clone();
                if matches!(top, ValType::Callee(_)) {
                    return None;
                }
                st.push(top);
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::MvSeal => {
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::Jump(target) => {
                if !merge_rel(*target, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::JumpFalse(target) | Instruction::JumpTrue(target) => {
                if st.pop()? != ValType::Bool {
                    return None;
                }
                if !merge_rel(*target, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::GlobalCall(slot_idx) => {
                let callee = if let Some(c) = &resolved_callees[rel] {
                    c.clone()
                } else {
                    let c = ctx.resolve_global_call(*slot_idx)?;
                    // OSR loop doesn't allow recursive SelfFn calls (whole-fn JIT handles those).
                    if matches!(callee_check(&c), false) {
                        return None;
                    }
                    resolved_callees[rel] = Some(c.clone());
                    c
                };
                st.push(ValType::Callee(callee));
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            Instruction::Call(argc) => {
                let argc = *argc;
                for _ in 0..argc {
                    if st.pop()? != ValType::Int {
                        return None;
                    }
                }
                let ValType::Callee(callee) = st.pop()? else {
                    return None;
                };
                let res_ty = match callee {
                    CalleeKind::Native(kind) => {
                        if kind == NativeKind::OnePlus {
                            if argc != 1 {
                                return None;
                            }
                            ValType::Int
                        } else if is_jit_binary_op(kind) {
                            if argc != 2 {
                                return None;
                            }
                            if is_cmp_op(kind) {
                                ValType::Bool
                            } else {
                                ValType::Int
                            }
                        } else {
                            return None;
                        }
                    }
                    CalleeKind::Leaf(leaf_id) => {
                        let spec = &ctx.leaves[leaf_id];
                        if argc != spec.argc {
                            return None;
                        }
                        if is_cmp_op(spec.op_kind) {
                            ValType::Bool
                        } else {
                            ValType::Int
                        }
                    }
                    CalleeKind::SelfFn => return None,
                };
                st.push(res_ty);
                if !merge_rel(abs_pc + 1, &st, &mut entry_stacks, &mut exit_targets, &mut worklist) {
                    return None;
                }
            }
            _ => return None,
        }
    }

    if exit_targets.is_empty() || local_indices.is_empty() {
        return None;
    }

    let map_local = |idx: usize| -> usize {
        local_indices.iter().position(|&x| x == idx).unwrap()
    };

    // Pass 2: emit OSR loop x86_64 machine code.
    // ABI: rdi = locals_ptr (*mut i64), rsi = out_exit_pc (*mut u64), rdx = budget
    let mut asm = Asm::new();
    let deopt_label = asm.new_label();
    let pc_labels: Vec<usize> = (0..len).map(|_| asm.new_label()).collect();
    let exit_labels: Vec<(usize, usize)> = exit_targets
        .iter()
        .map(|&abs| (abs, asm.new_label()))
        .collect();

    let target_label = |abs: usize| -> usize {
        if abs >= loop_start && abs <= loop_end {
            pc_labels[abs - loop_start]
        } else {
            exit_labels.iter().find(|(a, _)| *a == abs).unwrap().1
        }
    };

    // Prologue: save rbx, r12, r13, r14, r15 BEFORE setting rbp so locals at [rbp - 8*(k+1)]
    // never overlap saved callee registers!
    // Stack at entry: rsp % 16 == 8 (return addr). Pushing 6 regs (48B) => rsp % 16 == 8.
    asm.push_rbx();
    asm.push_r12();
    asm.push_r13();
    asm.push_r14();
    asm.push_r15();
    asm.push_rbp();
    asm.mov_rbp_rsp();
    let frame_bytes = (((local_indices.len() * 8) + 15) & !15) as i32;
    asm.sub_rsp_imm32(frame_bytes + 8); // keep 16B alignment

    asm.emit(&[0x48, 0x89, 0xFB]); // mov rbx, rdi (locals_ptr)
    asm.emit(&[0x49, 0x89, 0xF6]); // mov r14, rsi (out_exit_pc)
    asm.emit(&[0x49, 0x89, 0xD4]); // mov r12, rdx (budget)
    asm.emit(&[0x49, 0x89, 0xCF]); // mov r15, rcx (out_fuel)
    asm.xor_r13d();                // r13 = exact bytecode fuel spent

    // Load initial locals from [rbx + k*8] into stack frame [rbp - 8*(k+1)].
    for k in 0..local_indices.len() {
        asm.load_rbx_off((k * 8) as i32);
        asm.store_local_rax(k);
    }

    let mut is_jump_target = vec![false; len];
    is_jump_target[0] = true;
    for r in 0..len {
        match &code[loop_start + r] {
            Instruction::Jump(t) | Instruction::JumpFalse(t) | Instruction::JumpTrue(t) => {
                if *t >= loop_start && *t <= loop_end {
                    is_jump_target[*t - loop_start] = true;
                }
            }
            _ => {}
        }
    }

    let mut pending_fuel: i32 = 0;
    let mut rel = 0usize;
    while rel < len {
        if is_jump_target[rel] && pending_fuel > 0 {
            asm.add_r13_imm32(pending_fuel);
            pending_fuel = 0;
        }
        asm.bind(pc_labels[rel]);
        if rel == 0 {
            // Checkpoint iteration-start locals back into [rbx + k*8] and fuel into [r15]
            // so any mid-iteration overflow deopt leaves [rbx] & [r15] at the exact loop header!
            asm.emit(&[0x4D, 0x89, 0x2F]); // mov [r15], r13
            for k in 0..local_indices.len() {
                asm.load_local(k);
                asm.store_rbx_off_rax((k * 8) as i32);
            }
        }
        if entry_stacks[rel].is_none() {
            rel += 1;
            continue;
        }
        let abs_pc = loop_start + rel;
        let st = entry_stacks[rel].as_ref().unwrap();
        let instr = &code[abs_pc];
        match instr {
            Instruction::Const(idx) => {
                let val = match &module.constants[*idx] {
                    Constant::Integer(v) => *v,
                    Constant::Boolean(b) => i64::from(*b),
                    _ => unreachable!(),
                };
                asm.mov_rax_imm64(val);
                asm.push_rax();
            }
            Instruction::Local(i) => {
                asm.load_local(map_local(*i));
                asm.push_rax();
            }
            Instruction::Bind(i) => {
                asm.pop_rax();
                asm.store_local_rax(map_local(*i));
            }
            Instruction::Store(i) | Instruction::SetLocal(i) => {
                asm.mov_rax_top();
                asm.store_local_rax(map_local(*i));
            }
            Instruction::Pop => {
                asm.add_rsp_imm8(8);
            }
            Instruction::Dup => {
                asm.mov_rax_top();
                asm.push_rax();
            }
            Instruction::MvSeal | Instruction::GlobalCall(_) => {}
            Instruction::Jump(target) => {
                pending_fuel += 1;
                asm.add_r13_imm32(pending_fuel);
                pending_fuel = 0;
                if *target <= abs_pc {
                    asm.dec_r12();
                    asm.jz(deopt_label);
                }
                asm.jmp(target_label(*target));
            }
            Instruction::JumpFalse(target) => {
                pending_fuel += 1;
                asm.add_r13_imm32(pending_fuel);
                pending_fuel = 0;
                asm.pop_rax();
                asm.test_rax_rax();
                asm.jz(target_label(*target));
            }
            Instruction::JumpTrue(target) => {
                pending_fuel += 1;
                asm.add_r13_imm32(pending_fuel);
                pending_fuel = 0;
                asm.pop_rax();
                asm.test_rax_rax();
                asm.jnz(target_label(*target));
            }
            Instruction::Call(argc) => {
                let argc = *argc;
                let callee_pos = st.len() - argc - 1;
                let ValType::Callee(callee) = &st[callee_pos] else {
                    unreachable!();
                };
                let fused_jf = if rel + 1 < len {
                    match code.get(abs_pc + 1) {
                        Some(Instruction::JumpFalse(target)) => Some(*target),
                        _ => None,
                    }
                } else {
                    None
                };
                match callee {
                    CalleeKind::Native(kind) => {
                        if *kind == NativeKind::OnePlus {
                            asm.pop_rax();
                            asm.add_rax_imm32(1);
                            asm.jo(deopt_label);
                            asm.push_rax();
                        } else {
                            asm.pop_rcx();
                            asm.pop_rax();
                            if is_cmp_op(*kind) && fused_jf.is_some() {
                                let target = fused_jf.unwrap();
                                pending_fuel += 2;
                                asm.add_r13_imm32(pending_fuel);
                                pending_fuel = 0;
                                emit_binary_op(&mut asm, *kind, deopt_label, Some(target_label(target)));
                                rel += 2;
                                continue;
                            } else {
                                emit_binary_op(&mut asm, *kind, deopt_label, None);
                            }
                        }
                    }
                    CalleeKind::Leaf(leaf_id) => {
                        let spec = &ctx.leaves[*leaf_id];
                        if is_cmp_op(spec.op_kind) && fused_jf.is_some() {
                            let target = fused_jf.unwrap();
                            pending_fuel += 6;
                            asm.add_r13_imm32(pending_fuel);
                            pending_fuel = 0;
                            emit_leaf_inline(&mut asm, spec, deopt_label, Some(target_label(target)));
                            rel += 2;
                            continue;
                        } else {
                            pending_fuel += 4;
                            emit_leaf_inline(&mut asm, spec, deopt_label, None);
                        }
                    }
                    CalleeKind::SelfFn => unreachable!(),
                }
            }
            _ => unreachable!(),
        }
        pending_fuel += 1;
        rel += 1;
    }
    if pending_fuel > 0 {
        asm.add_r13_imm32(pending_fuel);
    }

    // Normal exit stubs: store final locals back into [rbx], write exit_pc into [r14], fuel into [r15], return 0.
    for (abs_exit, lbl) in exit_labels {
        asm.bind(lbl);
        for k in 0..local_indices.len() {
            asm.load_local(k);
            asm.store_rbx_off_rax((k * 8) as i32);
        }
        asm.emit(&[0x4D, 0x89, 0x2F]); // mov [r15], r13
        asm.mov_rax_imm64(abs_exit as i64);
        asm.emit(&[0x49, 0x89, 0x06]); // mov [r14], rax
        asm.mov_rax_imm64(0);
        asm.mov_rsp_rbp();
        asm.pop_rbp();
        asm.pop_r15();
        asm.pop_r14();
        asm.pop_r13();
        asm.pop_r12();
        asm.pop_rbx();
        asm.ret();
    }

    // Deopt stub: [rbx] and [r15] already hold the exact clean loop-header locals & fuel! Return 2.
    asm.bind(deopt_label);
    asm.mov_rax_imm64(2);
    asm.mov_rsp_rbp();
    asm.pop_rbp();
    asm.pop_r15();
    asm.pop_r14();
    asm.pop_r13();
    asm.pop_r12();
    asm.pop_rbx();
    asm.ret();

    let buf = asm.finish()?;
    Some(CompiledJitLoop {
        buf,
        guards: ctx.guards,
        local_indices,
    })
}

fn callee_check(c: &CalleeKind) -> bool {
    !matches!(c, CalleeKind::SelfFn)
}

// ── Runtime Entry Points ─────────────────────────────────────────────────────

const DEFAULT_JIT_BUDGET: u64 = 200_000_000;

#[inline]
pub(crate) fn jit_allowed(engine: &dyn EvalEngine) -> bool {
    let obs = engine.observation();
    !obs.is_active()
        && !obs.teaching_active()
        && obs.fuel_ceiling() == 0
        && !obs.is_cancelled()
        && !crate::vm::scheduler::is_preemption_active()
}

fn get_or_compile_fn(
    module: &Arc<ModuleArtifact>,
    fn_index: usize,
    env: &Gc<Env>,
    root_env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Option<Arc<CompiledJitFn>> {
    let mut cache = module.jit_cache.borrow_mut();
    if cache.fns.len() <= fn_index {
        cache.fns.resize_with(module.functions.len(), || None);
    }
    match &cache.fns[fn_index] {
        Some(JitFnCacheEntry::Compiled(compiled)) => return Some(Arc::clone(compiled)),
        Some(JitFnCacheEntry::Rejected) => return None,
        None => {}
    }
    drop(cache);
    let compiled = compile_fn(module, fn_index, env, root_env, engine);
    let mut cache = module.jit_cache.borrow_mut();
    match compiled {
        Some(c) => {
            let arc = Arc::new(c);
            cache.fns[fn_index] = Some(JitFnCacheEntry::Compiled(Arc::clone(&arc)));
            Some(arc)
        }
        None => {
            cache.fns[fn_index] = Some(JitFnCacheEntry::Rejected);
            None
        }
    }
}

/// Try to execute a compiled function via native x86_64 JIT on `i64` arguments.
/// Returns `Some(Value)` on success, or `None` to fall back transparently to the VM.
#[inline(never)]
pub(crate) fn try_run_fn(
    func: &Function,
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Option<Value> {
    if args.len() > 4 || !jit_allowed(engine) {
        return None;
    }
    let closure = func.compiled.as_ref()?;
    let mut raw_args = [0i64; 4];
    for (i, v) in args.iter().enumerate() {
        match v {
            Value::Integer(n) => raw_args[i] = *n,
            _ => return None,
        }
    }
    let root_env = engine.env();
    let compiled = get_or_compile_fn(&closure.module, closure.fn_index, &func.env, root_env, engine)?;
    if compiled.arity != args.len() {
        return None;
    }
    for g in &compiled.guards {
        if !g.verify(&closure.module, &func.env, root_env) {
            return None;
        }
    }
    let obs = engine.observation();
    let max_depth = obs.depth_remaining().min(100_000) as u64;
    if max_depth == 0 {
        return None;
    }
    let mut out_val = 0i64;
    let entry = compiled.buf.as_fn_entry();
    let status = unsafe { entry(raw_args.as_ptr(), &mut out_val, DEFAULT_JIT_BUDGET, max_depth) };
    match status {
        0 => Some(Value::Integer(out_val)),
        1 => Some(Value::Boolean(out_val != 0)),
        _ => None, // DEOPT -> transparent bytecode VM fallback
    }
}

/// Try to execute a hot back-edge loop `[loop_start..=loop_end]` via OSR native x86_64 JIT.
/// Returns `Some(exit_pc)` on normal loop exit, or `None` to keep running in the VM.
#[inline(never)]
pub(crate) fn try_run_loop(
    module: &Arc<ModuleArtifact>,
    fn_index: usize,
    loop_start: usize,
    loop_end: usize,
    locals: &mut [LocalSlot],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Option<usize> {
    if !jit_allowed(engine) {
        return None;
    }
    let root_env = engine.env();
    let compiled = {
        let mut cache = module.jit_cache.borrow_mut();
        match cache.loops.get_mut(&(fn_index, loop_start)) {
            Some(JitLoopCacheEntry::Compiled(c)) => Some(Arc::clone(c)),
            Some(JitLoopCacheEntry::Rejected) => return None,
            Some(JitLoopCacheEntry::Warming(count)) => {
                *count += 1;
                if *count < LOOP_HOT_THRESHOLD {
                    return None;
                }
                None
            }
            None => {
                cache
                    .loops
                    .insert((fn_index, loop_start), JitLoopCacheEntry::Warming(1));
                return None;
            }
        }
    };
    let compiled = match compiled {
        Some(c) => c,
        None => {
            let built = compile_loop(module, fn_index, loop_start, loop_end, env, root_env, engine);
            let mut cache = module.jit_cache.borrow_mut();
            match built {
                Some(c) => {
                    let arc = Arc::new(c);
                    cache
                        .loops
                        .insert((fn_index, loop_start), JitLoopCacheEntry::Compiled(Arc::clone(&arc)));
                    arc
                }
                None => {
                    cache
                        .loops
                        .insert((fn_index, loop_start), JitLoopCacheEntry::Rejected);
                    return None;
                }
            }
        }
    };
    for g in &compiled.guards {
        if !g.verify(module, env, root_env) {
            return None;
        }
    }
    let mut raw_locals = [0i64; 16];
    for (k, &loc_idx) in compiled.local_indices.iter().enumerate() {
        match locals.get(loc_idx) {
            Some(LocalSlot::Inline(BindingCell::Bound(Value::Integer(n)))) => {
                raw_locals[k] = *n;
            }
            _ => return None,
        }
    }
    let mut exit_pc = 0u64;
    let mut out_fuel = 0u64;
    let entry = compiled.buf.as_loop_entry();
    let status = unsafe {
        entry(
            raw_locals.as_mut_ptr(),
            &mut exit_pc,
            DEFAULT_JIT_BUDGET,
            &mut out_fuel,
        )
    };
    if out_fuel > 0 {
        let _ = engine.observation().spend_fuel_by(out_fuel);
    }
    // Write back locals on BOTH normal exit (final values) and deopt (exact loop-header checkpoint!).
    for (k, &loc_idx) in compiled.local_indices.iter().enumerate() {
        locals[loc_idx] = LocalSlot::Inline(BindingCell::Bound(Value::Integer(raw_locals[k])));
    }
    if status == 0 {
        Some(exit_pc as usize)
    } else {
        // Deopt: resume cleanly at `loop_start` in the bytecode VM with checkpointed locals.
        Some(loop_start)
    }
}

/// Pure-JIT vector map fast path for `mapv` / `core--map-1`:
/// executes a verified pure `i64 -> i64|bool` compiled callback across an `im::Vector`
/// with zero VM frame pushes and single-pass slot guard verification.
/// Falls back to `None` (normal Zio bytecode) if `f` is not pure JIT-eligible, any
/// element is non-`Integer`, or any element overflows `i64`.
#[inline(never)]
pub(crate) fn try_run_map_vec_i64(
    func: &Function,
    coll: &im::Vector<Value>,
    engine: &dyn EvalEngine,
) -> Option<im::Vector<Value>> {
    if !jit_allowed(engine) {
        return None;
    }
    let closure = func.compiled.as_ref()?;
    let root_env = engine.env();
    let compiled = get_or_compile_fn(&closure.module, closure.fn_index, &func.env, root_env, engine)?;
    if compiled.arity != 1 {
        return None;
    }
    for g in &compiled.guards {
        if !g.verify(&closure.module, &func.env, root_env) {
            return None;
        }
    }
    let entry = compiled.buf.as_fn_entry();
    let returns_bool = compiled.returns_bool;
    let mut out: im::Vector<Value> = im::Vector::new();
    let mut res = 0i64;
    for elem in coll.iter() {
        let Value::Integer(n) = elem else {
            return None;
        };
        let arg = *n;
        let status = unsafe { entry(&arg, &mut res, 1_000_000, 1024) };
        if status == 2 {
            return None;
        }
        out.push_back(if returns_bool {
            Value::Boolean(res != 0)
        } else {
            Value::Integer(res)
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use crate::value::Value;
    use crate::vm::loader::run_source;

    fn eval_zio(code: &str) -> Value {
        let ctx = crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty()).unwrap();
        run_source(&ctx, "jit-test", code).expect("eval failed")
    }

    fn eval_zio_err(code: &str) -> String {
        let ctx = crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty()).unwrap();
        run_source(&ctx, "jit-test", code)
            .expect_err("expected error")
            .to_string()
    }

    #[test]
    fn jit_osr_sum_loop_and_leaf_call_inline() {
        let v = eval_zio(
            "(defun a1 (x) (+ x 1))
             (let ((s1 (loop ((i 0) (acc 0))
                         (if (< i 10000) (recur (+ i 1) (+ acc i)) acc)))
                   (s2 (loop ((i 0) (acc 0))
                         (if (< i 10000) (recur (+ i 1) (+ acc (a1 i))) acc))))
               [s1 s2])",
        );
        assert_eq!(
            v,
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Integer(49_995_000),
                Value::Integer(50_005_000),
            ]))
        );
    }

    #[test]
    fn jit_recursive_fib_and_self_tail_call() {
        let v = eval_zio(
            "(defun fib (n)
               (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
             (defun sum-tc (i acc)
               (if (< i 10000) (sum-tc (+ i 1) (+ acc i)) acc))
             [(fib 25) (sum-tc 0 0)]",
        );
        assert_eq!(
            v,
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Integer(75025),
                Value::Integer(49_995_000),
            ]))
        );
    }

    #[test]
    fn jit_overflow_deopts_cleanly_to_exact_error() {
        // Trigger OSR loop then cross i64::MAX -> must deopt cleanly and raise exact overflow error.
        let err1 = eval_zio_err(
            "(loop ((i 0) (acc 9223372036854775000))
               (if (< i 1000) (recur (+ i 1) (+ acc 1)) acc))",
        );
        assert!(err1.contains("integer overflow"), "got: {err1}");

        // Whole-function i64::MAX + 1 must also deopt cleanly to exact overflow error.
        let err2 = eval_zio_err(
            "(defun inc-big (x) (+ x 1))
             (inc-big 9223372036854775807)",
        );
        assert!(err2.contains("integer overflow"), "got: {err2}");
    }

    #[test]
    fn jit_slot_guard_respects_dynamic_redefinition() {
        let v = eval_zio(
            "(defun bump (x) (+ x 1))
             (defun run-it (n)
               (loop ((i 0) (acc 0))
                 (if (< i n) (recur (+ i 1) (+ acc (bump i))) acc)))
             (def r1 (run-it 500))
             (defun bump (x) (+ x 2))
             (def r2 (run-it 500))
             [r1 r2]",
        );
        // sum(0..499) = 124750; +500 = 125250; +1000 = 125750
        assert_eq!(
            v,
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Integer(125_250),
                Value::Integer(125_750),
            ]))
        );
    }

    #[test]
    fn jit_mapv_fast_path_and_fallbacks() {
        let v = eval_zio(
            "(defun dbl (x) (* x 2))
             (let ((v1 (mapv #'dbl [1 2 3 4 5]))
                   (v2 (mapv (fn (x) (+ x 1)) [1 2.5]))
                   (v3 (handle
                         (mapv (fn (x) (+ x (perform :add x))) [1 2 3])
                         (:on :add (x) k (resume k (* x 10))))))
               [v1 v2 v3])",
        );
        assert_eq!(
            v,
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Vector(std::sync::Arc::new(im::vector![
                    Value::Integer(2),
                    Value::Integer(4),
                    Value::Integer(6),
                    Value::Integer(8),
                    Value::Integer(10),
                ])),
                Value::Vector(std::sync::Arc::new(im::vector![
                    Value::Integer(2),
                    Value::Float(3.5),
                ])),
                Value::Vector(std::sync::Arc::new(im::vector![
                    Value::Integer(11),
                    Value::Integer(22),
                    Value::Integer(33),
                ])),
            ]))
        );
    }
}
