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
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: isize) -> *mut u8;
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

    #[inline]
    fn as_batch_map_entry(&self, off: usize) -> JitBatchMapEntry {
        unsafe { std::mem::transmute::<*mut u8, JitBatchMapEntry>(self.ptr.add(off)) }
    }

    #[inline]
    fn as_batch_reduce_entry(&self, off: usize) -> JitBatchReduceEntry {
        unsafe { std::mem::transmute::<*mut u8, JitBatchReduceEntry>(self.ptr.add(off)) }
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

/// Batch map entrypoint for 1-arg compiled functions:
/// `(in_ptr, out_ptr, len, budget, max_depth) -> status (0=Ok, 2=Deopt)`.
type JitBatchMapEntry = unsafe extern "C" fn(*const i64, *mut i64, usize, u64, u64) -> u64;

/// Batch reduce entrypoint for 2-arg compiled functions:
/// `(in_ptr, len, init_acc, out_acc, budget, max_depth) -> status (0=Ok, 2=Deopt)`.
type JitBatchReduceEntry = unsafe extern "C" fn(*const i64, usize, i64, *mut i64, u64, u64) -> u64;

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
    /// Global value slot bound to a specific immutable `Arc<im::Vector<Value>>`.
    VecValue(usize),
}

#[repr(C)]
struct JitVecGetRes {
    val: i64,
    status: u64,
}

extern "C" fn zio_jit_vec_get_i64(vec_ptr: usize, idx: i64) -> JitVecGetRes {
    if idx < 0 {
        return JitVecGetRes { val: 0, status: 2 };
    }
    let v = unsafe { &*(vec_ptr as *const im::Vector<Value>) };
    match v.get(idx as usize) {
        Some(Value::Integer(n)) => JitVecGetRes { val: *n, status: 0 },
        _ => JitVecGetRes { val: 0, status: 2 },
    }
}

#[derive(Clone, Debug)]
struct SlotGuard {
    slot_index: u32,
    expected: ExpectedSlot,
}

impl SlotGuard {
    #[inline]
    fn verify(&self, module: &Arc<ModuleArtifact>, env: &Gc<Env>, root_env: &Gc<Env>) -> bool {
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
                                let op_ok = c.module.slots.get(*op_slot as usize).and_then(|s| {
                                    s.resolve_native_kind_with_root(&f.env, root_env)
                                }) == Some(*op_kind);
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
            ExpectedSlot::VecValue(expected_ptr) => slot.with_resolved_value_with_root(
                env,
                root_env,
                |v| matches!(v, Value::Vector(arc) if Arc::as_ptr(arc) as usize == *expected_ptr),
            ) == Some(true),
        }
    }
}

pub(crate) struct CompiledJitFn {
    buf: ExecBuf,
    guards: Vec<SlotGuard>,
    arity: usize,
    return_type: ValType,
    batch_map_offset: Option<usize>,
    batch_reduce_offset: Option<usize>,
}

pub(crate) struct CompiledJitLoop {
    buf: ExecBuf,
    guards: Vec<SlotGuard>,
    /// Bytecode local indices mapped to `0..local_map.len()` in the loop buffer.
    local_indices: Vec<usize>,
    /// Observed scalar type (`ValType::Int` or `ValType::Float`) for each local slot.
    local_types: Vec<ValType>,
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
    fns_f64: Vec<Option<JitFnCacheEntry>>,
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
    fn push_rbp(&mut self) {
        self.emit(&[0x55]);
    }
    fn mov_rbp_rsp(&mut self) {
        self.emit(&[0x48, 0x89, 0xE5]);
    }
    fn mov_rsp_rbp(&mut self) {
        self.emit(&[0x48, 0x89, 0xEC]);
    }
    fn pop_rbp(&mut self) {
        self.emit(&[0x5D]);
    }
    fn ret(&mut self) {
        self.emit(&[0xC3]);
    }

    fn push_rbx(&mut self) {
        self.emit(&[0x53]);
    }
    fn pop_rbx(&mut self) {
        self.emit(&[0x5B]);
    }
    fn push_r12(&mut self) {
        self.emit(&[0x41, 0x54]);
    }
    fn pop_r12(&mut self) {
        self.emit(&[0x41, 0x5C]);
    }
    fn push_r13(&mut self) {
        self.emit(&[0x41, 0x55]);
    }
    fn pop_r13(&mut self) {
        self.emit(&[0x41, 0x5D]);
    }
    fn push_r14(&mut self) {
        self.emit(&[0x41, 0x56]);
    }
    fn pop_r14(&mut self) {
        self.emit(&[0x41, 0x5E]);
    }
    fn push_r15(&mut self) {
        self.emit(&[0x41, 0x57]);
    }
    fn pop_r15(&mut self) {
        self.emit(&[0x41, 0x5F]);
    }

    fn push_rax(&mut self) {
        self.emit(&[0x50]);
    }
    fn pop_rax(&mut self) {
        self.emit(&[0x58]);
    }
    fn pop_rcx(&mut self) {
        self.emit(&[0x59]);
    }
    fn pop_rdx(&mut self) {
        self.emit(&[0x5A]);
    }
    fn pop_rsi(&mut self) {
        self.emit(&[0x5E]);
    }
    fn pop_rdi(&mut self) {
        self.emit(&[0x5F]);
    }

    fn add_rsp_imm8(&mut self, n: u8) {
        self.emit(&[0x48, 0x83, 0xC4, n]);
    }
    fn sub_rsp_imm32(&mut self, n: i32) {
        self.emit(&[0x48, 0x81, 0xEC]);
        self.emit_i32(n);
    }

    fn mov_rax_imm64(&mut self, v: i64) {
        self.emit(&[0x48, 0xB8]);
        self.emit_i64(v);
    }
    fn mov_rcx_imm64(&mut self, v: i64) {
        self.emit(&[0x48, 0xB9]);
        self.emit_i64(v);
    }
    fn mov_rax_top(&mut self) {
        self.emit(&[0x48, 0x8B, 0x04, 0x24]);
    }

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

    fn add_rax_rcx(&mut self) {
        self.emit(&[0x48, 0x01, 0xC8]);
    }
    fn sub_rax_rcx(&mut self) {
        self.emit(&[0x48, 0x29, 0xC8]);
    }
    fn imul_rax_rcx(&mut self) {
        self.emit(&[0x48, 0x0F, 0xAF, 0xC1]);
    }
    fn add_rax_imm32(&mut self, v: i32) {
        self.emit(&[0x48, 0x05]);
        self.emit_i32(v);
    }
    fn cmp_rax_rcx(&mut self) {
        self.emit(&[0x48, 0x39, 0xC8]);
    }

    fn setcc_al(&mut self, cc: u8) {
        self.emit(&[0x0F, cc, 0xC0]);
    }
    fn movzx_rax_al(&mut self) {
        self.emit(&[0x48, 0x0F, 0xB6, 0xC0]);
    }
    fn test_rax_rax(&mut self) {
        self.emit(&[0x48, 0x85, 0xC0]);
    }

    fn xor_r15d(&mut self) {
        self.emit(&[0x45, 0x31, 0xFF]);
    }
    fn xor_r13d(&mut self) {
        self.emit(&[0x45, 0x31, 0xED]);
    }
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
    fn set_r15_one(&mut self) {
        self.emit(&[0x41, 0xBF]);
        self.emit_u32(1);
    }
    fn test_r15(&mut self) {
        self.emit(&[0x4D, 0x85, 0xFF]);
    }

    fn dec_r12(&mut self) {
        self.emit(&[0x49, 0xFF, 0xCC]);
    }
    fn dec_r13(&mut self) {
        self.emit(&[0x49, 0xFF, 0xCD]);
    }
    fn inc_r13(&mut self) {
        self.emit(&[0x49, 0xFF, 0xC5]);
    }

    fn jmp(&mut self, label: usize) {
        self.emit(&[0xE9]);
        self.emit_rel32(label);
    }
    fn call(&mut self, label: usize) {
        self.emit(&[0xE8]);
        self.emit_rel32(label);
    }
    fn jcc(&mut self, cc: u8, label: usize) {
        self.emit(&[0x0F, cc]);
        self.emit_rel32(label);
    }
    fn jo(&mut self, label: usize) {
        self.jcc(0x80, label);
    }
    fn jz(&mut self, label: usize) {
        self.jcc(0x84, label);
    }
    fn jnz(&mut self, label: usize) {
        self.jcc(0x85, label);
    }

    // ── Tier-1.5 compact immediate & register-resident helpers ──
    fn mov_rax_imm(&mut self, v: i64) {
        if v == 0 {
            self.emit(&[0x31, 0xC0]); // xor eax, eax
        } else if v > 0 && v <= u32::MAX as i64 {
            self.emit(&[0xB8]);
            self.emit_u32(v as u32);
        } else if v >= i32::MIN as i64 && v <= i32::MAX as i64 {
            self.emit(&[0x48, 0xC7, 0xC0]);
            self.emit_i32(v as i32);
        } else {
            self.mov_rax_imm64(v);
        }
    }

    fn mov_rcx_imm(&mut self, v: i64) {
        if v == 0 {
            self.emit(&[0x31, 0xC9]); // xor ecx, ecx
        } else if v > 0 && v <= u32::MAX as i64 {
            self.emit(&[0xB9]);
            self.emit_u32(v as u32);
        } else if v >= i32::MIN as i64 && v <= i32::MAX as i64 {
            self.emit(&[0x48, 0xC7, 0xC1]);
            self.emit_i32(v as i32);
        } else {
            self.mov_rcx_imm64(v);
        }
    }

    fn add_rax_imm(&mut self, v: i64) {
        if (-128..=127).contains(&v) {
            self.emit(&[0x48, 0x83, 0xC0, v as i8 as u8]);
        } else if (i32::MIN as i64..=i32::MAX as i64).contains(&v) {
            self.emit(&[0x48, 0x05]);
            self.emit_i32(v as i32);
        } else {
            self.mov_rcx_imm64(v);
            self.add_rax_rcx();
        }
    }

    fn sub_rax_imm(&mut self, v: i64) {
        if (-128..=127).contains(&v) {
            self.emit(&[0x48, 0x83, 0xE8, v as i8 as u8]);
        } else if (i32::MIN as i64..=i32::MAX as i64).contains(&v) {
            self.emit(&[0x48, 0x2D]);
            self.emit_i32(v as i32);
        } else {
            self.mov_rcx_imm64(v);
            self.sub_rax_rcx();
        }
    }

    fn cmp_rax_imm(&mut self, v: i64) {
        if (-128..=127).contains(&v) {
            self.emit(&[0x48, 0x83, 0xF8, v as i8 as u8]);
        } else if (i32::MIN as i64..=i32::MAX as i64).contains(&v) {
            self.emit(&[0x48, 0x3D]);
            self.emit_i32(v as i32);
        } else {
            self.mov_rcx_imm64(v);
            self.cmp_rax_rcx();
        }
    }

    fn load_local_rcx(&mut self, slot: usize) {
        let disp = -(((slot + 1) * 8) as i32);
        self.emit(&[0x48, 0x8B, 0x8D]);
        self.emit_i32(disp);
    }

    fn mov_rcx_rax(&mut self) {
        self.emit(&[0x48, 0x89, 0xC1]);
    }
    fn mov_rdx_rax(&mut self) {
        self.emit(&[0x48, 0x89, 0xC2]);
    }
    fn mov_rdi_rax(&mut self) {
        self.emit(&[0x48, 0x89, 0xC7]);
    }

    /// Loop locals `0..4` live in caller-saved registers `r8..r11`; `>= 4` in `[rbp - 8*(k+1)]`.
    fn load_loop_local_rax(&mut self, k: usize) {
        if k < 4 {
            self.emit(&[0x4C, 0x89, 0xC0 | ((k as u8) << 3)]);
        } else {
            self.load_local(k);
        }
    }

    fn store_loop_local_rax(&mut self, k: usize) {
        if k < 4 {
            self.emit(&[0x49, 0x89, 0xC0 | (k as u8)]);
        } else {
            self.store_local_rax(k);
        }
    }

    fn store_loop_local_rdx(&mut self, k: usize) {
        if k < 4 {
            self.emit(&[0x49, 0x89, 0xD0 | (k as u8)]);
        } else {
            let disp = -(((k + 1) * 8) as i32);
            self.emit(&[0x48, 0x89, 0x95]); // mov [rbp + disp32], rdx
            self.emit_i32(disp);
        }
    }

    fn add_rax_loop_local(&mut self, k: usize) {
        if k < 4 {
            self.emit(&[0x4C, 0x01, 0xC0 | ((k as u8) << 3)]);
        } else {
            self.load_local_rcx(k);
            self.add_rax_rcx();
        }
    }

