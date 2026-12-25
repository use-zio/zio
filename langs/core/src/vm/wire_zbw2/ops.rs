//! ZBW2 instruction opcode table and single-pass instruction encoder/decoder.

use zio_zbw::DecodeLimits;
use zio_zbw::container::StringPoolView;
use zio_zbw::varint::{Cursor, write_uleb128};

use crate::error::EvalError;
use crate::vm::{
    CatchSelector, ExtentCleanup, ExtentReentry, GlobalSlot, Instruction, LayerOp, SlotNs,
    alloc_global_slot,
};

use super::value::{
    StringInterner, decode_binding_source, encode_binding_source, pool_opt_str, pool_str, read_u32,
    read_usize, zbw_err,
};

// ─── Opcode table ───────────────────────────────────────────────────────

mod op {
    pub const CONST: u8 = 0x01;
    pub const POP: u8 = 0x02;
    pub const DUP: u8 = 0x03;
    pub const LOCAL: u8 = 0x04;
    pub const CAPTURE: u8 = 0x05;
    pub const STORE: u8 = 0x06;
    pub const STORE_CAPTURE: u8 = 0x07;
    pub const SET_LOCAL: u8 = 0x08;
    pub const BIND: u8 = 0x09;
    pub const DECLARE: u8 = 0x0A;
    pub const GLOBAL: u8 = 0x0B;
    pub const GLOBAL_FN: u8 = 0x0C;
    pub const GLOBAL_CALL: u8 = 0x0D;
    pub const HEAD_NOT_FUNCTION: u8 = 0x0E;
    pub const HEAD_NOT_FUNCTION_BINDING: u8 = 0x0F;
    pub const SET_GLOBAL: u8 = 0x10;
    pub const DEFINE_BEGIN: u8 = 0x11;
    pub const DEFINE_BEGIN_LOCAL: u8 = 0x12;
    pub const DEFINE_IF_UNBOUND_BEGIN: u8 = 0x13;
    pub const DEFINE: u8 = 0x14;
    pub const DEFINE_FN: u8 = 0x15;
    pub const DEFINE_IF_UNBOUND: u8 = 0x16;
    pub const DEFINE_CONSTANT: u8 = 0x17;
    pub const DEFINE_CONSTANT_LOCAL: u8 = 0x18;
    pub const HEAD_NOT_CALLABLE: u8 = 0x19;
    pub const JUMP: u8 = 0x1A;
    pub const JUMP_FALSE: u8 = 0x1B;
    pub const JUMP_TRUE: u8 = 0x1C;
    pub const CLOSURE: u8 = 0x1D;
    pub const CALL: u8 = 0x1E;
    pub const TAIL_CALL: u8 = 0x1F;
    pub const RETURN: u8 = 0x20;
    pub const CALL_CC: u8 = 0x21;
    pub const VECTOR_N: u8 = 0x22;
    pub const SET_N: u8 = 0x23;
    pub const MAP_N: u8 = 0x24;
    pub const QUASI_CONJ: u8 = 0x25;
    pub const QUASI_LIST: u8 = 0x26;
    pub const QUASI_SET: u8 = 0x27;
    pub const HANDLER: u8 = 0x28;
    pub const UNHANDLER: u8 = 0x29;
    pub const CLEAR_ERROR: u8 = 0x2A;
    pub const WITH_HANDLERS: u8 = 0x2B;
    pub const END_WITH_HANDLERS: u8 = 0x2C;
    pub const RESTART_CASE: u8 = 0x2D;
    pub const END_RESTART_CASE: u8 = 0x2E;
    pub const UNWIND_PROTECT: u8 = 0x2F;
    pub const END_UNWIND_PROTECT: u8 = 0x30;
    pub const DYNAMIC_WIND: u8 = 0x31;
    pub const END_DYNAMIC_WIND: u8 = 0x32;
    pub const LAYER_BEGIN: u8 = 0x33;
    pub const LAYER_END: u8 = 0x34;
    pub const WITH_EXTENT: u8 = 0x35;
    pub const SIGNAL: u8 = 0x36;
    pub const INVOKE_RESTART: u8 = 0x37;
    pub const FIND_RESTART: u8 = 0x38;
    pub const CONDITION_Q: u8 = 0x39;
    pub const METADATA: u8 = 0x3A;
    pub const MACRO: u8 = 0x3B;
    pub const MACRO_RULES: u8 = 0x3C;
    pub const MODULE: u8 = 0x3D;
    pub const METHOD: u8 = 0x3E;
    pub const CLASS: u8 = 0x3F;
    pub const EFFECT_HANDLER: u8 = 0x40;
    pub const SET_EFFECT_HANDLER_RETURN: u8 = 0x41;
    pub const SET_EFFECT_HANDLER_ELSE: u8 = 0x42;
    pub const SET_EFFECT_HANDLER_ONCE: u8 = 0x43;
    pub const SET_EFFECT_HANDLER_SHALLOW: u8 = 0x44;
    pub const RUN_EFFECT_HANDLER_RETURN: u8 = 0x45;
    pub const END_EFFECT_HANDLER_RETURN: u8 = 0x46;
    pub const EFFECT_HANDLER_WITH_STATES: u8 = 0x47;
    pub const STATE_LOAD: u8 = 0x48;
    pub const STATE_STORE: u8 = 0x49;
    pub const EXTRACT_RESUME: u8 = 0x4A;
    pub const PERFORM: u8 = 0x4B;
    pub const END_EFFECT_HANDLER: u8 = 0x4C;
    pub const DELIVER_PENDING: u8 = 0x4D;
    pub const VALUES: u8 = 0x4E;
    pub const MV_BIND: u8 = 0x4F;
    pub const MV_LIST: u8 = 0x50;
    pub const NTH_VALUE: u8 = 0x51;
    pub const MV_COLLECT: u8 = 0x52;
    pub const MV_CALL: u8 = 0x53;
    pub const MV_SEAL: u8 = 0x54;
    pub const DOCUMENTATION_NAME: u8 = 0x55;
    pub const DOCUMENTATION_VALUE: u8 = 0x56;
    pub const SET_DOCUMENTATION_NAME: u8 = 0x57;
    pub const SET_DOCUMENTATION_VALUE: u8 = 0x58;
    pub const ATTACH_BINDING_DOC: u8 = 0x59;
    pub const ATTACH_VALUE_DOC: u8 = 0x5A;
    pub const ATTACH_NAME_DOC: u8 = 0x5B;
    pub const ATTACH_CLASS_DOC: u8 = 0x5C;
    pub const METHOD_DOC: u8 = 0x5D;
    pub const MODULE_DOC: u8 = 0x5E;
}