    fn sub_rax_loop_local(&mut self, k: usize) {
        if k < 4 {
            self.emit(&[0x4C, 0x29, 0xC0 | ((k as u8) << 3)]);
        } else {
            self.load_local_rcx(k);
            self.sub_rax_rcx();
        }
    }

    fn imul_rax_loop_local(&mut self, k: usize) {
        if k < 4 {
            self.emit(&[0x49, 0x0F, 0xAF, 0xC0 | (k as u8)]);
        } else {
            self.load_local_rcx(k);
            self.imul_rax_rcx();
        }
    }

    fn cmp_rax_loop_local(&mut self, k: usize) {
        if k < 4 {
            self.emit(&[0x4C, 0x39, 0xC0 | ((k as u8) << 3)]);
        } else {
            self.load_local_rcx(k);
            self.cmp_rax_rcx();
        }
    }

    // ── SSE2 scalar f64 instructions (baseline x86_64) ───────────────────────
    fn movq_xmm0_rax(&mut self) {
        self.emit(&[0x66, 0x48, 0x0F, 0x6E, 0xC0]);
    }
    fn movq_xmm1_rcx(&mut self) {
        self.emit(&[0x66, 0x48, 0x0F, 0x6E, 0xC9]);
    }
    fn movq_rax_xmm0(&mut self) {
        self.emit(&[0x66, 0x48, 0x0F, 0x7E, 0xC0]);
    }
    fn cvtsi2sd_xmm0_rax(&mut self) {
        self.emit(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0]);
    }
    fn cvtsi2sd_xmm1_rcx(&mut self) {
        self.emit(&[0xF2, 0x48, 0x0F, 0x2A, 0xC9]);
    }
    fn addsd_xmm0_xmm1(&mut self) {
        self.emit(&[0xF2, 0x0F, 0x58, 0xC1]);
    }
    fn subsd_xmm0_xmm1(&mut self) {
        self.emit(&[0xF2, 0x0F, 0x5C, 0xC1]);
    }
    fn mulsd_xmm0_xmm1(&mut self) {
        self.emit(&[0xF2, 0x0F, 0x59, 0xC1]);
    }
    fn divsd_xmm0_xmm1(&mut self) {
        self.emit(&[0xF2, 0x0F, 0x5E, 0xC1]);
    }
    fn ucomisd_xmm0_xmm1(&mut self) {
        self.emit(&[0x66, 0x0F, 0x2E, 0xC1]);
    }
    fn ucomisd_xmm1_xmm0(&mut self) {
        self.emit(&[0x66, 0x0F, 0x2E, 0xC8]);
    }
    fn mov_rdx_rcx(&mut self) {
        self.emit(&[0x48, 0x89, 0xCA]);
    }
    fn add_rdx_rdx(&mut self) {
        self.emit(&[0x48, 0x01, 0xD2]);
    }
    fn test_rcx_rcx(&mut self) {
        self.emit(&[0x48, 0x85, 0xC9]);
    }
    fn setnp_dl(&mut self) {
        self.emit(&[0x0F, 0x9B, 0xC2]);
    }
    fn and_al_dl(&mut self) {
        self.emit(&[0x20, 0xD0]);
    }
}

// ── Leaf Function Pattern Detection (for inlining e.g. `(defun a1 (x) (+ x 1))`) ──

#[derive(Clone, Debug)]
enum LeafOperand {
    Arg(usize),
    Const(i64),
    FloatConst(u64),
}

#[derive(Clone, Debug)]
struct LeafSpec {
    argc: usize,
    op_kind: NativeKind,
    op1: LeafOperand,
    op2: LeafOperand,
}

impl LeafSpec {
    #[inline]
    fn is_int_const_only(&self) -> bool {
        !matches!(self.op1, LeafOperand::FloatConst(_))
            && !matches!(self.op2, LeafOperand::FloatConst(_))
    }

    fn resolve_operand_types(&self, arg_tys: &[ValType]) -> Option<(ValType, ValType)> {
        if arg_tys.len() != self.argc || arg_tys.iter().any(|t| !t.is_numeric()) {
            return None;
        }
        let ty_of = |op: &LeafOperand| -> Option<ValType> {
            match op {
                LeafOperand::Arg(i) => arg_tys.get(*i).cloned(),
                LeafOperand::Const(_) => Some(ValType::Int),
                LeafOperand::FloatConst(_) => Some(ValType::Float),
            }
        };
        let lhs = ty_of(&self.op1)?;
        let rhs = ty_of(&self.op2)?;
        if self.op_kind == NativeKind::Div && lhs == ValType::Int && rhs == ValType::Int {
            return None;
        }
        Some((lhs, rhs))
    }
}