fn write_opt_usize(out: &mut Vec<u8>, v: Option<usize>) {
    match v {
        Some(n) => write_uleb128(out, (n as u64) + 1),
        None => write_uleb128(out, 0),
    }
}

fn read_opt_usize(cur: &mut Cursor<'_>, what: &'static str) -> Result<Option<usize>, EvalError> {
    let raw = cur.read_uleb128().map_err(zbw_err)?;
    if raw == 0 {
        Ok(None)
    } else {
        usize::try_from(raw - 1)
            .map(Some)
            .map_err(|_| EvalError::custom(format!("zbw2: {what} exceeds usize")))
    }
}

pub(super) fn encode_instruction<'a>(
    out: &mut Vec<u8>,
    instr: &'a Instruction,
    slots: &'a [GlobalSlot],
    interner: &mut StringInterner<'a>,
) -> Result<(), EvalError> {
    let slot_name = |slot_idx: u32| -> Result<&str, EvalError> {
        slots
            .get(slot_idx as usize)
            .map(|s| s.name.as_str())
            .ok_or_else(|| EvalError::custom(format!("zbw2: global slot {slot_idx} out of bounds")))
    };

    match instr {
        Instruction::Const(idx) => {
            out.push(op::CONST);
            write_uleb128(out, *idx as u64);
        }
        Instruction::Pop => out.push(op::POP),
        Instruction::Dup => out.push(op::DUP),
        Instruction::Local(idx) => {
            out.push(op::LOCAL);
            write_uleb128(out, *idx as u64);
        }
        Instruction::Capture(idx) => {
            out.push(op::CAPTURE);
            write_uleb128(out, *idx as u64);
        }
        Instruction::Store(idx) => {
            out.push(op::STORE);
            write_uleb128(out, *idx as u64);
        }
        Instruction::StoreCapture(idx) => {
            out.push(op::STORE_CAPTURE);
            write_uleb128(out, *idx as u64);
        }
        Instruction::SetLocal(idx) => {
            out.push(op::SET_LOCAL);
            write_uleb128(out, *idx as u64);
        }
        Instruction::Bind(idx) => {
            out.push(op::BIND);
            write_uleb128(out, *idx as u64);
        }
        Instruction::Declare(b) => {
            let (slot, name, outer) = b.as_ref();
            out.push(op::DECLARE);
            write_uleb128(out, *slot as u64);
            write_uleb128(out, interner.intern(name));
            match outer {
                Some(src) => {
                    out.push(1);
                    encode_binding_source(out, src, interner);
                }
                None => out.push(0),
            }
        }
        Instruction::Global(slot) => {
            out.push(op::GLOBAL);
            write_uleb128(out, interner.intern(slot_name(*slot)?));
        }
        Instruction::GlobalFn(slot) => {
            out.push(op::GLOBAL_FN);
            write_uleb128(out, interner.intern(slot_name(*slot)?));
        }
        Instruction::GlobalCall(slot) => {
            out.push(op::GLOBAL_CALL);
            write_uleb128(out, interner.intern(slot_name(*slot)?));
        }
        Instruction::HeadNotFunction(name) => {
            out.push(op::HEAD_NOT_FUNCTION);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::HeadNotFunctionBinding(b) => {
            let (src, name) = b.as_ref();
            out.push(op::HEAD_NOT_FUNCTION_BINDING);
            encode_binding_source(out, src, interner);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::SetGlobal(name) => {
            out.push(op::SET_GLOBAL);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::DefineBegin(name) => {
            out.push(op::DEFINE_BEGIN);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::DefineBeginLocal(b) => {
            let (slot, name) = b.as_ref();
            out.push(op::DEFINE_BEGIN_LOCAL);
            write_uleb128(out, *slot as u64);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::DefineIfUnboundBegin(b) => {
            let (name, target) = b.as_ref();
            out.push(op::DEFINE_IF_UNBOUND_BEGIN);
            write_uleb128(out, interner.intern(name));
            write_uleb128(out, *target as u64);
        }
        Instruction::Define(name) => {
            out.push(op::DEFINE);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::DefineFn(name) => {
            out.push(op::DEFINE_FN);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::DefineIfUnbound(name) => {
            out.push(op::DEFINE_IF_UNBOUND);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::DefineConstant(b) => {
            let (name, doc_idx) = b.as_ref();
            out.push(op::DEFINE_CONSTANT);
            write_uleb128(out, interner.intern(name));
            write_opt_usize(out, *doc_idx);
        }
        Instruction::DefineConstantLocal(b) => {
            let (slot, name) = b.as_ref();
            out.push(op::DEFINE_CONSTANT_LOCAL);
            write_uleb128(out, *slot as u64);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::HeadNotCallable => out.push(op::HEAD_NOT_CALLABLE),
        Instruction::Jump(target) => {
            out.push(op::JUMP);
            write_uleb128(out, *target as u64);
        }
        Instruction::JumpFalse(target) => {
            out.push(op::JUMP_FALSE);
            write_uleb128(out, *target as u64);
        }
        Instruction::JumpTrue(target) => {
            out.push(op::JUMP_TRUE);
            write_uleb128(out, *target as u64);
        }
        Instruction::Closure(idx) => {
            out.push(op::CLOSURE);
            write_uleb128(out, *idx as u64);
        }
        Instruction::Call(n) => {
            out.push(op::CALL);
            write_uleb128(out, *n as u64);
        }
        Instruction::TailCall(n) => {
            out.push(op::TAIL_CALL);
            write_uleb128(out, *n as u64);
        }
        Instruction::Return => out.push(op::RETURN),
        Instruction::CallCC(pc) => {
            out.push(op::CALL_CC);
            write_uleb128(out, *pc as u64);
        }
        Instruction::VectorN(n) => {
            out.push(op::VECTOR_N);
            write_uleb128(out, *n as u64);
        }
        Instruction::SetN(n) => {
            out.push(op::SET_N);
            write_uleb128(out, *n as u64);
        }
        Instruction::MapN(n) => {
            out.push(op::MAP_N);
            write_uleb128(out, *n as u64);
        }
        Instruction::QuasiConj(splice) => {
            out.push(op::QUASI_CONJ);
            out.push(u8::from(*splice));
        }
        Instruction::QuasiList => out.push(op::QUASI_LIST),
        Instruction::QuasiSet => out.push(op::QUASI_SET),
        Instruction::Handler(entries) => {
            out.push(op::HANDLER);
            write_uleb128(out, entries.len() as u64);
            for (sel, target, bind) in entries.iter() {
                match sel {
                    CatchSelector::Category(cat) => {
                        out.push(0);
                        write_uleb128(out, interner.intern(cat));
                    }
                    CatchSelector::Class => out.push(1),
                }
                write_uleb128(out, *target as u64);
                write_uleb128(out, interner.intern_opt(bind.as_deref()));
            }
        }
        Instruction::Unhandler => out.push(op::UNHANDLER),
        Instruction::ClearError => out.push(op::CLEAR_ERROR),
        Instruction::WithHandlers(n) => {
            out.push(op::WITH_HANDLERS);
            write_uleb128(out, *n as u64);
        }
        Instruction::EndWithHandlers => out.push(op::END_WITH_HANDLERS),
        Instruction::RestartCase(entries) => {
            out.push(op::RESTART_CASE);
            write_uleb128(out, entries.len() as u64);
            for (name, arity, target) in entries.iter() {
                write_uleb128(out, interner.intern(name));
                write_uleb128(out, *arity as u64);
                write_uleb128(out, *target as u64);
            }
        }
        Instruction::EndRestartCase => out.push(op::END_RESTART_CASE),
        Instruction::UnwindProtect(fns) => {
            out.push(op::UNWIND_PROTECT);
            write_uleb128(out, fns.len() as u64);
            for &fn_idx in fns.iter() {
                write_uleb128(out, fn_idx as u64);
            }
        }
        Instruction::EndUnwindProtect => out.push(op::END_UNWIND_PROTECT),
        Instruction::DynamicWind => out.push(op::DYNAMIC_WIND),
        Instruction::EndDynamicWind => out.push(op::END_DYNAMIC_WIND),
        Instruction::LayerBegin(layer_op) => {
            out.push(op::LAYER_BEGIN);
            out.push(layer_op.code());
        }
        Instruction::LayerEnd => out.push(op::LAYER_END),
        Instruction::WithExtent(cleanup, reentry) => {
            out.push(op::WITH_EXTENT);
            out.push(cleanup.code());
            out.push(reentry.code());
        }
        Instruction::Signal(n) => {
            out.push(op::SIGNAL);
            write_uleb128(out, *n as u64);
        }
        Instruction::InvokeRestart(n) => {
            out.push(op::INVOKE_RESTART);
            write_uleb128(out, *n as u64);
        }
        Instruction::FindRestart => out.push(op::FIND_RESTART),
        Instruction::ConditionQ => out.push(op::CONDITION_Q),
        Instruction::Metadata(op_name) => {
            out.push(op::METADATA);
            write_uleb128(out, interner.intern(op_name));
        }
        Instruction::Macro(name) => {
            out.push(op::MACRO);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::MacroRules(name) => {
            out.push(op::MACRO_RULES);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::Module => out.push(op::MODULE),
        Instruction::Method => out.push(op::METHOD),
        Instruction::Class(n) => {
            out.push(op::CLASS);
            write_uleb128(out, *n as u64);
        }
        Instruction::EffectHandler(n) => {
            out.push(op::EFFECT_HANDLER);
            write_uleb128(out, *n as u64);
        }
        Instruction::SetEffectHandlerReturn => out.push(op::SET_EFFECT_HANDLER_RETURN),
        Instruction::SetEffectHandlerElse => out.push(op::SET_EFFECT_HANDLER_ELSE),
        Instruction::SetEffectHandlerOnce(idx) => {
            out.push(op::SET_EFFECT_HANDLER_ONCE);
            write_uleb128(out, *idx as u64);
        }
        Instruction::SetEffectHandlerShallow => out.push(op::SET_EFFECT_HANDLER_SHALLOW),
        Instruction::RunEffectHandlerReturn => out.push(op::RUN_EFFECT_HANDLER_RETURN),
        Instruction::EndEffectHandlerReturn => out.push(op::END_EFFECT_HANDLER_RETURN),
        Instruction::EffectHandlerWithStates(b) => {
            let (clauses, states) = *b.as_ref();
            out.push(op::EFFECT_HANDLER_WITH_STATES);
            write_uleb128(out, clauses as u64);
            write_uleb128(out, states as u64);
        }
        Instruction::StateLoad(idx) => {
            out.push(op::STATE_LOAD);
            write_uleb128(out, *idx as u64);
        }
        Instruction::StateStore(idx) => {
            out.push(op::STATE_STORE);
            write_uleb128(out, *idx as u64);
        }
        Instruction::ExtractResume(b) => {
            let (cont_local, pairs) = b.as_ref();
            out.push(op::EXTRACT_RESUME);
            write_uleb128(out, *cont_local as u64);
            write_uleb128(out, pairs.len() as u64);
            for &(slot, local) in pairs {
                write_uleb128(out, slot as u64);
                write_uleb128(out, local as u64);
            }
        }
        Instruction::Perform(n) => {
            out.push(op::PERFORM);
            write_uleb128(out, *n as u64);
        }
        Instruction::EndEffectHandler => out.push(op::END_EFFECT_HANDLER),
        Instruction::DeliverPending => out.push(op::DELIVER_PENDING),
        Instruction::Values(n) => {
            out.push(op::VALUES);
            write_uleb128(out, *n as u64);
        }
        Instruction::MvBind(first, count) => {
            out.push(op::MV_BIND);
            write_uleb128(out, *first as u64);
            write_uleb128(out, *count as u64);
        }
        Instruction::MvList => out.push(op::MV_LIST),
        Instruction::NthValue => out.push(op::NTH_VALUE),
        Instruction::MvCollect(slot) => {
            out.push(op::MV_COLLECT);
            write_uleb128(out, *slot as u64);
        }
        Instruction::MvCall => out.push(op::MV_CALL),
        Instruction::MvSeal => out.push(op::MV_SEAL),
        Instruction::DocumentationName(name) => {
            out.push(op::DOCUMENTATION_NAME);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::DocumentationValue => out.push(op::DOCUMENTATION_VALUE),
        Instruction::SetDocumentationName(name) => {
            out.push(op::SET_DOCUMENTATION_NAME);
            write_uleb128(out, interner.intern(name));
        }
        Instruction::SetDocumentationValue => out.push(op::SET_DOCUMENTATION_VALUE),
        Instruction::AttachBindingDoc(b) => {
            let (name, doc_idx) = b.as_ref();
            out.push(op::ATTACH_BINDING_DOC);
            write_uleb128(out, interner.intern(name));
            write_uleb128(out, *doc_idx as u64);
        }
        Instruction::AttachValueDoc(doc_idx) => {
            out.push(op::ATTACH_VALUE_DOC);
            write_uleb128(out, *doc_idx as u64);
        }
        Instruction::AttachNameDoc(b) => {
            let (name, doc_idx) = b.as_ref();
            out.push(op::ATTACH_NAME_DOC);
            write_uleb128(out, interner.intern(name));
            write_uleb128(out, *doc_idx as u64);
        }
        Instruction::AttachClassDoc(b) => {
            let (class_doc, slot_docs) = b.as_ref();
            out.push(op::ATTACH_CLASS_DOC);
            write_opt_usize(out, *class_doc);
            write_uleb128(out, slot_docs.len() as u64);
            for &sd in slot_docs {
                write_opt_usize(out, sd);
            }
        }
        Instruction::MethodDoc(doc_idx) => {
            out.push(op::METHOD_DOC);
            write_uleb128(out, *doc_idx as u64);
        }
        Instruction::ModuleDoc(doc_idx) => {
            out.push(op::MODULE_DOC);
            write_uleb128(out, *doc_idx as u64);
        }
    }
    Ok(())
}

pub(super) fn decode_instruction(
    cur: &mut Cursor<'_>,
    pool: &StringPoolView<'_>,
    slots: &mut Vec<GlobalSlot>,
    limits: &DecodeLimits,
) -> Result<Instruction, EvalError> {
    let opcode = cur.read_u8().map_err(zbw_err)?;
    Ok(match opcode {
        op::CONST => Instruction::Const(read_usize(cur, "const index")?),
        op::POP => Instruction::Pop,
        op::DUP => Instruction::Dup,
        op::LOCAL => Instruction::Local(read_usize(cur, "local index")?),
        op::CAPTURE => Instruction::Capture(read_usize(cur, "capture index")?),
        op::STORE => Instruction::Store(read_usize(cur, "store index")?),
        op::STORE_CAPTURE => Instruction::StoreCapture(read_usize(cur, "store capture index")?),
        op::SET_LOCAL => Instruction::SetLocal(read_usize(cur, "set local index")?),
        op::BIND => Instruction::Bind(read_usize(cur, "bind index")?),
        op::DECLARE => {
            let slot = read_usize(cur, "declare slot")?;
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            let name = pool_str(pool, sid)?.to_owned();
            let has_outer = cur.read_u8().map_err(zbw_err)?;
            let outer = match has_outer {
                0 => None,
                1 => Some(decode_binding_source(cur, pool)?),
                other => {
                    return Err(EvalError::custom(format!(
                        "zbw2: invalid declare outer flag {other}"
                    )));
                }
            };
            Instruction::Declare(Box::new((slot, name, outer)))
        }
        op::GLOBAL => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            let name = pool_str(pool, sid)?;
            Instruction::Global(alloc_global_slot(slots, name, SlotNs::Value)?)
        }
        op::GLOBAL_FN => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            let name = pool_str(pool, sid)?;
            Instruction::GlobalFn(alloc_global_slot(slots, name, SlotNs::Fn)?)
        }
        op::GLOBAL_CALL => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            let name = pool_str(pool, sid)?;
            Instruction::GlobalCall(alloc_global_slot(slots, name, SlotNs::Call)?)
        }
        op::HEAD_NOT_FUNCTION => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::HeadNotFunction(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::HEAD_NOT_FUNCTION_BINDING => {
            let src = decode_binding_source(cur, pool)?;
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::HeadNotFunctionBinding(Box::new((src, pool_str(pool, sid)?.to_owned())))
        }
        op::SET_GLOBAL => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::SetGlobal(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::DEFINE_BEGIN => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::DefineBegin(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::DEFINE_BEGIN_LOCAL => {
            let slot = read_usize(cur, "define-begin-local slot")?;
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::DefineBeginLocal(Box::new((slot, pool_str(pool, sid)?.to_owned())))
        }
        op::DEFINE_IF_UNBOUND_BEGIN => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            let target = read_usize(cur, "define-if-unbound-begin target")?;
            Instruction::DefineIfUnboundBegin(Box::new((pool_str(pool, sid)?.to_owned(), target)))
        }
        op::DEFINE => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::Define(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::DEFINE_FN => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::DefineFn(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::DEFINE_IF_UNBOUND => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::DefineIfUnbound(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::DEFINE_CONSTANT => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            let doc_idx = read_opt_usize(cur, "define-constant doc index")?;
            Instruction::DefineConstant(Box::new((pool_str(pool, sid)?.to_owned(), doc_idx)))
        }
        op::DEFINE_CONSTANT_LOCAL => {
            let slot = read_usize(cur, "define-constant-local slot")?;
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::DefineConstantLocal(Box::new((slot, pool_str(pool, sid)?.to_owned())))
        }
        op::HEAD_NOT_CALLABLE => Instruction::HeadNotCallable,
        op::JUMP => Instruction::Jump(read_usize(cur, "jump target")?),
        op::JUMP_FALSE => Instruction::JumpFalse(read_usize(cur, "jump-false target")?),
        op::JUMP_TRUE => Instruction::JumpTrue(read_usize(cur, "jump-true target")?),
        op::CLOSURE => Instruction::Closure(read_usize(cur, "closure fn index")?),
        op::CALL => Instruction::Call(read_usize(cur, "call arity")?),
        op::TAIL_CALL => Instruction::TailCall(read_usize(cur, "tail-call arity")?),
        op::RETURN => Instruction::Return,
        op::CALL_CC => Instruction::CallCC(read_usize(cur, "call-cc resume pc")?),
        op::VECTOR_N => Instruction::VectorN(read_usize(cur, "vector-n")?),
        op::SET_N => Instruction::SetN(read_usize(cur, "set-n")?),
        op::MAP_N => Instruction::MapN(read_usize(cur, "map-n")?),
        op::QUASI_CONJ => {
            let flag = cur.read_u8().map_err(zbw_err)?;
            match flag {
                0 => Instruction::QuasiConj(false),
                1 => Instruction::QuasiConj(true),
                other => {
                    return Err(EvalError::custom(format!(
                        "zbw2: invalid quasi-conj flag {other}"
                    )));
                }
            }
        }
        op::QUASI_LIST => Instruction::QuasiList,
        op::QUASI_SET => Instruction::QuasiSet,
        op::HANDLER => {
            let count = read_usize(cur, "handler entry count")?;
            cur.checked_count(count, limits.max_instructions, 3, "handler entries")
                .map_err(zbw_err)?;
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let sel = match cur.read_u8().map_err(zbw_err)? {
                    0 => {
                        let sid = cur.read_uleb128().map_err(zbw_err)?;
                        CatchSelector::Category(pool_str(pool, sid)?.to_owned())
                    }
                    1 => CatchSelector::Class,
                    other => {
                        return Err(EvalError::custom(format!(
                            "zbw2: invalid catch selector tag {other}"
                        )));
                    }
                };
                let target = read_usize(cur, "handler target")?;
                let bind_raw = cur.read_uleb128().map_err(zbw_err)?;
                let bind = pool_opt_str(pool, bind_raw)?.map(str::to_owned);
                entries.push((sel, target, bind));
            }
            Instruction::Handler(Box::new(entries))
        }
        op::UNHANDLER => Instruction::Unhandler,
        op::CLEAR_ERROR => Instruction::ClearError,
        op::WITH_HANDLERS => Instruction::WithHandlers(read_usize(cur, "with-handlers count")?),
        op::END_WITH_HANDLERS => Instruction::EndWithHandlers,
        op::RESTART_CASE => {
            let count = read_usize(cur, "restart-case count")?;
            cur.checked_count(count, limits.max_instructions, 3, "restart-case entries")
                .map_err(zbw_err)?;
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let sid = cur.read_uleb128().map_err(zbw_err)?;
                let name = pool_str(pool, sid)?.to_owned();
                let arity = read_usize(cur, "restart arity")?;
                let target = read_usize(cur, "restart target")?;
                entries.push((name, arity, target));
            }
            Instruction::RestartCase(Box::new(entries))
        }
        op::END_RESTART_CASE => Instruction::EndRestartCase,
        op::UNWIND_PROTECT => {
            let count = read_usize(cur, "unwind-protect count")?;
            cur.checked_count(count, limits.max_functions, 1, "unwind-protect cleanups")
                .map_err(zbw_err)?;
            let mut fns = Vec::with_capacity(count);
            for _ in 0..count {
                fns.push(read_usize(cur, "unwind-protect fn index")?);
            }
            Instruction::UnwindProtect(Box::new(fns))
        }
        op::END_UNWIND_PROTECT => Instruction::EndUnwindProtect,
        op::DYNAMIC_WIND => Instruction::DynamicWind,
        op::END_DYNAMIC_WIND => Instruction::EndDynamicWind,
        op::LAYER_BEGIN => {
            let code = cur.read_u8().map_err(zbw_err)?;
            let layer_op = LayerOp::from_code(code).ok_or_else(|| {
                EvalError::custom(format!("zbw2: invalid layer-begin code {code}"))
            })?;
            Instruction::LayerBegin(layer_op)
        }
        op::LAYER_END => Instruction::LayerEnd,
        op::WITH_EXTENT => {
            let cleanup_code = cur.read_u8().map_err(zbw_err)?;
            let reentry_code = cur.read_u8().map_err(zbw_err)?;
            let cleanup = ExtentCleanup::from_code(cleanup_code).ok_or_else(|| {
                EvalError::custom(format!("zbw2: invalid extent cleanup code {cleanup_code}"))
            })?;
            let reentry = ExtentReentry::from_code(reentry_code).ok_or_else(|| {
                EvalError::custom(format!("zbw2: invalid extent reentry code {reentry_code}"))
            })?;
            Instruction::WithExtent(cleanup, reentry)
        }
        op::SIGNAL => Instruction::Signal(read_usize(cur, "signal arity")?),
        op::INVOKE_RESTART => Instruction::InvokeRestart(read_usize(cur, "invoke-restart arity")?),
        op::FIND_RESTART => Instruction::FindRestart,
        op::CONDITION_Q => Instruction::ConditionQ,
        op::METADATA => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::Metadata(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::MACRO => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::Macro(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::MACRO_RULES => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::MacroRules(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::MODULE => Instruction::Module,
        op::METHOD => Instruction::Method,
        op::CLASS => Instruction::Class(read_usize(cur, "class predicate count")?),
        op::EFFECT_HANDLER => Instruction::EffectHandler(read_usize(cur, "effect-handler count")?),
        op::SET_EFFECT_HANDLER_RETURN => Instruction::SetEffectHandlerReturn,
        op::SET_EFFECT_HANDLER_ELSE => Instruction::SetEffectHandlerElse,
        op::SET_EFFECT_HANDLER_ONCE => {
            Instruction::SetEffectHandlerOnce(read_usize(cur, "effect-handler once idx")?)
        }
        op::SET_EFFECT_HANDLER_SHALLOW => Instruction::SetEffectHandlerShallow,
        op::RUN_EFFECT_HANDLER_RETURN => Instruction::RunEffectHandlerReturn,
        op::END_EFFECT_HANDLER_RETURN => Instruction::EndEffectHandlerReturn,
        op::EFFECT_HANDLER_WITH_STATES => {
            let clauses = read_usize(cur, "effect-handler clauses")?;
            let states = read_usize(cur, "effect-handler states")?;
            Instruction::EffectHandlerWithStates(Box::new((clauses, states)))
        }
        op::STATE_LOAD => Instruction::StateLoad(read_usize(cur, "state-load local")?),
        op::STATE_STORE => Instruction::StateStore(read_usize(cur, "state-store local")?),
        op::EXTRACT_RESUME => {
            let cont_local = read_usize(cur, "extract-resume cont local")?;
            let count = read_usize(cur, "extract-resume pair count")?;
            cur.checked_count(count, limits.max_instructions, 2, "extract-resume pairs")
                .map_err(zbw_err)?;
            let mut pairs = Vec::with_capacity(count);
            for _ in 0..count {
                let slot = read_u32(cur, "extract-resume slot")?;
                let local = read_usize(cur, "extract-resume local")?;
                pairs.push((slot, local));
            }
            Instruction::ExtractResume(Box::new((cont_local, pairs)))
        }
        op::PERFORM => Instruction::Perform(read_usize(cur, "perform arity")?),
        op::END_EFFECT_HANDLER => Instruction::EndEffectHandler,
        op::DELIVER_PENDING => Instruction::DeliverPending,
        op::VALUES => Instruction::Values(read_u32(cur, "values count")?),
        op::MV_BIND => {
            let first = read_u32(cur, "mv-bind first")?;
            let count = read_u32(cur, "mv-bind count")?;
            Instruction::MvBind(first, count)
        }
        op::MV_LIST => Instruction::MvList,
        op::NTH_VALUE => Instruction::NthValue,
        op::MV_COLLECT => Instruction::MvCollect(read_usize(cur, "mv-collect slot")?),
        op::MV_CALL => Instruction::MvCall,
        op::MV_SEAL => Instruction::MvSeal,
        op::DOCUMENTATION_NAME => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::DocumentationName(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::DOCUMENTATION_VALUE => Instruction::DocumentationValue,
        op::SET_DOCUMENTATION_NAME => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            Instruction::SetDocumentationName(Box::new(pool_str(pool, sid)?.to_owned()))
        }
        op::SET_DOCUMENTATION_VALUE => Instruction::SetDocumentationValue,
        op::ATTACH_BINDING_DOC => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            let doc_idx = read_usize(cur, "attach-binding-doc index")?;
            Instruction::AttachBindingDoc(Box::new((pool_str(pool, sid)?.to_owned(), doc_idx)))
        }
        op::ATTACH_VALUE_DOC => {
            Instruction::AttachValueDoc(read_usize(cur, "attach-value-doc index")?)
        }
        op::ATTACH_NAME_DOC => {
            let sid = cur.read_uleb128().map_err(zbw_err)?;
            let doc_idx = read_usize(cur, "attach-name-doc index")?;
            Instruction::AttachNameDoc(Box::new((pool_str(pool, sid)?.to_owned(), doc_idx)))
        }
        op::ATTACH_CLASS_DOC => {
            let class_doc = read_opt_usize(cur, "attach-class-doc index")?;
            let count = read_usize(cur, "attach-class-doc slot count")?;
            cur.checked_count(count, limits.max_constants, 1, "attach-class-doc slots")
                .map_err(zbw_err)?;
            let mut slot_docs = Vec::with_capacity(count);
            for _ in 0..count {
                slot_docs.push(read_opt_usize(cur, "attach-class-doc slot index")?);
            }
            Instruction::AttachClassDoc(Box::new((class_doc, slot_docs)))
        }
        op::METHOD_DOC => Instruction::MethodDoc(read_usize(cur, "method-doc index")?),
        op::MODULE_DOC => Instruction::ModuleDoc(read_usize(cur, "module-doc index")?),
        other => {
            return Err(EvalError::custom(format!(
                "zbw2: unknown bytecode opcode 0x{other:02x}"
            )));
        }
    })
}