fn match_leaf_fn(f: &Function, root_env: &Gc<Env>) -> Option<(LeafSpec, usize, usize, u32)> {
    let closure = f.compiled.as_ref()?;
    let target = closure.module.functions.get(closure.fn_index)?;
    let argc = target.params.len();
    if target.rest.is_some() || !target.state_locals.is_empty() || (argc != 1 && argc != 2) {
        return None;
    }
    let (op_slot, i1, i2) = match &target.code[..] {
        [Instruction::GlobalCall(s), a, b, Instruction::TailCall(2)]
        | [
            Instruction::GlobalCall(s),
            a,
            b,
            Instruction::TailCall(2),
            Instruction::Return,
        ]
        | [
            Instruction::GlobalCall(s),
            a,
            b,
            Instruction::Call(2),
            Instruction::Return,
        ] => (*s, a, b),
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
                Some(Constant::FloatBits(bits)) => Some(LeafOperand::FloatConst(*bits)),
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
            | NativeKind::Div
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
    Float,
    Bool,
    Vec,
    Callee(CalleeKind),
}

impl ValType {
    #[inline]
    fn is_numeric(&self) -> bool {
        matches!(self, ValType::Int | ValType::Float)
    }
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
            if is_jit_binary_op(kind) || kind == NativeKind::OnePlus || kind == NativeKind::Get {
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

fn emit_binary_op(asm: &mut Asm, kind: NativeKind, deopt: usize, fused_jump_false: Option<usize>) {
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

/// Emit IEEE-754 SSE2 `f64` binary arithmetic or comparison on `rax = lhs`, `rcx = rhs`.
/// Automatically widens any `ValType::Int` operand via `cvtsi2sd`.
/// Binary `Div` by `+0.0`, `-0.0`, or `0` deopts so Zio raises `division-by-zero`.
/// Comparisons preserve exact IEEE-754 `NaN` semantics (always false on `NaN`).
fn emit_f64_binary_op(
    asm: &mut Asm,
    kind: NativeKind,
    lhs_ty: &ValType,
    rhs_ty: &ValType,
    deopt: usize,
    fused_jump_false: Option<usize>,
) {
    if *lhs_ty == ValType::Int {
        asm.cvtsi2sd_xmm0_rax();
    } else {
        asm.movq_xmm0_rax();
    }
    if *rhs_ty == ValType::Int {
        asm.cvtsi2sd_xmm1_rcx();
    } else {
        asm.movq_xmm1_rcx();
    }
    match kind {
        NativeKind::Add => {
            asm.addsd_xmm0_xmm1();
            asm.movq_rax_xmm0();
            asm.push_rax();
        }
        NativeKind::Sub => {
            asm.subsd_xmm0_xmm1();
            asm.movq_rax_xmm0();
            asm.push_rax();
        }
        NativeKind::Mul => {
            asm.mulsd_xmm0_xmm1();
            asm.movq_rax_xmm0();
            asm.push_rax();
        }
        NativeKind::Div => {
            if *rhs_ty == ValType::Int {
                asm.test_rcx_rcx();
                asm.jz(deopt);
            } else {
                // IEEE-754 +0.0 / -0.0 have all bits 0..62 zero: `(bits << 1) == 0`.
                asm.mov_rdx_rcx();
                asm.add_rdx_rdx();
                asm.jz(deopt);
            }
            asm.divsd_xmm0_xmm1();
            asm.movq_rax_xmm0();
            asm.push_rax();
        }
        NativeKind::Gt => {
            asm.ucomisd_xmm0_xmm1();
            if let Some(target) = fused_jump_false {
                asm.jcc(0x86, target); // jbe (CF=1 || ZF=1 -> false including NaN)
            } else {
                asm.setcc_al(0x97); // seta
                asm.movzx_rax_al();
                asm.push_rax();
            }
        }
        NativeKind::Ge => {
            asm.ucomisd_xmm0_xmm1();
            if let Some(target) = fused_jump_false {
                asm.jcc(0x82, target); // jb (CF=1 -> false including NaN)
            } else {
                asm.setcc_al(0x93); // setae
                asm.movzx_rax_al();
                asm.push_rax();
            }
        }
        NativeKind::Lt => {
            asm.ucomisd_xmm1_xmm0(); // b vs a -> a < b iff b > a
            if let Some(target) = fused_jump_false {
                asm.jcc(0x86, target); // jbe
            } else {
                asm.setcc_al(0x97); // seta
                asm.movzx_rax_al();
                asm.push_rax();
            }
        }
        NativeKind::Le => {
            asm.ucomisd_xmm1_xmm0(); // b vs a -> a <= b iff b >= a
            if let Some(target) = fused_jump_false {
                asm.jcc(0x82, target); // jb
            } else {
                asm.setcc_al(0x93); // setae
                asm.movzx_rax_al();
                asm.push_rax();
            }
        }
        NativeKind::NumEq => {
            asm.ucomisd_xmm0_xmm1();
            asm.setcc_al(0x94); // sete al
            asm.setnp_dl(); // setnp dl (0 if NaN)
            asm.and_al_dl(); // al = (ZF=1 && PF=0)
            asm.movzx_rax_al();
            if let Some(target) = fused_jump_false {
                asm.test_rax_rax();
                asm.jz(target);
            } else {
                asm.push_rax();
            }
        }
        _ => unreachable!(),
    }
}

fn emit_leaf_inline(
    asm: &mut Asm,
    spec: &LeafSpec,
    arg_tys: &[ValType],
    deopt: usize,
    fused_jump_false: Option<usize>,
) {
    // Pop args from hardware stack: arg0 in rdi, arg1 in rsi.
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
        LeafOperand::FloatConst(bits) => asm.mov_rax_imm64(bits as i64),
        _ => unreachable!(),
    }
    // Load op2 into rcx
    match spec.op2 {
        LeafOperand::Arg(0) => asm.emit(&[0x48, 0x89, 0xF9]), // mov rcx, rdi
        LeafOperand::Arg(1) => asm.emit(&[0x48, 0x89, 0xF1]), // mov rcx, rsi
        LeafOperand::Const(c) => asm.mov_rcx_imm64(c),
        LeafOperand::FloatConst(bits) => asm.mov_rcx_imm64(bits as i64),
        _ => unreachable!(),
    }
    let (lhs_ty, rhs_ty) = spec.resolve_operand_types(arg_tys).unwrap();
    if lhs_ty == ValType::Float || rhs_ty == ValType::Float {
        emit_f64_binary_op(asm, spec.op_kind, &lhs_ty, &rhs_ty, deopt, fused_jump_false);
    } else {
        emit_binary_op(asm, spec.op_kind, deopt, fused_jump_false);
    }
}

#[derive(Clone, Copy, Debug)]
enum SimpleOp {
    Local(usize),
    IntConst(i64),
}

fn parse_simple_op(instr: &Instruction, module: &ModuleArtifact) -> Option<SimpleOp> {
    match instr {
        Instruction::Local(i) => Some(SimpleOp::Local(*i)),
        Instruction::Const(c) => match module.constants.get(*c) {
            Some(Constant::Integer(n)) => Some(SimpleOp::IntConst(*n)),
            _ => None,
        },
        _ => None,
    }
}

#[inline]
fn is_arith_op(kind: NativeKind) -> bool {
    matches!(kind, NativeKind::Add | NativeKind::Sub | NativeKind::Mul)
}

/// Emit `op_a <arith_or_cmp> op_b` for `compile_fn` directly into `rax` (or fused `jcc`),
/// without pushing operands onto the hardware stack.
fn emit_fn_direct_binop(
    asm: &mut Asm,
    kind: NativeKind,
    op_a: SimpleOp,
    op_b: SimpleOp,
    deopt: usize,
    fused_jump_false: Option<usize>,
) {
    match op_a {
        SimpleOp::Local(i) => asm.load_local(i),
        SimpleOp::IntConst(v) => asm.mov_rax_imm(v),
    }
    match kind {
        NativeKind::Add => {
            match op_b {
                SimpleOp::IntConst(v) => asm.add_rax_imm(v),
                SimpleOp::Local(i) => {
                    asm.load_local_rcx(i);
                    asm.add_rax_rcx();
                }
            }
            asm.jo(deopt);
        }
        NativeKind::Sub => {
            match op_b {
                SimpleOp::IntConst(v) => asm.sub_rax_imm(v),
                SimpleOp::Local(i) => {
                    asm.load_local_rcx(i);
                    asm.sub_rax_rcx();
                }
            }
            asm.jo(deopt);
        }
        NativeKind::Mul => {
            match op_b {
                SimpleOp::IntConst(v) => asm.mov_rcx_imm(v),
                SimpleOp::Local(i) => asm.load_local_rcx(i),
            }
            asm.imul_rax_rcx();
            asm.jo(deopt);
        }
        k if is_cmp_op(k) => {
            match op_b {
                SimpleOp::IntConst(v) => asm.cmp_rax_imm(v),
                SimpleOp::Local(i) => {
                    asm.load_local_rcx(i);
                    asm.cmp_rax_rcx();
                }
            }
            if let Some(target) = fused_jump_false {
                asm.jcc(cmp_inv_jcc(k), target);
            } else {
                asm.setcc_al(cmp_setcc(k));
                asm.movzx_rax_al();
            }
        }
        _ => unreachable!(),
    }
}

/// Emit `op_a <arith_or_cmp> op_b` for `compile_loop` using register-resident locals `r8..r11`.
fn emit_loop_direct_binop(
    asm: &mut Asm,
    kind: NativeKind,
    op_a: SimpleOp,
    op_b: SimpleOp,
    map_local: &dyn Fn(usize) -> usize,
    deopt: usize,
    fused_jump_false: Option<usize>,
) {
    match op_a {
        SimpleOp::Local(i) => asm.load_loop_local_rax(map_local(i)),
        SimpleOp::IntConst(v) => asm.mov_rax_imm(v),
    }
    match kind {
        NativeKind::Add => {
            match op_b {
                SimpleOp::IntConst(v) => asm.add_rax_imm(v),
                SimpleOp::Local(i) => asm.add_rax_loop_local(map_local(i)),
            }
            asm.jo(deopt);
        }
        NativeKind::Sub => {
            match op_b {
                SimpleOp::IntConst(v) => asm.sub_rax_imm(v),
                SimpleOp::Local(i) => asm.sub_rax_loop_local(map_local(i)),
            }
            asm.jo(deopt);
        }
        NativeKind::Mul => {
            match op_b {
                SimpleOp::IntConst(v) => {
                    asm.mov_rcx_imm(v);
                    asm.imul_rax_rcx();
                }
                SimpleOp::Local(i) => asm.imul_rax_loop_local(map_local(i)),
            }
            asm.jo(deopt);
        }
        k if is_cmp_op(k) => {
            match op_b {
                SimpleOp::IntConst(v) => asm.cmp_rax_imm(v),
                SimpleOp::Local(i) => asm.cmp_rax_loop_local(map_local(i)),
            }
            if let Some(target) = fused_jump_false {
                asm.jcc(cmp_inv_jcc(k), target);
            } else {
                asm.setcc_al(cmp_setcc(k));
                asm.movzx_rax_al();
            }
        }
        _ => unreachable!(),
    }
}

/// Emit a 1-arg arithmetic `LeafSpec` evaluated on `op_arg` directly into `rax`.
fn emit_loop_leaf1_to_rax(
    asm: &mut Asm,
    spec: &LeafSpec,
    op_arg: SimpleOp,
    map_local: &dyn Fn(usize) -> usize,
    deopt: usize,
) {
    let op_a = match spec.op1 {
        LeafOperand::Arg(0) => op_arg,
        LeafOperand::Const(c) => SimpleOp::IntConst(c),
        _ => unreachable!(),
    };
    let op_b = match spec.op2 {
        LeafOperand::Arg(0) => op_arg,
        LeafOperand::Const(c) => SimpleOp::IntConst(c),
        _ => unreachable!(),
    };
    emit_loop_direct_binop(asm, spec.op_kind, op_a, op_b, map_local, deopt, None);
}

// ── Whole-Function JIT Compiler ──────────────────────────────────────────────

fn compile_fn(
    module: &Arc<ModuleArtifact>,
    fn_index: usize,
    param_type: ValType,
    env: &Gc<Env>,
    root_env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Option<CompiledJitFn> {
    let record = module.functions.get(fn_index)?;
    let arity = record.params.len();
    let cap_count = record.captures.len();
    if record.rest.is_some()
        || !record.state_locals.is_empty()
        || arity > 4
        || record.locals > 32
        || cap_count + arity > record.locals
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
    let mut local_types: Vec<Option<ValType>> = vec![None; record.locals];
    for arg_i in 0..arity {
        local_types[cap_count + arg_i] = Some(param_type.clone());
    }
    let mut return_type: Option<ValType> = None;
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
                    Constant::FloatBits(_) => st.push(ValType::Float),
                    Constant::Boolean(_) => st.push(ValType::Bool),
                    _ => return None,
                }
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Local(i) => {
                if *i < cap_count || *i >= record.locals {
                    return None;
                }
                let ty = local_types[*i].clone()?;
                st.push(ty);
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Bind(i) => {
                if *i < cap_count || *i >= record.locals {
                    return None;
                }
                let ty = st.pop()?;
                if !ty.is_numeric() {
                    return None;
                }
                match &local_types[*i] {
                    None => local_types[*i] = Some(ty),
                    Some(prev) if prev == &ty => {}
                    Some(_) => return None,
                }
                if !merge_edge(pc + 1, &st, &mut entry_stacks, &mut worklist) {
                    return None;
                }
            }
            Instruction::Store(i) | Instruction::SetLocal(i) => {
                if *i < cap_count || *i >= record.locals {
                    return None;
                }
                let ty = st.last()?.clone();
                if !ty.is_numeric() {
                    return None;
                }
                match &local_types[*i] {
                    None => local_types[*i] = Some(ty),
                    Some(prev) if prev == &ty => {}
                    Some(_) => return None,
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
                let mut arg_tys = Vec::with_capacity(argc);
                for _ in 0..argc {
                    let t = st.pop()?;
                    if !t.is_numeric() {
                        return None;
                    }
                    arg_tys.push(t);
                }
                arg_tys.reverse();
                let ValType::Callee(callee) = st.pop()? else {
                    return None;
                };
                let res_ty = match callee {
                    CalleeKind::Native(kind) => {
                        if kind == NativeKind::OnePlus {
                            if argc != 1 || arg_tys[0] != ValType::Int {
                                return None;
                            }
                            ValType::Int
                        } else if is_jit_binary_op(kind) {
                            if argc != 2 {
                                return None;
                            }
                            let any_float =
                                arg_tys[0] == ValType::Float || arg_tys[1] == ValType::Float;
                            if kind == NativeKind::Div && !any_float {
                                // Integer division produces Rational in Zio; only JIT f64 division.
                                return None;
                            }
                            if is_cmp_op(kind) {
                                ValType::Bool
                            } else if any_float {
                                ValType::Float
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
                        let (lhs_ty, rhs_ty) = spec.resolve_operand_types(&arg_tys)?;
                        if is_cmp_op(spec.op_kind) {
                            ValType::Bool
                        } else if lhs_ty == ValType::Float || rhs_ty == ValType::Float {
                            ValType::Float
                        } else {
                            ValType::Int
                        }
                    }
                    CalleeKind::SelfFn => {
                        if argc != arity || arg_tys.iter().any(|t| *t != param_type) {
                            return None;
                        }
                        if is_tail {
                            if !st.is_empty() {
                                return None;
                            }
                            continue;
                        }
                        // Non-tail self-call (e.g. `fib`): require numeric return matching param_type.
                        if let Some(prev) = &return_type {
                            if prev != &param_type {
                                return None;
                            }
                        } else {
                            return_type = Some(param_type.clone());
                        }
                        param_type.clone()
                    }
                };
                if is_tail {
                    if let Some(prev) = &return_type {
                        if prev != &res_ty {
                            return None;
                        }
                    } else {
                        return_type = Some(res_ty);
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
                if matches!(top, ValType::Callee(_)) {
                    return None;
                }
                if let Some(prev) = &return_type {
                    if prev != &top {
                        return None;
                    }
                } else {
                    return_type = Some(top);
                }
            }
            _ => return None,
        }
    }

    let return_type = return_type?;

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
    let ok_status = match return_type {
        ValType::Int => 0,
        ValType::Bool => 1,
        ValType::Float => 3,
        ValType::Vec | ValType::Callee(_) => unreachable!(),
    };
    asm.mov_rax_imm64(ok_status);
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
        asm.store_local_arg_reg(cap_count + arg_i, arg_i);
    }
    asm.bind(internal_body);

    let mut fn_is_jump_target = vec![false; n];
    fn_is_jump_target[0] = true;
    for ins in code {
        match ins {
            Instruction::Jump(t) | Instruction::JumpFalse(t) | Instruction::JumpTrue(t) => {
                if *t < n {
                    fn_is_jump_target[*t] = true;
                }
            }
            _ => {}
        }
    }

    let is_int_binop_at = |call_pc: usize| -> bool {
        entry_stacks
            .get(call_pc)
            .and_then(|s| s.as_ref())
            .is_some_and(|st| {
                st.len() >= 2
                    && st[st.len() - 2] == ValType::Int
                    && st[st.len() - 1] == ValType::Int
            })
    };

    let mut pc = 0usize;
    while pc < n {
        asm.bind(pc_labels[pc]);
        if entry_stacks[pc].is_none() {
            pc += 1;
            continue;
        }
        let st = entry_stacks[pc].as_ref().unwrap();
        let instr = &code[pc];

        // ── Tier-1.5 Peephole P1: `[GlobalCall(cmp), OpA, OpB, Call(2), JumpFalse(target)]` ──
        if pc + 4 < n
            && !fn_is_jump_target[pc + 1]
            && !fn_is_jump_target[pc + 2]
            && !fn_is_jump_target[pc + 3]
            && !fn_is_jump_target[pc + 4]
        {
            if let (
                Some(CalleeKind::Native(kind)),
                Some(op_a),
                Some(op_b),
                Instruction::Call(2),
                Instruction::JumpFalse(target),
            ) = (
                resolved_callees[pc].as_ref(),
                parse_simple_op(&code[pc + 1], module),
                parse_simple_op(&code[pc + 2], module),
                &code[pc + 3],
                &code[pc + 4],
            ) {
                if is_cmp_op(*kind) && is_int_binop_at(pc + 3) {
                    emit_fn_direct_binop(
                        &mut asm,
                        *kind,
                        op_a,
                        op_b,
                        fn_deopt,
                        Some(pc_labels[*target]),
                    );
                    pc += 5;
                    continue;
                }
            }
        }

        // ── Tier-1.5 Peephole P2: `[GlobalCall(arith), OpA, OpB, Call(2)|TailCall(2)]` ──
        if pc + 3 < n
            && !fn_is_jump_target[pc + 1]
            && !fn_is_jump_target[pc + 2]
            && !fn_is_jump_target[pc + 3]
        {
            if let (
                Some(CalleeKind::Native(kind)),
                Some(op_a),
                Some(op_b),
                Instruction::Call(2) | Instruction::TailCall(2),
            ) = (
                resolved_callees[pc].as_ref(),
                parse_simple_op(&code[pc + 1], module),
                parse_simple_op(&code[pc + 2], module),
                &code[pc + 3],
            ) {
                if is_arith_op(*kind) && is_int_binop_at(pc + 3) {
                    let is_tail = matches!(&code[pc + 3], Instruction::TailCall(2));
                    emit_fn_direct_binop(&mut asm, *kind, op_a, op_b, fn_deopt, None);
                    if is_tail {
                        asm.mov_rsp_rbp();
                        asm.pop_rbp();
                        asm.ret();
                        pc += 4;
                        continue;
                    }
                    // Fuse trailing `Return`, `Bind(dst)`, or unary `SelfFn` call (e.g. `(fib (- n 1))`)!
                    if pc + 4 < n && !fn_is_jump_target[pc + 4] {
                        match &code[pc + 4] {
                            Instruction::Return => {
                                asm.mov_rsp_rbp();
                                asm.pop_rbp();
                                asm.ret();
                                pc += 5;
                                continue;
                            }
                            Instruction::Bind(dst) => {
                                asm.store_local_rax(*dst);
                                pc += 5;
                                continue;
                            }
                            Instruction::Call(1) if arity == 1 => {
                                if let Some(st4) = entry_stacks[pc + 4].as_ref() {
                                    if st4.len() >= 2
                                        && matches!(
                                            st4[st4.len() - 2],
                                            ValType::Callee(CalleeKind::SelfFn)
                                        )
                                    {
                                        asm.mov_rdi_rax();
                                        asm.dec_r12();
                                        asm.jz(fn_deopt);
                                        asm.dec_r13();
                                        asm.jz(fn_deopt);
                                        asm.call(internal_fn);
                                        asm.inc_r13();
                                        asm.test_r15();
                                        asm.jnz(fn_deopt);
                                        asm.push_rax();
                                        pc += 5;
                                        continue;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    asm.push_rax();
                    pc += 4;
                    continue;
                }
            }
        }

        // ── Tier-1.5 Peephole P3: `[Local(i) | Const(c), Return]` ──
        if pc + 1 < n && !fn_is_jump_target[pc + 1] && matches!(&code[pc + 1], Instruction::Return)
        {
            if let Some(op) = parse_simple_op(instr, module) {
                match op {
                    SimpleOp::Local(i) => asm.load_local(i),
                    SimpleOp::IntConst(v) => asm.mov_rax_imm(v),
                }
                asm.mov_rsp_rbp();
                asm.pop_rbp();
                asm.ret();
                pc += 2;
                continue;
            }
        }

        match instr {
            Instruction::Const(idx) => {
                let val = match &module.constants[*idx] {
                    Constant::Integer(v) => *v,
                    Constant::FloatBits(bits) => *bits as i64,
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
                            let lhs_ty = &st[st.len() - 2];
                            let rhs_ty = &st[st.len() - 1];
                            let use_f64 = *lhs_ty == ValType::Float || *rhs_ty == ValType::Float;
                            asm.pop_rcx();
                            asm.pop_rax();
                            if is_tail {
                                if use_f64 {
                                    emit_f64_binary_op(
                                        &mut asm, *kind, lhs_ty, rhs_ty, fn_deopt, None,
                                    );
                                } else {
                                    emit_binary_op(&mut asm, *kind, fn_deopt, None);
                                }
                                asm.pop_rax();
                                asm.mov_rsp_rbp();
                                asm.pop_rbp();
                                asm.ret();
                            } else if is_cmp_op(*kind) && fused_jf.is_some() {
                                let target = fused_jf.unwrap();
                                if use_f64 {
                                    emit_f64_binary_op(
                                        &mut asm,
                                        *kind,
                                        lhs_ty,
                                        rhs_ty,
                                        fn_deopt,
                                        Some(pc_labels[target]),
                                    );
                                } else {
                                    emit_binary_op(
                                        &mut asm,
                                        *kind,
                                        fn_deopt,
                                        Some(pc_labels[target]),
                                    );
                                }
                                pc += 2;
                                continue;
                            } else if use_f64 {
                                emit_f64_binary_op(&mut asm, *kind, lhs_ty, rhs_ty, fn_deopt, None);
                            } else {
                                emit_binary_op(&mut asm, *kind, fn_deopt, None);
                            }
                        }
                    }
                    CalleeKind::Leaf(leaf_id) => {
                        let spec = &ctx.leaves[*leaf_id];
                        let st = entry_stacks[pc].as_ref().unwrap();
                        let arg_tys = &st[st.len() - spec.argc..];
                        if is_tail {
                            emit_leaf_inline(&mut asm, spec, arg_tys, fn_deopt, None);
                            asm.pop_rax();
                            asm.mov_rsp_rbp();
                            asm.pop_rbp();
                            asm.ret();
                        } else if is_cmp_op(spec.op_kind) && fused_jf.is_some() {
                            let target = fused_jf.unwrap();
                            emit_leaf_inline(
                                &mut asm,
                                spec,
                                arg_tys,
                                fn_deopt,
                                Some(pc_labels[target]),
                            );
                            pc += 2;
                            continue;
                        } else {
                            emit_leaf_inline(&mut asm, spec, arg_tys, fn_deopt, None);
                        }
                    }
                    CalleeKind::SelfFn => {
                        if is_tail {
                            for arg_i in (0..arity).rev() {
                                asm.pop_rax();
                                asm.store_local_rax(cap_count + arg_i);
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

    // ── Batch Map Entrypoint (1-arg): `(in_ptr, out_ptr, len, budget, max_depth) -> 0|2` ──
    let batch_map_label = if arity == 1 {
        let entry_lbl = asm.new_label();
        let loop_lbl = asm.new_label();
        let done_lbl = asm.new_label();
        let deopt_lbl = asm.new_label();
        asm.bind(entry_lbl);
        asm.push_rbp();
        asm.mov_rbp_rsp();
        asm.push_rbx();
        asm.push_r12();
        asm.push_r13();
        asm.push_r14();
        asm.push_r15();
        asm.sub_rsp_imm32(8); // [rbp - 48] = end_ptr; 16B aligned

        asm.emit(&[0x48, 0x89, 0xFB]); // mov rbx, rdi (in_ptr)
        asm.emit(&[0x49, 0x89, 0xF6]); // mov r14, rsi (out_ptr)
        asm.emit(&[0x48, 0x8D, 0x04, 0xD7]); // lea rax, [rdi + rdx*8]
        asm.emit(&[0x48, 0x89, 0x45, 0xD0]); // mov [rbp - 48], rax
        asm.emit(&[0x49, 0x89, 0xCC]); // mov r12, rcx (budget)
        asm.emit(&[0x4D, 0x89, 0xC5]); // mov r13, r8 (max_depth)
        asm.xor_r15d();

        asm.bind(loop_lbl);
        asm.emit(&[0x48, 0x3B, 0x5D, 0xD0]); // cmp rbx, [rbp - 48]
        asm.jz(done_lbl);
        asm.emit(&[0x48, 0x8B, 0x3B]); // mov rdi, [rbx]
        asm.call(internal_fn);
        asm.test_r15();
        asm.jnz(deopt_lbl);
        asm.emit(&[0x49, 0x89, 0x06]); // mov [r14], rax
        asm.emit(&[0x48, 0x83, 0xC3, 0x08]); // add rbx, 8
        asm.emit(&[0x49, 0x83, 0xC6, 0x08]); // add r14, 8
        asm.jmp(loop_lbl);

        asm.bind(done_lbl);
        asm.mov_rax_imm(0);
        asm.add_rsp_imm8(8);
        asm.pop_r15();
        asm.pop_r14();
        asm.pop_r13();
        asm.pop_r12();
        asm.pop_rbx();
        asm.pop_rbp();
        asm.ret();

        asm.bind(deopt_lbl);
        asm.mov_rax_imm(2);
        asm.add_rsp_imm8(8);
        asm.pop_r15();
        asm.pop_r14();
        asm.pop_r13();
        asm.pop_r12();
        asm.pop_rbx();
        asm.pop_rbp();
        asm.ret();
        Some(entry_lbl)
    } else {
        None
    };

    // ── Batch Reduce Entrypoint (2-arg int): `(in_ptr, len, init_acc, out_acc, budget, max_depth) -> 0|2` ──
    let batch_reduce_label = if arity == 2 && return_type != ValType::Bool {
        let entry_lbl = asm.new_label();
        let loop_lbl = asm.new_label();
        let done_lbl = asm.new_label();
        let deopt_lbl = asm.new_label();
        asm.bind(entry_lbl);
        asm.push_rbp();
        asm.mov_rbp_rsp();
        asm.push_rbx();
        asm.push_r12();
        asm.push_r13();
        asm.push_r14();
        asm.push_r15();
        asm.sub_rsp_imm32(24); // [rbp - 48] = end_ptr, [rbp - 56] = out_acc; 16B aligned

        asm.emit(&[0x48, 0x89, 0xFB]); // mov rbx, rdi (in_ptr)
        asm.emit(&[0x48, 0x8D, 0x04, 0xF7]); // lea rax, [rdi + rsi*8]
        asm.emit(&[0x48, 0x89, 0x45, 0xD0]); // mov [rbp - 48], rax
        asm.emit(&[0x49, 0x89, 0xD6]); // mov r14, rdx (acc)
        asm.emit(&[0x48, 0x89, 0x4D, 0xC8]); // mov [rbp - 56], rcx (out_acc)
        asm.emit(&[0x4D, 0x89, 0xC4]); // mov r12, r8 (budget)
        asm.emit(&[0x4D, 0x89, 0xCD]); // mov r13, r9 (max_depth)
        asm.xor_r15d();

        asm.bind(loop_lbl);
        asm.emit(&[0x48, 0x3B, 0x5D, 0xD0]); // cmp rbx, [rbp - 48]
        asm.jz(done_lbl);
        asm.emit(&[0x4C, 0x89, 0xF7]); // mov rdi, r14 (acc)
        asm.emit(&[0x48, 0x8B, 0x33]); // mov rsi, [rbx] (elem)
        asm.call(internal_fn);
        asm.test_r15();
        asm.jnz(deopt_lbl);
        asm.emit(&[0x49, 0x89, 0xC6]); // mov r14, rax (acc = result)
        asm.emit(&[0x48, 0x83, 0xC3, 0x08]); // add rbx, 8
        asm.jmp(loop_lbl);

        asm.bind(done_lbl);
        asm.emit(&[0x48, 0x8B, 0x4D, 0xC8]); // mov rcx, [rbp - 56]
        asm.emit(&[0x4C, 0x89, 0x31]); // mov [rcx], r14
        asm.mov_rax_imm(0);
        asm.add_rsp_imm8(24);
        asm.pop_r15();
        asm.pop_r14();
        asm.pop_r13();
        asm.pop_r12();
        asm.pop_rbx();
        asm.pop_rbp();
        asm.ret();

        asm.bind(deopt_lbl);
        asm.mov_rax_imm(2);
        asm.add_rsp_imm8(24);
        asm.pop_r15();
        asm.pop_r14();
        asm.pop_r13();
        asm.pop_r12();
        asm.pop_rbx();
        asm.pop_rbp();
        asm.ret();
        Some(entry_lbl)
    } else {
        None
    };

    let batch_map_offset = batch_map_label.and_then(|l| asm.labels[l]);
    let batch_reduce_offset = batch_reduce_label.and_then(|l| asm.labels[l]);
    let buf = asm.finish()?;
    Some(CompiledJitFn {
        buf,
        guards: ctx.guards,
        arity,
        return_type,
        batch_map_offset,
        batch_reduce_offset,
    })
}

// ── OSR Back-Edge Loop JIT Compiler ──────────────────────────────────────────

fn compile_loop(
    module: &Arc<ModuleArtifact>,
    fn_index: usize,
    loop_start: usize,
    loop_end: usize,
    observed_locals: &[LocalSlot],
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

    // Collect referenced local indices and their observed scalar types inside `[loop_start..=loop_end]`.
    let mut local_indices: Vec<usize> = Vec::new();
    let mut local_types: Vec<ValType> = Vec::new();
    let mut register_local = |idx: usize| -> Option<(usize, ValType)> {
        if let Some(pos) = local_indices.iter().position(|&x| x == idx) {
            return Some((pos, local_types[pos].clone()));
        }
        if local_indices.len() >= 16 {
            return None;
        }
        let ty = match observed_locals.get(idx) {
            Some(LocalSlot::Inline(BindingCell::Bound(Value::Integer(_)))) => ValType::Int,
            Some(LocalSlot::Inline(BindingCell::Bound(Value::Float(_)))) => ValType::Float,
            Some(LocalSlot::Inline(BindingCell::Bound(Value::Vector(_)))) => ValType::Vec,
            _ => return None,
        };
        local_indices.push(idx);
        local_types.push(ty.clone());
        Some((local_indices.len() - 1, ty))
    };

    // Pass 1: verify self-contained pure i64 region `[loop_start..=loop_end]`.
    let mut entry_stacks: Vec<Option<Vec<ValType>>> = vec![None; len];
    let mut resolved_callees: Vec<Option<CalleeKind>> = vec![None; len];
    let mut resolved_vec_globals: Vec<Option<usize>> = vec![None; len];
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
                    Constant::FloatBits(_) => st.push(ValType::Float),
                    Constant::Boolean(_) => st.push(ValType::Bool),
                    _ => return None,
                }
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::Local(i) => {
                let (_, ty) = register_local(*i)?;
                st.push(ty);
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::Bind(i) => {
                let (_, expected_ty) = register_local(*i)?;
                if expected_ty == ValType::Vec || st.pop()? != expected_ty {
                    return None;
                }
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::Store(i) | Instruction::SetLocal(i) => {
                let (_, expected_ty) = register_local(*i)?;
                if expected_ty == ValType::Vec || st.last()? != &expected_ty {
                    return None;
                }
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::Pop => {
                let top = st.pop()?;
                if matches!(top, ValType::Callee(_)) {
                    return None;
                }
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::Dup => {
                let top = st.last()?.clone();
                if matches!(top, ValType::Callee(_)) {
                    return None;
                }
                st.push(top);
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::MvSeal => {
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::Jump(target) => {
                if !merge_rel(
                    *target,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::JumpFalse(target) | Instruction::JumpTrue(target) => {
                if st.pop()? != ValType::Bool {
                    return None;
                }
                if !merge_rel(
                    *target,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::Global(slot_idx) => {
                let slot = module.slots.get(*slot_idx as usize)?;
                let vec_ptr = slot
                    .with_resolved_value_with_root(env, root_env, |v| match v {
                        Value::Vector(arc) => Some(Arc::as_ptr(arc) as usize),
                        _ => None,
                    })
                    .flatten()?;
                if !ctx.guards.iter().any(|g| g.slot_index == *slot_idx) {
                    ctx.guards.push(SlotGuard {
                        slot_index: *slot_idx,
                        expected: ExpectedSlot::VecValue(vec_ptr),
                    });
                }
                resolved_vec_globals[rel] = Some(vec_ptr);
                st.push(ValType::Vec);
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::GlobalCall(slot_idx) => {
                let callee = if let Some(c) = &resolved_callees[rel] {
                    c.clone()
                } else {
                    let c = ctx.resolve_global_call(*slot_idx)?;
                    // OSR loop doesn't allow recursive SelfFn calls (whole-fn JIT handles those).
                    if !callee_check(&c) {
                        return None;
                    }
                    resolved_callees[rel] = Some(c.clone());
                    c
                };
                st.push(ValType::Callee(callee));
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            Instruction::Call(argc) => {
                let argc = *argc;
                let mut arg_tys = Vec::with_capacity(argc);
                for _ in 0..argc {
                    let t = st.pop()?;
                    if !t.is_numeric() && t != ValType::Vec {
                        return None;
                    }
                    arg_tys.push(t);
                }
                arg_tys.reverse();
                let ValType::Callee(callee) = st.pop()? else {
                    return None;
                };
                let res_ty = match callee {
                    CalleeKind::Native(kind) => {
                        if kind == NativeKind::OnePlus {
                            if argc != 1 || arg_tys[0] != ValType::Int {
                                return None;
                            }
                            ValType::Int
                        } else if kind == NativeKind::Get {
                            if argc != 2 || arg_tys[0] != ValType::Vec || arg_tys[1] != ValType::Int
                            {
                                return None;
                            }
                            ValType::Int
                        } else if is_jit_binary_op(kind) {
                            if argc != 2 || !arg_tys[0].is_numeric() || !arg_tys[1].is_numeric() {
                                return None;
                            }
                            let any_float =
                                arg_tys[0] == ValType::Float || arg_tys[1] == ValType::Float;
                            if kind == NativeKind::Div && !any_float {
                                return None;
                            }
                            if is_cmp_op(kind) {
                                ValType::Bool
                            } else if any_float {
                                ValType::Float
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
                        let (lhs_ty, rhs_ty) = spec.resolve_operand_types(&arg_tys)?;
                        if is_cmp_op(spec.op_kind) {
                            ValType::Bool
                        } else if lhs_ty == ValType::Float || rhs_ty == ValType::Float {
                            ValType::Float
                        } else {
                            ValType::Int
                        }
                    }
                    CalleeKind::SelfFn => return None,
                };
                st.push(res_ty);
                if !merge_rel(
                    abs_pc + 1,
                    &st,
                    &mut entry_stacks,
                    &mut exit_targets,
                    &mut worklist,
                ) {
                    return None;
                }
            }
            _ => return None,
        }
    }

    if exit_targets.is_empty() || local_indices.is_empty() {
        return None;
    }

    let map_local = |idx: usize| -> usize { local_indices.iter().position(|&x| x == idx).unwrap() };

    // Pass 2: emit Tier-1.5 OSR loop x86_64 machine code.
    // ABI: rdi = locals_ptr (*mut i64), rsi = out_exit_pc (*mut u64), rdx = budget, rcx = out_fuel
    // Register allocation: loop locals 0..4 stay resident in r8, r9, r10, r11!
    let mut asm = Asm::new();
    let deopt_mid_label = asm.new_label();
    let deopt_backedge_label = asm.new_label();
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

    // Determine whether any local mutation happens BEFORE a potentially-overflowing `Call`.
    // In `loop/recur`, all `recur` arguments are evaluated BEFORE `Bind`s, so `need_local_checkpoint`
    // is `false` — eliminating all per-iteration `[rbx]` local checkpoint stores!
    let mut first_mut_rel: Option<usize> = None;
    let mut last_call_rel: Option<usize> = None;
    for r in 0..len {
        if entry_stacks[r].is_none() {
            continue;
        }
        match &code[loop_start + r] {
            Instruction::Bind(_) | Instruction::Store(_) | Instruction::SetLocal(_) => {
                if first_mut_rel.is_none() {
                    first_mut_rel = Some(r);
                }
            }
            Instruction::Call(_) => {
                last_call_rel = Some(r);
            }
            _ => {}
        }
    }
    let need_local_checkpoint = match (first_mut_rel, last_call_rel) {
        (Some(m), Some(c)) => m < c,
        _ => false,
    };

    // Prologue: save rbx, r12, r13, r14, r15 BEFORE setting rbp so spilled locals at [rbp - 8*(k+1)]
    // never overlap saved callee registers!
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
    asm.xor_r13d(); // r13 = exact bytecode fuel spent

    // Load initial locals from [rbx + k*8] into r8..r11 (k < 4) or [rbp - 8*(k+1)] (k >= 4).
    for k in 0..local_indices.len() {
        asm.load_rbx_off((k * 8) as i32);
        asm.store_loop_local_rax(k);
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

    let no_interior_jumps = |start: usize, count: usize| -> bool {
        if start + count > len {
            return false;
        }
        (start + 1..start + count).all(|r| !is_jump_target[r])
    };

    let mut pending_fuel: i32 = 0;
    let is_int_binop_rel = |call_rel: usize| -> bool {
        entry_stacks
            .get(call_rel)
            .and_then(|s| s.as_ref())
            .is_some_and(|st| {
                st.len() >= 2
                    && st[st.len() - 2] == ValType::Int
                    && st[st.len() - 1] == ValType::Int
            })
    };

    let mut rel = 0usize;
    while rel < len {
        if is_jump_target[rel] && pending_fuel > 0 {
            asm.add_r13_imm32(pending_fuel);
            pending_fuel = 0;
        }
        asm.bind(pc_labels[rel]);
        if rel == 0 {
            // Checkpoint iteration-start fuel into [r15] (1 instruction) so mid-iteration overflow
            // deopt never double-charges fuel; only checkpoint locals if mutated before a Call.
            asm.emit(&[0x4D, 0x89, 0x2F]); // mov [r15], r13
            if need_local_checkpoint {
                for k in 0..local_indices.len() {
                    asm.load_loop_local_rax(k);
                    asm.store_rbx_off_rax((k * 8) as i32);
                }
            }
        }
        if entry_stacks[rel].is_none() {
            rel += 1;
            continue;
        }
        let abs_pc = loop_start + rel;
        let st = entry_stacks[rel].as_ref().unwrap();
        let instr = &code[abs_pc];

        // ── Tier-1.5 Peephole L1: `[GlobalCall(cmp), OpA, OpB, Call(2), JumpFalse(target)]` ──
        if no_interior_jumps(rel, 5) {
            if let (
                Some(CalleeKind::Native(kind)),
                Some(op_a),
                Some(op_b),
                Instruction::Call(2),
                Instruction::JumpFalse(target),
            ) = (
                resolved_callees[rel].as_ref(),
                parse_simple_op(&code[abs_pc + 1], module),
                parse_simple_op(&code[abs_pc + 2], module),
                &code[abs_pc + 3],
                &code[abs_pc + 4],
            ) {
                if is_cmp_op(*kind) && is_int_binop_rel(rel + 3) {
                    pending_fuel += 5;
                    asm.add_r13_imm32(pending_fuel);
                    pending_fuel = 0;
                    emit_loop_direct_binop(
                        &mut asm,
                        *kind,
                        op_a,
                        op_b,
                        &map_local,
                        deopt_mid_label,
                        Some(target_label(*target)),
                    );
                    rel += 5;
                    continue;
                }
            }
        }

        // ── Tier-1.5 Peephole L2: 2-var `recur` with binary + binary (`sum_10M`) ──
        // `[GlobalCall(op1), A1, B1, Call(2), GlobalCall(op2), A2, B2, Call(2), Bind(dst2), Bind(dst1)]`
        if no_interior_jumps(rel, 10) {
            if let (
                Some(CalleeKind::Native(op1)),
                Some(a1),
                Some(b1),
                Instruction::Call(2),
                Some(CalleeKind::Native(op2)),
                Some(a2),
                Some(b2),
                Instruction::Call(2),
                Instruction::Bind(dst2),
                Instruction::Bind(dst1),
            ) = (
                resolved_callees[rel].as_ref(),
                parse_simple_op(&code[abs_pc + 1], module),
                parse_simple_op(&code[abs_pc + 2], module),
                &code[abs_pc + 3],
                resolved_callees[rel + 4].as_ref(),
                parse_simple_op(&code[abs_pc + 5], module),
                parse_simple_op(&code[abs_pc + 6], module),
                &code[abs_pc + 7],
                &code[abs_pc + 8],
                &code[abs_pc + 9],
            ) {
                if is_arith_op(*op1)
                    && is_arith_op(*op2)
                    && is_int_binop_rel(rel + 3)
                    && is_int_binop_rel(rel + 7)
                {
                    emit_loop_direct_binop(
                        &mut asm,
                        *op1,
                        a1,
                        b1,
                        &map_local,
                        deopt_mid_label,
                        None,
                    );
                    asm.mov_rdx_rax();
                    emit_loop_direct_binop(
                        &mut asm,
                        *op2,
                        a2,
                        b2,
                        &map_local,
                        deopt_mid_label,
                        None,
                    );
                    asm.store_loop_local_rax(map_local(*dst2));
                    asm.store_loop_local_rdx(map_local(*dst1));
                    pending_fuel += 10;
                    rel += 10;
                    continue;
                }
            }
        }

        // ── Tier-1.5 Peephole L3: 2-var `recur` with binary + nested 1-arg leaf (`fn_call_10M`) ──
        // `[GlobalCall(op1), A1, B1, Call(2), GlobalCall(op2), A2, GlobalCall(leaf), A3, Call(1), Call(2), Bind(dst2), Bind(dst1)]`
        if no_interior_jumps(rel, 12) {
            if let (
                Some(CalleeKind::Native(op1)),
                Some(a1),
                Some(b1),
                Instruction::Call(2),
                Some(CalleeKind::Native(op2)),
                Some(a2),
                Some(CalleeKind::Leaf(leaf_id)),
                Some(a3),
                Instruction::Call(1),
                Instruction::Call(2),
                Instruction::Bind(dst2),
                Instruction::Bind(dst1),
            ) = (
                resolved_callees[rel].as_ref(),
                parse_simple_op(&code[abs_pc + 1], module),
                parse_simple_op(&code[abs_pc + 2], module),
                &code[abs_pc + 3],
                resolved_callees[rel + 4].as_ref(),
                parse_simple_op(&code[abs_pc + 5], module),
                resolved_callees[rel + 6].as_ref(),
                parse_simple_op(&code[abs_pc + 7], module),
                &code[abs_pc + 8],
                &code[abs_pc + 9],
                &code[abs_pc + 10],
                &code[abs_pc + 11],
            ) {
                let spec = &ctx.leaves[*leaf_id];
                let leaf_arg_is_int =
                    entry_stacks[rel + 8].as_ref().and_then(|s| s.last()) == Some(&ValType::Int);
                if is_arith_op(*op1)
                    && is_arith_op(*op2)
                    && spec.argc == 1
                    && spec.is_int_const_only()
                    && leaf_arg_is_int
                    && is_arith_op(spec.op_kind)
                    && is_int_binop_rel(rel + 3)
                    && is_int_binop_rel(rel + 9)
                {
                    emit_loop_direct_binop(
                        &mut asm,
                        *op1,
                        a1,
                        b1,
                        &map_local,
                        deopt_mid_label,
                        None,
                    );
                    asm.mov_rdx_rax();
                    emit_loop_leaf1_to_rax(&mut asm, spec, a3, &map_local, deopt_mid_label);
                    asm.mov_rcx_rax();
                    match a2 {
                        SimpleOp::Local(i) => asm.load_loop_local_rax(map_local(i)),
                        SimpleOp::IntConst(v) => asm.mov_rax_imm(v),
                    }
                    match *op2 {
                        NativeKind::Add => asm.add_rax_rcx(),
                        NativeKind::Sub => asm.sub_rax_rcx(),
                        NativeKind::Mul => asm.imul_rax_rcx(),
                        _ => unreachable!(),
                    }
                    asm.jo(deopt_mid_label);
                    asm.store_loop_local_rax(map_local(*dst2));
                    asm.store_loop_local_rdx(map_local(*dst1));
                    // 12 outer instructions + 4 inlined leaf body instructions = 16 exact fuel!
                    pending_fuel += 16;
                    rel += 12;
                    continue;
                }
            }
        }

        // ── Tier-1.5 Peephole L3b: 2-var `recur` with binary + direct 1-arg leaf (`(recur (+ i 1) (a1 v))`) ──
        // `[GlobalCall(op1), A1, B1, Call(2), GlobalCall(leaf), A2, Call(1), Bind(dst2), Bind(dst1)]`
        if no_interior_jumps(rel, 9) {
            if let (
                Some(CalleeKind::Native(op1)),
                Some(a1),
                Some(b1),
                Instruction::Call(2),
                Some(CalleeKind::Leaf(leaf_id)),
                Some(a2),
                Instruction::Call(1),
                Instruction::Bind(dst2),
                Instruction::Bind(dst1),
            ) = (
                resolved_callees[rel].as_ref(),
                parse_simple_op(&code[abs_pc + 1], module),
                parse_simple_op(&code[abs_pc + 2], module),
                &code[abs_pc + 3],
                resolved_callees[rel + 4].as_ref(),
                parse_simple_op(&code[abs_pc + 5], module),
                &code[abs_pc + 6],
                &code[abs_pc + 7],
                &code[abs_pc + 8],
            ) {
                let spec = &ctx.leaves[*leaf_id];
                let leaf_arg_is_int =
                    entry_stacks[rel + 6].as_ref().and_then(|s| s.last()) == Some(&ValType::Int);
                if is_arith_op(*op1)
                    && spec.argc == 1
                    && spec.is_int_const_only()
                    && leaf_arg_is_int
                    && is_arith_op(spec.op_kind)
                    && is_int_binop_rel(rel + 3)
                {
                    emit_loop_direct_binop(
                        &mut asm,
                        *op1,
                        a1,
                        b1,
                        &map_local,
                        deopt_mid_label,
                        None,
                    );
                    asm.mov_rdx_rax();
                    emit_loop_leaf1_to_rax(&mut asm, spec, a2, &map_local, deopt_mid_label);
                    asm.store_loop_local_rax(map_local(*dst2));
                    asm.store_loop_local_rdx(map_local(*dst1));
                    // 9 outer instructions + 4 inlined leaf body instructions = 13 exact fuel!
                    pending_fuel += 13;
                    rel += 9;
                    continue;
                }
            }
        }

        // ── Tier-1.5 Peephole L4: `[GlobalCall(op), A, GlobalCall(leaf), B, Call(1), Call(2)]` (+ optional Bind) ──
        if no_interior_jumps(rel, 6) {
            if let (
                Some(CalleeKind::Native(op)),
                Some(a),
                Some(CalleeKind::Leaf(leaf_id)),
                Some(b),
                Instruction::Call(1),
                Instruction::Call(2),
            ) = (
                resolved_callees[rel].as_ref(),
                parse_simple_op(&code[abs_pc + 1], module),
                resolved_callees[rel + 2].as_ref(),
                parse_simple_op(&code[abs_pc + 3], module),
                &code[abs_pc + 4],
                &code[abs_pc + 5],
            ) {
                let spec = &ctx.leaves[*leaf_id];
                let leaf_arg_is_int =
                    entry_stacks[rel + 4].as_ref().and_then(|s| s.last()) == Some(&ValType::Int);
                if is_arith_op(*op)
                    && spec.argc == 1
                    && spec.is_int_const_only()
                    && leaf_arg_is_int
                    && is_arith_op(spec.op_kind)
                    && is_int_binop_rel(rel + 5)
                {
                    emit_loop_leaf1_to_rax(&mut asm, spec, b, &map_local, deopt_mid_label);
                    asm.mov_rcx_rax();
                    match a {
                        SimpleOp::Local(i) => asm.load_loop_local_rax(map_local(i)),
                        SimpleOp::IntConst(v) => asm.mov_rax_imm(v),
                    }
                    match *op {
                        NativeKind::Add => asm.add_rax_rcx(),
                        NativeKind::Sub => asm.sub_rax_rcx(),
                        NativeKind::Mul => asm.imul_rax_rcx(),
                        _ => unreachable!(),
                    }
                    asm.jo(deopt_mid_label);
                    if rel + 6 < len && !is_jump_target[rel + 6] {
                        if let Instruction::Bind(dst) = &code[abs_pc + 6] {
                            asm.store_loop_local_rax(map_local(*dst));
                            pending_fuel += 11;
                            rel += 7;
                            continue;
                        }
                    }
                    asm.push_rax();
                    pending_fuel += 10;
                    rel += 6;
                    continue;
                }
            }
        }

        // ── Tier-1.5 Peephole L5: `[GlobalCall(arith), A, B, Call(2)]` (+ optional Bind) ──
        if no_interior_jumps(rel, 4) {
            if let (Some(CalleeKind::Native(kind)), Some(a), Some(b), Instruction::Call(2)) = (
                resolved_callees[rel].as_ref(),
                parse_simple_op(&code[abs_pc + 1], module),
                parse_simple_op(&code[abs_pc + 2], module),
                &code[abs_pc + 3],
            ) {
                if is_arith_op(*kind) && is_int_binop_rel(rel + 3) {
                    emit_loop_direct_binop(
                        &mut asm,
                        *kind,
                        a,
                        b,
                        &map_local,
                        deopt_mid_label,
                        None,
                    );
                    if rel + 4 < len && !is_jump_target[rel + 4] {
                        if let Instruction::Bind(dst) = &code[abs_pc + 4] {
                            asm.store_loop_local_rax(map_local(*dst));
                            pending_fuel += 5;
                            rel += 5;
                            continue;
                        }
                    }
                    asm.push_rax();
                    pending_fuel += 4;
                    rel += 4;
                    continue;
                }
            }
        }

        // ── Tier-1.5 Peephole L5f: direct-register f64 `[GlobalCall(add/sub/mul), A, B, Call(2)]` (+ optional Bind) ──
        if no_interior_jumps(rel, 4) {
            if let (Some(CalleeKind::Native(kind)), Instruction::Call(2)) =
                (resolved_callees[rel].as_ref(), &code[abs_pc + 3])
            {
                let parse_f64_op =
                    |instr: &Instruction| -> Option<(Option<usize>, Option<i64>, ValType)> {
                        match instr {
                            Instruction::Local(i) => {
                                let pos = map_local(*i);
                                let ty = local_types[pos].clone();
                                if ty.is_numeric() {
                                    Some((Some(pos), None, ty))
                                } else {
                                    None
                                }
                            }
                            Instruction::Const(c) => match module.constants.get(*c) {
                                Some(Constant::Integer(n)) => Some((None, Some(*n), ValType::Int)),
                                Some(Constant::FloatBits(bits)) => {
                                    Some((None, Some(*bits as i64), ValType::Float))
                                }
                                _ => None,
                            },
                            _ => None,
                        }
                    };
                if is_arith_op(*kind) {
                    if let (Some((a_loc, a_imm, a_ty)), Some((b_loc, b_imm, b_ty))) = (
                        parse_f64_op(&code[abs_pc + 1]),
                        parse_f64_op(&code[abs_pc + 2]),
                    ) {
                        if a_ty == ValType::Float || b_ty == ValType::Float {
                            match (a_loc, a_imm) {
                                (Some(pos), _) => asm.load_loop_local_rax(pos),
                                (_, Some(imm)) => asm.mov_rax_imm64(imm),
                                _ => unreachable!(),
                            }
                            if a_ty == ValType::Float {
                                asm.movq_xmm0_rax();
                            } else {
                                asm.cvtsi2sd_xmm0_rax();
                            }
                            match (b_loc, b_imm) {
                                (Some(pos), _) => {
                                    asm.load_loop_local_rax(pos);
                                    asm.mov_rcx_rax();
                                }
                                (_, Some(imm)) => asm.mov_rcx_imm64(imm),
                                _ => unreachable!(),
                            }
                            if b_ty == ValType::Float {
                                asm.movq_xmm1_rcx();
                            } else {
                                asm.cvtsi2sd_xmm1_rcx();
                            }
                            match *kind {
                                NativeKind::Add => asm.addsd_xmm0_xmm1(),
                                NativeKind::Sub => asm.subsd_xmm0_xmm1(),
                                NativeKind::Mul => asm.mulsd_xmm0_xmm1(),
                                _ => unreachable!(),
                            }
                            asm.movq_rax_xmm0();
                            if rel + 4 < len && !is_jump_target[rel + 4] {
                                if let Instruction::Bind(dst) = &code[abs_pc + 4] {
                                    asm.store_loop_local_rax(map_local(*dst));
                                    pending_fuel += 5;
                                    rel += 5;
                                    continue;
                                }
                            }
                            asm.push_rax();
                            pending_fuel += 4;
                            rel += 4;
                            continue;
                        }
                    }
                }
            }
        }

        // ── Tier-1.5 Peephole L6: `[GlobalCall(leaf), A, Call(1)]` (+ optional Bind) ──
        if no_interior_jumps(rel, 3) {
            if let (Some(CalleeKind::Leaf(leaf_id)), Some(a), Instruction::Call(1)) = (
                resolved_callees[rel].as_ref(),
                parse_simple_op(&code[abs_pc + 1], module),
                &code[abs_pc + 2],
            ) {
                let spec = &ctx.leaves[*leaf_id];
                let leaf_arg_is_int =
                    entry_stacks[rel + 2].as_ref().and_then(|s| s.last()) == Some(&ValType::Int);
                if spec.argc == 1
                    && spec.is_int_const_only()
                    && leaf_arg_is_int
                    && is_arith_op(spec.op_kind)
                {
                    emit_loop_leaf1_to_rax(&mut asm, spec, a, &map_local, deopt_mid_label);
                    if rel + 3 < len && !is_jump_target[rel + 3] {
                        if let Instruction::Bind(dst) = &code[abs_pc + 3] {
                            asm.store_loop_local_rax(map_local(*dst));
                            pending_fuel += 8;
                            rel += 4;
                            continue;
                        }
                    }
                    asm.push_rax();
                    pending_fuel += 7;
                    rel += 3;
                    continue;
                }
            }
        }

        match instr {
            Instruction::Const(idx) => {
                let val = match &module.constants[*idx] {
                    Constant::Integer(v) => *v,
                    Constant::FloatBits(bits) => *bits as i64,
                    Constant::Boolean(b) => i64::from(*b),
                    _ => unreachable!(),
                };
                asm.mov_rax_imm(val);
                asm.push_rax();
            }
            Instruction::Local(i) => {
                asm.load_loop_local_rax(map_local(*i));
                asm.push_rax();
            }
            Instruction::Bind(i) => {
                asm.pop_rax();
                asm.store_loop_local_rax(map_local(*i));
            }
            Instruction::Store(i) | Instruction::SetLocal(i) => {
                asm.mov_rax_top();
                asm.store_loop_local_rax(map_local(*i));
            }
            Instruction::Pop => {
                asm.add_rsp_imm8(8);
            }
            Instruction::Dup => {
                asm.mov_rax_top();
                asm.push_rax();
            }
            Instruction::Global(_) => {
                let vec_ptr = resolved_vec_globals[rel].unwrap();
                asm.mov_rax_imm64(vec_ptr as i64);
                asm.push_rax();
            }
            Instruction::MvSeal | Instruction::GlobalCall(_) => {}
            Instruction::Jump(target) => {
                pending_fuel += 1;
                asm.add_r13_imm32(pending_fuel);
                pending_fuel = 0;
                if *target <= abs_pc {
                    asm.dec_r12();
                    asm.jz(deopt_backedge_label);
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
                let fused_jf = if rel + 1 < len && !is_jump_target[rel + 1] {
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
                            asm.add_rax_imm(1);
                            asm.jo(deopt_mid_label);
                            asm.push_rax();
                        } else if *kind == NativeKind::Get {
                            asm.pop_rsi(); // idx
                            asm.pop_rdi(); // vec_ptr
                            // Save caller-saved loop local registers r8..r11 and align rsp to 16B.
                            asm.emit(&[0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53]); // push r8..r11
                            asm.emit(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xE4, 0xF0]); // push rbp; mov rbp, rsp; and rsp, -16
                            asm.mov_rax_imm64(zio_jit_vec_get_i64 as *const () as usize as i64);
                            asm.emit(&[0xFF, 0xD0]); // call rax -> rax=val, rdx=status
                            asm.emit(&[0x48, 0x89, 0xEC, 0x5D]); // mov rsp, rbp; pop rbp
                            asm.emit(&[0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58]); // pop r11..r8
                            asm.emit(&[0x48, 0x85, 0xD2]); // test rdx, rdx
                            asm.jnz(deopt_mid_label);
                            asm.push_rax();
                        } else {
                            let lhs_ty = &st[st.len() - 2];
                            let rhs_ty = &st[st.len() - 1];
                            let use_f64 = *lhs_ty == ValType::Float || *rhs_ty == ValType::Float;
                            asm.pop_rcx();
                            asm.pop_rax();
                            if is_cmp_op(*kind)
                                && let Some(target) = fused_jf
                            {
                                pending_fuel += 2;
                                asm.add_r13_imm32(pending_fuel);
                                pending_fuel = 0;
                                if use_f64 {
                                    emit_f64_binary_op(
                                        &mut asm,
                                        *kind,
                                        lhs_ty,
                                        rhs_ty,
                                        deopt_mid_label,
                                        Some(target_label(target)),
                                    );
                                } else {
                                    emit_binary_op(
                                        &mut asm,
                                        *kind,
                                        deopt_mid_label,
                                        Some(target_label(target)),
                                    );
                                }
                                rel += 2;
                                continue;
                            } else if use_f64 {
                                emit_f64_binary_op(
                                    &mut asm,
                                    *kind,
                                    lhs_ty,
                                    rhs_ty,
                                    deopt_mid_label,
                                    None,
                                );
                            } else {
                                emit_binary_op(&mut asm, *kind, deopt_mid_label, None);
                            }
                        }
                    }
                    CalleeKind::Leaf(leaf_id) => {
                        let spec = &ctx.leaves[*leaf_id];
                        let st = entry_stacks[rel].as_ref().unwrap();
                        let arg_tys = &st[st.len() - spec.argc..];
                        if is_cmp_op(spec.op_kind)
                            && let Some(target) = fused_jf
                        {
                            pending_fuel += 6;
                            asm.add_r13_imm32(pending_fuel);
                            pending_fuel = 0;
                            emit_leaf_inline(
                                &mut asm,
                                spec,
                                arg_tys,
                                deopt_mid_label,
                                Some(target_label(target)),
                            );
                            rel += 2;
                            continue;
                        } else {
                            pending_fuel += 4;
                            emit_leaf_inline(&mut asm, spec, arg_tys, deopt_mid_label, None);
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
            asm.load_loop_local_rax(k);
            asm.store_rbx_off_rax((k * 8) as i32);
        }
        asm.emit(&[0x4D, 0x89, 0x2F]); // mov [r15], r13
        asm.mov_rax_imm(abs_exit as i64);
        asm.emit(&[0x49, 0x89, 0x06]); // mov [r14], rax
        asm.mov_rax_imm(0);
        asm.mov_rsp_rbp();
        asm.pop_rbp();
        asm.pop_r15();
        asm.pop_r14();
        asm.pop_r13();
        asm.pop_r12();
        asm.pop_rbx();
        asm.ret();
    }

    // Mid-iteration deopt stub (e.g. overflow): [r15] holds iteration-start fuel; if locals were
    // not checkpointed at rel == 0, they are still unmodified in r8..r11 -> store back to [rbx].
    asm.bind(deopt_mid_label);
    if !need_local_checkpoint {
        for k in 0..local_indices.len() {
            asm.load_loop_local_rax(k);
            asm.store_rbx_off_rax((k * 8) as i32);
        }
    }
    asm.mov_rax_imm(2);
    asm.mov_rsp_rbp();
    asm.pop_rbp();
    asm.pop_r15();
    asm.pop_r14();
    asm.pop_r13();
    asm.pop_r12();
    asm.pop_rbx();
    asm.ret();

    // Back-edge budget deopt stub: iteration completed, so flush updated locals & r13 fuel.
    asm.bind(deopt_backedge_label);
    for k in 0..local_indices.len() {
        asm.load_loop_local_rax(k);
        asm.store_rbx_off_rax((k * 8) as i32);
    }
    asm.emit(&[0x4D, 0x89, 0x2F]); // mov [r15], r13
    asm.mov_rax_imm(2);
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
        local_types,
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
    param_type: ValType,
    env: &Gc<Env>,
    root_env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Option<Arc<CompiledJitFn>> {
    let is_f64 = param_type == ValType::Float;
    let mut cache = module.jit_cache.borrow_mut();
    let slots = if is_f64 {
        &mut cache.fns_f64
    } else {
        &mut cache.fns
    };
    if slots.len() <= fn_index {
        slots.resize_with(module.functions.len(), || None);
    }
    match &slots[fn_index] {
        Some(JitFnCacheEntry::Compiled(compiled)) => return Some(Arc::clone(compiled)),
        Some(JitFnCacheEntry::Rejected) => return None,
        None => {}
    }
    drop(cache);
    let compiled = compile_fn(module, fn_index, param_type, env, root_env, engine);
    let mut cache = module.jit_cache.borrow_mut();
    let slots = if is_f64 {
        &mut cache.fns_f64
    } else {
        &mut cache.fns
    };
    match compiled {
        Some(c) => {
            let arc = Arc::new(c);
            slots[fn_index] = Some(JitFnCacheEntry::Compiled(Arc::clone(&arc)));
            Some(arc)
        }
        None => {
            slots[fn_index] = Some(JitFnCacheEntry::Rejected);
            None
        }
    }
}

/// Try to execute a compiled function via native x86_64 JIT on `i64` or `f64` arguments.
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
    let param_type = match args.first() {
        None | Some(Value::Integer(_)) => {
            for (i, v) in args.iter().enumerate() {
                match v {
                    Value::Integer(n) => raw_args[i] = *n,
                    _ => return None,
                }
            }
            ValType::Int
        }
        Some(Value::Float(_)) => {
            for (i, v) in args.iter().enumerate() {
                match v {
                    Value::Float(f) => raw_args[i] = f.to_bits() as i64,
                    _ => return None,
                }
            }
            ValType::Float
        }
        _ => return None,
    };
    let root_env = engine.env();
    let compiled = get_or_compile_fn(
        &closure.module,
        closure.fn_index,
        param_type,
        &func.env,
        root_env,
        engine,
    )?;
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
    let status = unsafe {
        entry(
            raw_args.as_ptr(),
            &mut out_val,
            DEFAULT_JIT_BUDGET,
            max_depth,
        )
    };
    match status {
        0 => Some(Value::Integer(out_val)),
        1 => Some(Value::Boolean(out_val != 0)),
        3 => Some(Value::Float(f64::from_bits(out_val as u64))),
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
            let built = compile_loop(
                module, fn_index, loop_start, loop_end, locals, env, root_env, engine,
            );
            let mut cache = module.jit_cache.borrow_mut();
            match built {
                Some(c) => {
                    let arc = Arc::new(c);
                    cache.loops.insert(
                        (fn_index, loop_start),
                        JitLoopCacheEntry::Compiled(Arc::clone(&arc)),
                    );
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
    for (k, (&loc_idx, ty)) in compiled
        .local_indices
        .iter()
        .zip(compiled.local_types.iter())
        .enumerate()
    {
        match (ty, locals.get(loc_idx)) {
            (ValType::Int, Some(LocalSlot::Inline(BindingCell::Bound(Value::Integer(n))))) => {
                raw_locals[k] = *n;
            }
            (ValType::Float, Some(LocalSlot::Inline(BindingCell::Bound(Value::Float(f))))) => {
                raw_locals[k] = f.to_bits() as i64;
            }
            (ValType::Vec, Some(LocalSlot::Inline(BindingCell::Bound(Value::Vector(arc))))) => {
                raw_locals[k] = Arc::as_ptr(arc) as usize as i64;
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
    for (k, (&loc_idx, ty)) in compiled
        .local_indices
        .iter()
        .zip(compiled.local_types.iter())
        .enumerate()
    {
        let val = match ty {
            ValType::Int => Value::Integer(raw_locals[k]),
            ValType::Float => Value::Float(f64::from_bits(raw_locals[k] as u64)),
            ValType::Vec => continue, // read-only invariant vector ref
            _ => unreachable!(),
        };
        locals[loc_idx] = LocalSlot::Inline(BindingCell::Bound(val));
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
pub(crate) fn try_run_map_vec(
    func: &Function,
    coll: &im::Vector<Value>,
    engine: &dyn EvalEngine,
) -> Option<im::Vector<Value>> {
    if !jit_allowed(engine) {
        return None;
    }
    let param_type = match coll.front() {
        None | Some(Value::Integer(_)) => ValType::Int,
        Some(Value::Float(_)) => ValType::Float,
        _ => return None,
    };
    let closure = func.compiled.as_ref()?;
    let root_env = engine.env();
    let compiled = get_or_compile_fn(
        &closure.module,
        closure.fn_index,
        param_type.clone(),
        &func.env,
        root_env,
        engine,
    )?;
    if compiled.arity != 1 {
        return None;
    }
    for g in &compiled.guards {
        if !g.verify(&closure.module, &func.env, root_env) {
            return None;
        }
    }
    let batch_off = compiled.batch_map_offset?;
    let batch_entry = compiled.buf.as_batch_map_entry(batch_off);
    let return_type = compiled.return_type.clone();
    // Clone RRB-tree structure in O(1) and mutate 64-element leaf slices directly via
    // `leaves_mut()`, avoiding per-element RRB `push_back` tree construction overhead.
    // On any type mismatch or deopt, `out` is dropped and `coll` is untouched.
    let mut out = coll.clone();
    let mut in_buf = [0i64; 64];
    let mut out_buf = [0i64; 64];
    for leaf in out.leaves_mut() {
        let count = leaf.len();
        debug_assert!(count <= 64);
        if param_type == ValType::Int {
            for (dst, elem) in in_buf[..count].iter_mut().zip(leaf.iter()) {
                let Value::Integer(n) = elem else {
                    return None;
                };
                *dst = *n;
            }
        } else {
            for (dst, elem) in in_buf[..count].iter_mut().zip(leaf.iter()) {
                let Value::Float(f) = elem else {
                    return None;
                };
                *dst = f.to_bits() as i64;
            }
        }
        let status = unsafe {
            batch_entry(
                in_buf.as_ptr(),
                out_buf.as_mut_ptr(),
                count,
                DEFAULT_JIT_BUDGET,
                1024,
            )
        };
        if status != 0 {
            return None;
        }
        match return_type {
            ValType::Bool => {
                for (dst, &v) in leaf.iter_mut().zip(out_buf[..count].iter()) {
                    *dst = Value::Boolean(v != 0);
                }
            }
            ValType::Int => {
                for (dst, &v) in leaf.iter_mut().zip(out_buf[..count].iter()) {
                    *dst = Value::Integer(v);
                }
            }
            ValType::Float => {
                for (dst, &v) in leaf.iter_mut().zip(out_buf[..count].iter()) {
                    *dst = Value::Float(f64::from_bits(v as u64));
                }
            }
            ValType::Vec | ValType::Callee(_) => return None,
        }
    }
    Some(out)
}

/// Pure-JIT vector filter fast path for `filter`:
/// evaluates a verified pure `i64|f64 -> bool` compiled predicate over 64-element leaves
/// and returns matching elements as an `im::Vector<Value>`.
#[inline(never)]
pub(crate) fn try_run_filter_vec(
    func: &Function,
    coll: &im::Vector<Value>,
    engine: &dyn EvalEngine,
) -> Option<im::Vector<Value>> {
    if !jit_allowed(engine) {
        return None;
    }
    let param_type = match coll.front() {
        None | Some(Value::Integer(_)) => ValType::Int,
        Some(Value::Float(_)) => ValType::Float,
        _ => return None,
    };
    let closure = func.compiled.as_ref()?;
    let root_env = engine.env();
    let compiled = get_or_compile_fn(
        &closure.module,
        closure.fn_index,
        param_type.clone(),
        &func.env,
        root_env,
        engine,
    )?;
    if compiled.arity != 1 || compiled.return_type != ValType::Bool {
        return None;
    }
    let batch_off = compiled.batch_map_offset?;
    for g in &compiled.guards {
        if !g.verify(&closure.module, &func.env, root_env) {
            return None;
        }
    }
    let batch_entry = compiled.buf.as_batch_map_entry(batch_off);
    let mut in_buf = [0i64; 64];
    let mut out_buf = [0i64; 64];
    let mut out: im::Vector<Value> = im::Vector::new();
    for leaf in coll.leaves() {
        let count = leaf.len();
        debug_assert!(count <= 64);
        if param_type == ValType::Int {
            for (dst, elem) in in_buf[..count].iter_mut().zip(leaf.iter()) {
                let Value::Integer(n) = elem else {
                    return None;
                };
                *dst = *n;
            }
        } else {
            for (dst, elem) in in_buf[..count].iter_mut().zip(leaf.iter()) {
                let Value::Float(f) = elem else {
                    return None;
                };
                *dst = f.to_bits() as i64;
            }
        }
        let status = unsafe {
            batch_entry(
                in_buf.as_ptr(),
                out_buf.as_mut_ptr(),
                count,
                DEFAULT_JIT_BUDGET,
                1024,
            )
        };
        if status != 0 {
            return None;
        }
        if param_type == ValType::Int {
            for i in 0..count {
                if out_buf[i] != 0 {
                    out.push_back(Value::Integer(in_buf[i]));
                }
            }
        } else {
            for i in 0..count {
                if out_buf[i] != 0 {
                    out.push_back(Value::Float(f64::from_bits(in_buf[i] as u64)));
                }
            }
        }
    }
    Some(out)
}

/// Pure-JIT / native fast fold for `(reduce f init vec)` on `i64` vectors:
/// handles both native arithmetic (`+`, `-`, `*`) directly with checked `i64` ops and
/// compiled 2-arg pure `i64 -> i64` functions via the batch-reduce JIT entrypoint.
#[inline(never)]
pub(crate) fn try_run_reduce_vec_i64(
    cb_val: &Value,
    init: i64,
    coll: &im::Vector<Value>,
    engine: &dyn EvalEngine,
) -> Option<i64> {
    if !jit_allowed(engine) {
        return None;
    }
    match cb_val {
        Value::NativeFunction(nat) => {
            let kind = nat.kind();
            if !is_arith_op(kind) {
                return None;
            }
            let mut acc = init;
            for leaf in coll.leaves() {
                for elem in leaf {
                    let Value::Integer(n) = elem else {
                        return None;
                    };
                    acc = match kind {
                        NativeKind::Add => acc.checked_add(*n)?,
                        NativeKind::Sub => acc.checked_sub(*n)?,
                        NativeKind::Mul => acc.checked_mul(*n)?,
                        _ => unreachable!(),
                    };
                }
            }
            Some(acc)
        }
        Value::Function(func) => {
            let closure = func.compiled.as_ref()?;
            let root_env = engine.env();
            let compiled = get_or_compile_fn(
                &closure.module,
                closure.fn_index,
                ValType::Int,
                &func.env,
                root_env,
                engine,
            )?;
            if compiled.arity != 2 || compiled.return_type != ValType::Int {
                return None;
            }
            let batch_off = compiled.batch_reduce_offset?;
            for g in &compiled.guards {
                if !g.verify(&closure.module, &func.env, root_env) {
                    return None;
                }
            }
            let batch_entry = compiled.buf.as_batch_reduce_entry(batch_off);
            let mut in_buf = [0i64; 64];
            let mut acc = init;
            for leaf in coll.leaves() {
                let count = leaf.len();
                debug_assert!(count <= 64);
                for (dst, elem) in in_buf[..count].iter_mut().zip(leaf.iter()) {
                    let Value::Integer(n) = elem else {
                        return None;
                    };
                    *dst = *n;
                }
                let mut next_acc = 0i64;
                let status = unsafe {
                    batch_entry(
                        in_buf.as_ptr(),
                        count,
                        acc,
                        &mut next_acc,
                        DEFAULT_JIT_BUDGET,
                        1024,
                    )
                };
                if status != 0 {
                    return None;
                }
                acc = next_acc;
            }
            Some(acc)
        }
        _ => None,
    }
}

/// Pure-JIT / native fast fold for `(reduce f init vec)` on `f64` vectors:
/// handles native `+`/`-`/`*`/`/` (with `== 0.0` deopt) and compiled 2-arg pure `f64 -> f64` fns.
#[inline(never)]
pub(crate) fn try_run_reduce_vec_f64(
    cb_val: &Value,
    init: f64,
    coll: &im::Vector<Value>,
    engine: &dyn EvalEngine,
) -> Option<f64> {
    if !jit_allowed(engine) {
        return None;
    }
    match cb_val {
        Value::NativeFunction(nat) => {
            let kind = nat.kind();
            if !matches!(
                kind,
                NativeKind::Add | NativeKind::Sub | NativeKind::Mul | NativeKind::Div
            ) {
                return None;
            }
            let mut acc = init;
            for leaf in coll.leaves() {
                for elem in leaf {
                    let Value::Float(x) = elem else {
                        return None;
                    };
                    acc = match kind {
                        NativeKind::Add => acc + *x,
                        NativeKind::Sub => acc - *x,
                        NativeKind::Mul => acc * *x,
                        NativeKind::Div => {
                            if *x == 0.0 {
                                return None;
                            }
                            acc / *x
                        }
                        _ => unreachable!(),
                    };
                }
            }
            Some(acc)
        }
        Value::Function(func) => {
            let closure = func.compiled.as_ref()?;
            let root_env = engine.env();
            let compiled = get_or_compile_fn(
                &closure.module,
                closure.fn_index,
                ValType::Float,
                &func.env,
                root_env,
                engine,
            )?;
            if compiled.arity != 2 || compiled.return_type != ValType::Float {
                return None;
            }
            let batch_off = compiled.batch_reduce_offset?;
            for g in &compiled.guards {
                if !g.verify(&closure.module, &func.env, root_env) {
                    return None;
                }
            }
            let batch_entry = compiled.buf.as_batch_reduce_entry(batch_off);
            let mut in_buf = [0i64; 64];
            let mut acc_bits = init.to_bits() as i64;
            for leaf in coll.leaves() {
                let count = leaf.len();
                debug_assert!(count <= 64);
                for (dst, elem) in in_buf[..count].iter_mut().zip(leaf.iter()) {
                    let Value::Float(x) = elem else {
                        return None;
                    };
                    *dst = x.to_bits() as i64;
                }
                let mut next_acc_bits = 0i64;
                let status = unsafe {
                    batch_entry(
                        in_buf.as_ptr(),
                        count,
                        acc_bits,
                        &mut next_acc_bits,
                        DEFAULT_JIT_BUDGET,
                        1024,
                    )
                };
                if status != 0 {
                    return None;
                }
                acc_bits = next_acc_bits;
            }
            Some(f64::from_bits(acc_bits as u64))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::value::Value;
    use crate::vm::loader::run_source;

    fn eval_zio(code: &str) -> Value {
        let ctx =
            crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty()).unwrap();
        run_source(&ctx, "jit-test", code).expect("eval failed")
    }

    fn eval_zio_err(code: &str) -> String {
        let ctx =
            crate::bootstrap::language_context(crate::bootstrap::ModuleRoots::empty()).unwrap();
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

    #[test]
    fn jit_batch_mapv_filter_and_reduce_fast_paths() {
        let v = eval_zio(
            "(defun step (acc x) (+ acc (* x 2)))
             (defun big? (x) (> x 5))
             (let* ((xs (range 1500))
                   (m (mapv (fn (x) (+ x 1)) (range 1500)))
                   (f (filter #'big? [1 8 3 10 5 6]))
                   (r1 (reduce #'+ 0 xs))
                   (r2 (reduce #'step 0 [1 2 3 4 5])))
               [(count m) (get m 1499) f r1 r2])",
        );
        assert_eq!(
            v,
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Integer(1500),
                Value::Integer(1500),
                Value::Vector(std::sync::Arc::new(im::vector![
                    Value::Integer(8),
                    Value::Integer(10),
                    Value::Integer(6),
                ])),
                Value::Integer(1_124_250),
                Value::Integer(30),
            ]))
        );

        // Overflow inside reduce must deopt cleanly to exact integer overflow error.
        let err = eval_zio_err("(reduce #'+ 9223372036854775807 [1])");
        assert!(err.contains("integer overflow"), "got: {err}");
    }

    #[test]
    fn jit_f64_fn_and_mixed_loop_and_div0_nan() {
        // Pure f64 function + mixed i64/f64 OSR loop (harmonic sum)
        let res = eval_zio(
            "(do
               (defun poly (x) (+ (* x 2.5) (- 1.0 (/ x 2.0))))
               (def a (poly 4.0))
               (def s (loop ((i 1) (acc 0.0))
                        (if (<= i 1000)
                          (recur (+ i 1) (+ acc (/ 1.0 i)))
                          acc)))
               (+ a s))",
        );
        let Value::Float(v) = res else {
            panic!("expected Float, got {res:?}");
        };
        let expected_h: f64 = (1..=1000).map(|i| 1.0 / (i as f64)).sum();
        let expected = (4.0 * 2.5 + (1.0 - 4.0 / 2.0)) + expected_h;
        assert!((v - expected).abs() < 1e-12, "got {v}, expected {expected}");

        // Binary float / 0.0 must deopt and raise division-by-zero error
        let err = eval_zio_err("(do (defun fdiv (a b) (/ a b)) (fdiv 1.0 0.0))");
        assert!(
            err.to_lowercase().contains("zero") || err.to_lowercase().contains("div"),
            "unexpected div-by-zero error: {err}"
        );
        let err_neg = eval_zio_err("(do (defun fdiv2 (a b) (/ a b)) (fdiv2 1.0 -0.0))");
        assert!(
            err_neg.to_lowercase().contains("zero") || err_neg.to_lowercase().contains("div"),
            "unexpected -0.0 div error: {err_neg}"
        );

        // IEEE-754 NaN comparisons must all return false
        let nan_res = eval_zio(
            "(do
               (defun cmp-lt (a b) (< a b))
               (defun cmp-le (a b) (<= a b))
               (defun cmp-gt (a b) (> a b))
               (defun cmp-ge (a b) (>= a b))
               (defun cmp-eq (a b) (= a b))
               (def nan #f(nan))
               [(cmp-lt nan 1.0) (cmp-le nan 1.0) (cmp-gt nan 1.0) (cmp-ge nan 1.0) (cmp-eq nan nan)])",
        );
        assert_eq!(
            nan_res,
            Value::Vector(std::sync::Arc::new(im::vector![
                Value::Boolean(false),
                Value::Boolean(false),
                Value::Boolean(false),
                Value::Boolean(false),
                Value::Boolean(false),
            ]))
        );
    }

    #[test]
    fn jit_f64_mapv_filter_reduce() {
        let res = eval_zio(
            "(do
               (def v (mapv #'(fn (i) (+ (* i 1.0) 0.5)) (into [] (range 200))))
               (defun scale (x) (+ (* x 2.0) 1.0))
               (defun big? (x) (> x 100.0))
               (defun sum2 (a b) (+ a b))
               (def mv (mapv #'scale v))
               (def fv (filter #'big? mv))
               (def r1 (reduce #'+ 0.0 fv))
               (def r2 (reduce #'sum2 0.0 fv))
               [(= r1 r2) (count fv) r1])",
        );
        let Value::Vector(items) = res else {
            panic!("expected Vector, got {res:?}");
        };
        assert_eq!(items[0], Value::Boolean(true));
        let expected_vals: Vec<f64> = (0..200)
            .map(|i| ((i as f64) + 0.5) * 2.0 + 1.0)
            .filter(|&x| x > 100.0)
            .collect();
        assert_eq!(items[1], Value::Integer(expected_vals.len() as i64));
        let Value::Float(r1) = items[2] else {
            panic!("expected Float");
        };
        let expected_sum: f64 = expected_vals.iter().sum();
        assert!(
            (r1 - expected_sum).abs() < 1e-9,
            "got {r1}, expected {expected_sum}"
        );
    }

    #[test]
    fn jit_vec_get_loop_and_oob_deopt() {
        let sum = eval_zio(
            "(do
               (def xs (into [] (range 1000)))
               (loop ((i 0) (s 0))
                 (if (< i 1000)
                   (recur (+ i 1) (+ s (get xs i)))
                   s)))",
        );
        assert_eq!(sum, Value::Integer(499500));

        // Out-of-bounds index inside a hot JIT loop must deopt cleanly to exact index-out-of-bounds error.
        let err = eval_zio_err(
            "(do
               (def xs2 (into [] (range 400)))
               (loop ((i 0) (s 0))
                 (if (< i 405)
                   (recur (+ i 1) (+ s (get xs2 i)))
                   s)))",
        );
        assert!(
            err.to_string().to_lowercase().contains("bound")
                || err.to_string().to_lowercase().contains("range"),
            "unexpected OOB error: {err}"
        );
    }
}
