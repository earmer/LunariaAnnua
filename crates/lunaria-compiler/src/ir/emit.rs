//! Lowering from register-allocated flat SSA IR to 32-bit fixed-width Lunaria bytecode.

use std::collections::HashMap;

use lunaria_syntax::BinOp;
use lunaria_vm::{DebugInfo, Instruction, Opcode};

use super::regalloc::RegAllocResult;
use super::{BlockId, CmpOp, InstOp, IrFunc, Terminator, ValId};
use crate::checker::FnId;

/// Context provided by `Codegen` to emit an `IrFunc` into the shared code/constant pools.
pub struct EmitContext<'a> {
    pub code: &'a mut Vec<Instruction>,
    pub constants: &'a mut Vec<u64>,
    pub const_map: &'a mut HashMap<u64, u16>,
    pub fn_vm_index: &'a HashMap<FnId, usize>,
    pub host_imports: &'a mut Vec<String>,
    pub host_import_map: &'a mut HashMap<String, u16>,
    pub debug: Option<&'a mut DebugInfo>,
}

impl<'a> EmitContext<'a> {
    fn intern_host_import(&mut self, name: &str) -> Result<u16, String> {
        if let Some(&idx) = self.host_import_map.get(name) {
            return Ok(idx);
        }
        let idx = u16::try_from(self.host_imports.len())
            .map_err(|_| "host import table overflow (> 65535 imports)".to_string())?;
        self.host_imports.push(name.to_string());
        self.host_import_map.insert(name.to_string(), idx);
        Ok(idx)
    }
    fn intern_const(&mut self, bits: u64) -> Result<u16, String> {
        if let Some(&idx) = self.const_map.get(&bits) {
            return Ok(idx);
        }
        let idx = u16::try_from(self.constants.len())
            .map_err(|_| "constant pool overflow (> 65535 constants)".to_string())?;
        self.constants.push(bits);
        self.const_map.insert(bits, idx);
        Ok(idx)
    }

    fn intern_string(&mut self, value: &str) -> Result<u16, String> {
        let index = u16::try_from(self.constants.len())
            .map_err(|_| "constant pool overflow (> 65535 constants)".to_string())?;
        self.constants.push(value.len() as u64);
        for chunk in value.as_bytes().chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.constants.push(u64::from_le_bytes(word));
        }
        Ok(index)
    }

    fn emit(&mut self, insn: Instruction) -> usize {
        let pc = self.code.len();
        self.code.push(insn);
        pc
    }

    fn abc(&mut self, op: Opcode, a: u8, b: u8, c: u8) -> usize {
        self.emit(Instruction::abc(op, a, b, c))
    }

    fn emit_int(&mut self, dst: u8, v: i64) -> Result<(), String> {
        if let Ok(imm) = i16::try_from(v) {
            self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, imm));
        } else {
            let c = self.intern_const(v as u64)?;
            self.emit(Instruction::ad(Opcode::LoadConst, dst, c));
        }
        Ok(())
    }
}

fn emit_alloc_with_masks(
    ctx: &mut EmitContext<'_>,
    op: Opcode,
    dst: u8,
    arg_b: u8,
    arc_mask: u64,
    str_mask: u64,
) -> Result<(), String> {
    if arc_mask == 0 && str_mask == 0 {
        ctx.abc(op, dst, arg_b, 0);
        return Ok(());
    }
    let intern_opt = |ctx: &mut EmitContext<'_>, mask: u64| -> Result<u16, String> {
        if mask == 0 {
            return Ok(u16::MAX);
        }
        let idx = ctx.intern_const(mask)?;
        if idx == u16::MAX {
            return Err("constant pool overflow (> 65534 constants)".to_string());
        }
        Ok(idx)
    };
    let aci = intern_opt(ctx, arc_mask)?;
    let sci = intern_opt(ctx, str_mask)?;
    ctx.abc(op, dst, arg_b, 1);
    ctx.emit(Instruction(u32::from(aci) | (u32::from(sci) << 16)));
    Ok(())
}

enum PatchKind {
    JmpE {
        pc: usize,
        target: BlockId,
    },
    JmpIfNotAd {
        pc: usize,
        cond: u8,
        target: BlockId,
    },
}

struct FrameLayout {
    base: u8,
    cursor: u8,
    max_frame: u8,
}

impl FrameLayout {
    fn new(base: u8) -> Self {
        Self {
            base,
            cursor: base,
            max_frame: base,
        }
    }

    fn reset(&mut self) {
        self.cursor = self.base;
    }

    fn alloc_temp(&mut self, n: u8) -> Result<u8, String> {
        let start = self.cursor;
        let end = start
            .checked_add(n)
            .ok_or_else(|| "register overflow: temporary slots exceed 255 registers".to_string())?;
        self.cursor = end;
        if end > self.max_frame {
            self.max_frame = end;
        }
        Ok(start)
    }
}

/// Emits 32-bit bytecode for `func` using `ra`, returning `max_stack_size`.
pub fn emit_function(
    ctx: &mut EmitContext<'_>,
    func: &IrFunc,
    ra: &RegAllocResult,
) -> Result<u8, String> {
    let reg = |v: ValId| ra.val_regs[v.0 as usize];
    let mut block_pcs = vec![0usize; func.blocks.len()];
    let mut patches: Vec<PatchKind> = Vec::new();
    let mut frame = FrameLayout::new(ra.max_stack_size);

    for (rpo_pos, &bb) in ra.rpo.iter().enumerate() {
        block_pcs[bb.0 as usize] = ctx.code.len();
        let next_bb = ra.rpo.get(rpo_pos + 1).copied();
        let block = &func.blocks[bb.0 as usize];

        for &iid in &block.insts {
            frame.reset();
            let inst = &func.insts[iid.0 as usize];
            if !matches!(inst.op, InstOp::Nop)
                && let (Some(dbg), Some((file_id, line))) = (
                    ctx.debug.as_deref_mut(),
                    func.inst_locs.get(iid.0 as usize).copied().flatten(),
                )
            {
                let pc_u32 = u32::try_from(ctx.code.len())
                    .map_err(|_| "bytecode length exceeds u32::MAX".to_string())?;
                dbg.push_line(pc_u32, file_id, line);
            }
            let dst = inst.result.map(reg).unwrap_or(0);
            match &inst.op {
                InstOp::Nop => {}
                InstOp::ConstI64(v) => ctx.emit_int(dst, *v)?,
                InstOp::ConstF64(bits) => {
                    let c = ctx.intern_const(*bits)?;
                    ctx.emit(Instruction::ad(Opcode::LoadConst, dst, c));
                }
                InstOp::ConstBool(b) => {
                    ctx.emit(Instruction::ad_signed(Opcode::LoadImm, dst, i16::from(*b)));
                }
                InstOp::Copy(v) => {
                    if func.val_types[v.0 as usize].slots() > 0 {
                        let s = reg(*v);
                        if dst != s {
                            ctx.abc(Opcode::Mov, dst, s, 0);
                        }
                    }
                }
                InstOp::AddI64Imm {
                    lhs,
                    imm,
                } => {
                    ctx.emit(Instruction::abc(Opcode::AddI64Imm, dst, reg(*lhs), *imm as u8));
                }
                InstOp::BinOp {
                    op,
                    lhs,
                    rhs,
                    is_float,
                    is_unsigned,
                } => {
                    let opc = bin_opcode(*op, *is_float, *is_unsigned)?;
                    ctx.emit(Instruction::abc(opc, dst, reg(*lhs), reg(*rhs)));
                }
                InstOp::Neg {
                    val,
                    is_float,
                } => {
                    let tmp = frame.alloc_temp(1)?;
                    if *is_float {
                        ctx.emit_int(tmp, i64::MIN)?;
                        ctx.abc(Opcode::BitXor, dst, tmp, reg(*val));
                    } else {
                        ctx.emit(Instruction::ad_signed(Opcode::LoadImm, tmp, 0));
                        ctx.abc(Opcode::SubI64, dst, tmp, reg(*val));
                    }
                }
                InstOp::BitNot(v) => {
                    let tmp = frame.alloc_temp(1)?;
                    ctx.emit(Instruction::ad_signed(Opcode::LoadImm, tmp, -1));
                    ctx.emit(Instruction::abc(Opcode::BitXor, dst, reg(*v), tmp));
                }
                InstOp::Not(v) => {
                    let tmp = frame.alloc_temp(1)?;
                    ctx.emit(Instruction::ad_signed(Opcode::LoadImm, tmp, 0));
                    ctx.emit(Instruction::abc(Opcode::CmpEq, dst, reg(*v), tmp));
                }
                InstOp::Cast {
                    val,
                    kind,
                } => {
                    ctx.emit(Instruction::abc(Opcode::Cast, dst, reg(*val), *kind));
                }
                InstOp::Cmp {
                    op,
                    lhs,
                    rhs,
                } => {
                    emit_cmp(ctx, dst, *op, reg(*lhs), reg(*rhs), &mut frame)?;
                }
                InstOp::ArrayNew {
                    elem_slots,
                    arc_mask,
                    str_mask,
                } => {
                    emit_alloc_with_masks(
                        ctx,
                        Opcode::ArrayNew,
                        dst,
                        *elem_slots,
                        *arc_mask,
                        *str_mask,
                    )?;
                }
                InstOp::ArrayLen {
                    arr,
                    slice_meta,
                } => {
                    if let Some(meta) = slice_meta {
                        let tmp = frame.alloc_temp(2)?;
                        ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(*arr), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(*meta), 0));
                        ctx.abc(Opcode::ArrayLen, dst, tmp, 1);
                    } else {
                        ctx.emit(Instruction::abc(Opcode::ArrayLen, dst, reg(*arr), 0));
                    }
                }
                InstOp::ArrayLoad {
                    arr,
                    slice_meta,
                    idx,
                    offset,
                    extra_dsts,
                } => {
                    let width = u8::try_from(1 + extra_dsts.len())
                        .map_err(|_| "ArrayLoad width exceeds u8::MAX".to_string())?;
                    let obj_reg = if let Some(meta) = slice_meta {
                        let s = frame.alloc_temp(2)?;
                        ctx.emit(Instruction::abc(Opcode::Mov, s, reg(*arr), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, s + 1, reg(*meta), 0));
                        s
                    } else {
                        reg(*arr)
                    };
                    let out_base = frame.alloc_temp(width)?;
                    ctx.abc(Opcode::ArrayLoad, out_base, obj_reg, reg(*idx));
                    ctx.abc(Opcode::Nop, width, *offset, u8::from(slice_meta.is_some()));
                    ctx.abc(Opcode::Mov, dst, out_base, 0);
                    for (i, &ed) in extra_dsts.iter().enumerate() {
                        ctx.emit(Instruction::abc(Opcode::Mov, reg(ed), out_base + 1 + i as u8, 0));
                    }
                }
                InstOp::ArrayStore {
                    arr,
                    slice_meta,
                    idx,
                    offset,
                    vals,
                } => {
                    let width = u8::try_from(vals.len())
                        .map_err(|_| "ArrayStore width exceeds u8::MAX".to_string())?;
                    let obj_reg = if let Some(meta) = slice_meta {
                        let s = frame.alloc_temp(2)?;
                        ctx.emit(Instruction::abc(Opcode::Mov, s, reg(*arr), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, s + 1, reg(*meta), 0));
                        s
                    } else {
                        reg(*arr)
                    };
                    let val_base = frame.alloc_temp(width)?;
                    for (i, &v) in vals.iter().enumerate() {
                        ctx.emit(Instruction::abc(Opcode::Mov, val_base + i as u8, reg(v), 0));
                    }
                    ctx.abc(Opcode::ArrayStore, val_base, obj_reg, reg(*idx));
                    ctx.abc(Opcode::Nop, width, *offset, u8::from(slice_meta.is_some()));
                }
                InstOp::ArraySlice {
                    arr,
                    slice_meta,
                    lo,
                    hi,
                    flags,
                    out_meta,
                } => {
                    let obj_reg = if let Some(meta) = slice_meta {
                        let tmp = frame.alloc_temp(2)?;
                        ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(*arr), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(*meta), 0));
                        tmp
                    } else {
                        reg(*arr)
                    };
                    let bounds_reg = if let (Some(l), Some(h)) = (lo, hi) {
                        let b_base = frame.alloc_temp(2)?;
                        ctx.emit(Instruction::abc(Opcode::Mov, b_base, reg(*l), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, b_base + 1, reg(*h), 0));
                        b_base
                    } else {
                        0
                    };
                    let out_base = frame.alloc_temp(2)?;
                    ctx.abc(Opcode::ArraySlice, out_base, obj_reg, bounds_reg);
                    ctx.abc(Opcode::Nop, *flags, 0, 0);
                    ctx.abc(Opcode::Mov, dst, out_base, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*out_meta), out_base + 1, 0));
                }
                InstOp::MapNew {
                    val_slots,
                    key_kind,
                } => {
                    ctx.abc(Opcode::MapNew, dst, *val_slots, *key_kind);
                }
                InstOp::MapInsert {
                    map,
                    key,
                    val,
                } => {
                    ctx.emit(Instruction::abc(Opcode::MapInsert, reg(*map), reg(*key), reg(*val)));
                }
                InstOp::MapGet {
                    map,
                    key,
                    found_val,
                } => {
                    let pair = frame.alloc_temp(2)?;
                    ctx.emit(Instruction::abc(Opcode::MapGet, pair, reg(*map), reg(*key)));
                    ctx.abc(Opcode::Mov, dst, pair, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*found_val), pair + 1, 0));
                }
                InstOp::MapFind {
                    map,
                    key_vals,
                    is_str,
                } => {
                    let kw = u8::try_from(key_vals.len())
                        .map_err(|_| "MapFind key width exceeds u8::MAX".to_string())?;
                    let k_base = frame.alloc_temp(kw)?;
                    for (i, &kv) in key_vals.iter().enumerate() {
                        ctx.emit(Instruction::abc(Opcode::Mov, k_base + i as u8, reg(kv), 0));
                    }
                    ctx.emit(Instruction::abc(Opcode::MapFind, dst, reg(*map), k_base));
                    ctx.emit(Instruction::abc(Opcode::Nop, u8::from(*is_str), 0, 0));
                }
                InstOp::MapNext {
                    map,
                    cursor,
                } => {
                    ctx.abc(Opcode::MapNext, dst, reg(*map), reg(*cursor));
                }
                InstOp::LoadStr {
                    text,
                    len_val,
                } => {
                    let c = ctx.intern_string(text)?;
                    let pair = frame.alloc_temp(2)?;
                    ctx.emit(Instruction::ad(Opcode::LoadStr, pair, c));
                    ctx.abc(Opcode::Mov, dst, pair, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*len_val), pair + 1, 0));
                }
                InstOp::CmpEqStr {
                    lhs,
                    rhs,
                } => {
                    let tmp = frame.alloc_temp(4)?;
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(lhs[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(lhs[1]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 2, reg(rhs[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 3, reg(rhs[1]), 0));
                    ctx.abc(Opcode::CmpEqStr, dst, tmp, tmp + 2);
                }
                InstOp::StrRetain(s) => {
                    let tmp = frame.alloc_temp(2)?;
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(s[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(s[1]), 0));
                    ctx.abc(Opcode::StrRetain, tmp, 0, 0);
                }
                InstOp::StrRelease(s) => {
                    let tmp = frame.alloc_temp(2)?;
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(s[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(s[1]), 0));
                    ctx.abc(Opcode::StrRelease, tmp, 0, 0);
                }
                InstOp::StrLen {
                    src,
                } => {
                    let tmp = frame.alloc_temp(2)?;
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(src[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(src[1]), 0));
                    ctx.abc(Opcode::StrLen, dst, tmp, 0);
                }
                InstOp::StrConcat {
                    lhs,
                    rhs,
                    hi_val,
                } => {
                    let tmp = frame.alloc_temp(6)?;
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(lhs[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(lhs[1]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 2, reg(rhs[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 3, reg(rhs[1]), 0));
                    ctx.abc(Opcode::StrConcat, tmp + 4, tmp, tmp + 2);
                    ctx.abc(Opcode::Mov, dst, tmp + 4, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*hi_val), tmp + 5, 0));
                }
                InstOp::StrSlice {
                    src,
                    start,
                    end,
                    hi_val,
                } => {
                    let tmp = frame.alloc_temp(6)?;
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(src[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(src[1]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 2, reg(*start), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 3, reg(*end), 0));
                    ctx.abc(Opcode::StrSlice, tmp + 4, tmp, tmp + 2);
                    ctx.abc(Opcode::Mov, dst, tmp + 4, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*hi_val), tmp + 5, 0));
                }
                InstOp::ArrGet1 {
                    arr,
                    idx,
                } => {
                    ctx.emit(Instruction::abc(Opcode::ArrGet1, dst, reg(*arr), reg(*idx)));
                }
                InstOp::ArrSet1 {
                    arr,
                    idx,
                    val,
                } => {
                    ctx.emit(Instruction::abc(Opcode::ArrSet1, reg(*val), reg(*arr), reg(*idx)));
                }
                InstOp::ArcAlloc {
                    size_bytes,
                    arc_mask,
                    str_mask,
                } => {
                    let s_reg = frame.alloc_temp(1)?;
                    ctx.emit_int(s_reg, i64::from(*size_bytes))?;
                    emit_alloc_with_masks(ctx, Opcode::ArcAlloc, dst, s_reg, *arc_mask, *str_mask)?;
                }
                InstOp::LoadField {
                    obj,
                    slot_off,
                } => {
                    ctx.emit(Instruction::abc(Opcode::LoadField, dst, reg(*obj), *slot_off));
                }
                InstOp::StoreField {
                    obj,
                    slot_off,
                    val,
                } => {
                    ctx.emit(Instruction::abc(Opcode::StoreField, reg(*val), reg(*obj), *slot_off));
                }
                InstOp::Call {
                    callee,
                    args,
                    extra_rets,
                    ..
                } => {
                    let n_args = u8::try_from(args.len())
                        .map_err(|_| "call arguments exceed 255 registers".to_string())?;
                    let arg_base = frame.alloc_temp(n_args)?;
                    for (i, &a) in args.iter().enumerate() {
                        let d = arg_base + i as u8;
                        let s = reg(a);
                        if d != s {
                            ctx.abc(Opcode::Mov, d, s, 0);
                        }
                    }
                    let call_dst = match inst.result {
                        Some(r) if func.val_types[r.0 as usize].slots() > 0 => reg(r),
                        _ => frame.alloc_temp(1)?,
                    };
                    let vm_idx = u8::try_from(ctx.fn_vm_index[callee])
                        .map_err(|_| "function index exceeds u8::MAX".to_string())?;
                    ctx.abc(Opcode::Call, arg_base, vm_idx, call_dst);
                    for &er in extra_rets {
                        ctx.abc(Opcode::CtxPop, reg(er), 0, 0);
                    }
                }
                InstOp::CallHost {
                    name,
                    args,
                    extra_ret,
                } => {
                    let ret_slots = if extra_ret.is_some() {
                        2
                    } else {
                        1
                    };
                    let slots = u8::try_from(args.len().max(ret_slots))
                        .map_err(|_| "host call arguments exceed 255 registers".to_string())?;
                    let arg_base = frame.alloc_temp(slots)?;
                    for (i, &a) in args.iter().enumerate() {
                        let d = arg_base + i as u8;
                        let s = reg(a);
                        if d != s {
                            ctx.abc(Opcode::Mov, d, s, 0);
                        }
                    }
                    let hid = ctx.intern_host_import(name)?;
                    ctx.emit(Instruction::ad(Opcode::CallHost, arg_base, hid));
                    if inst.result.is_some_and(|r| func.val_types[r.0 as usize].slots() > 0)
                        && dst != arg_base
                    {
                        ctx.abc(Opcode::Mov, dst, arg_base, 0);
                    }
                    if let Some(er) = extra_ret {
                        let er_reg = reg(*er);
                        if er_reg != arg_base + 1 {
                            ctx.abc(Opcode::Mov, er_reg, arg_base + 1, 0);
                        }
                    }
                }
                InstOp::Retain(v) => {
                    ctx.emit(Instruction::abc(Opcode::Retain, reg(*v), 0, 0));
                }
                InstOp::Release(v) => {
                    ctx.emit(Instruction::abc(Opcode::Release, reg(*v), 0, 0));
                }
                InstOp::ArrayPush {
                    arr,
                    vals,
                } => {
                    let w = u8::try_from(vals.len())
                        .map_err(|_| "ArrayPush element width exceeds u8::MAX".to_string())?;
                    let base = frame.alloc_temp(w)?;
                    for (i, &v) in vals.iter().enumerate() {
                        ctx.emit(Instruction::abc(Opcode::Mov, base + i as u8, reg(v), 0));
                    }
                    ctx.emit(Instruction::abc(Opcode::ArrayPush, reg(*arr), base, w));
                }
                InstOp::StructInit {
                    ..
                }
                | InstOp::FieldGet {
                    ..
                }
                | InstOp::FieldSet {
                    ..
                } => {
                    return Err("un-scalarized struct op reached IR emitter".into());
                }
            }
        }

        // Emit terminator.
        frame.reset();
        match &block.term {
            Terminator::Jump {
                target,
                args,
            } => {
                emit_block_arg_moves(
                    ctx,
                    func,
                    &func.blocks[target.0 as usize].params,
                    args,
                    &reg,
                    &mut frame,
                )?;
                if next_bb != Some(*target) {
                    let pc = ctx.emit(Instruction::e(Opcode::Jmp, 0));
                    patches.push(PatchKind::JmpE {
                        pc,
                        target: *target,
                    });
                }
            }
            Terminator::Branch {
                cond,
                then_bb,
                then_args,
                else_bb,
                else_args,
            } => {
                let has_else_moves = !else_args.is_empty();
                let mut else_trampoline_patch: Option<(usize, bool /* is_aux */, u8)> = None;
                let pc = ctx.emit(Instruction::ad_signed(Opcode::JmpIfNot, reg(*cond), 0));
                if has_else_moves {
                    else_trampoline_patch = Some((pc, false, reg(*cond)));
                } else {
                    patches.push(PatchKind::JmpIfNotAd {
                        pc,
                        cond: reg(*cond),
                        target: *else_bb,
                    });
                }
                emit_block_arg_moves(
                    ctx,
                    func,
                    &func.blocks[then_bb.0 as usize].params,
                    then_args,
                    &reg,
                    &mut frame,
                )?;
                if has_else_moves || next_bb != Some(*then_bb) {
                    let jpc = ctx.emit(Instruction::e(Opcode::Jmp, 0));
                    patches.push(PatchKind::JmpE {
                        pc: jpc,
                        target: *then_bb,
                    });
                }
                if let Some((patch_pc, _, cond_reg)) = else_trampoline_patch {
                    let tramp_pc = ctx.code.len();
                    let off = i16::try_from(tramp_pc as isize - patch_pc as isize)
                        .map_err(|_| "branch exceeds i16 range".to_string())?;
                    ctx.code[patch_pc] = Instruction::ad_signed(Opcode::JmpIfNot, cond_reg, off);
                    emit_block_arg_moves(
                        ctx,
                        func,
                        &func.blocks[else_bb.0 as usize].params,
                        else_args,
                        &reg,
                        &mut frame,
                    )?;
                    if next_bb != Some(*else_bb) {
                        let jpc = ctx.emit(Instruction::e(Opcode::Jmp, 0));
                        patches.push(PatchKind::JmpE {
                            pc: jpc,
                            target: *else_bb,
                        });
                    }
                }
            }
            Terminator::Return {
                vals,
            } => {
                let non_unit: Vec<ValId> = vals
                    .iter()
                    .copied()
                    .filter(|v| func.val_types[v.0 as usize].slots() > 0)
                    .collect();
                for &v in non_unit.iter().skip(1).rev() {
                    ctx.emit(Instruction::abc(Opcode::CtxPush, reg(v), 0, 0));
                }
                let r = non_unit.first().copied().map(reg).unwrap_or(0);
                ctx.abc(Opcode::Ret, r, 0, 0);
            }
            Terminator::Unreachable => {}
        }
    }

    // Patch jumps.
    for p in patches {
        match p {
            PatchKind::JmpE {
                pc,
                target,
            } => {
                let target_pc = block_pcs[target.0 as usize];
                let off = i32::try_from(target_pc as isize - pc as isize)
                    .map_err(|_| "jump offset exceeds i24 range".to_string())?;
                let op = if off < 0 {
                    Opcode::JmpBack
                } else {
                    Opcode::Jmp
                };
                ctx.code[pc] = Instruction::try_e(op, off).map_err(|e| e.to_string())?;
            }
            PatchKind::JmpIfNotAd {
                pc,
                cond,
                target,
            } => {
                let target_pc = block_pcs[target.0 as usize];
                let off = i16::try_from(target_pc as isize - pc as isize)
                    .map_err(|_| "branch exceeds i16 range".to_string())?;
                ctx.code[pc] = Instruction::ad_signed(Opcode::JmpIfNot, cond, off);
            }
        }
    }

    Ok(frame.max_frame.max(1))
}

/// Emits parallel register moves for block parameters, breaking cycles via a scratch register.
fn emit_block_arg_moves(
    ctx: &mut EmitContext<'_>,
    func: &IrFunc,
    params: &[ValId],
    args: &[ValId],
    reg: &impl Fn(ValId) -> u8,
    frame: &mut FrameLayout,
) -> Result<(), String> {
    let mut pending: Vec<(u8, u8)> = params
        .iter()
        .zip(args.iter())
        .filter(|&(&p, _)| func.val_types[p.0 as usize].slots() > 0)
        .map(|(&p, &a)| (reg(p), reg(a)))
        .filter(|&(d, s)| d != s)
        .collect();

    while !pending.is_empty() {
        // Find a move whose dst is not needed as a src by any remaining move.
        if let Some(idx) = pending.iter().position(|&(d, _)| !pending.iter().any(|&(_, s)| s == d))
        {
            let (d, s) = pending.swap_remove(idx);
            ctx.abc(Opcode::Mov, d, s, 0);
        } else {
            // Cycle: break it with a scratch register.
            let scratch = frame.alloc_temp(1)?;
            let (d, s) = pending[0];
            ctx.abc(Opcode::Mov, scratch, s, 0);
            pending[0] = (d, scratch);
        }
    }
    Ok(())
}

fn emit_cmp(
    ctx: &mut EmitContext<'_>,
    dst: u8,
    op: CmpOp,
    lhs: u8,
    rhs: u8,
    frame: &mut FrameLayout,
) -> Result<(), String> {
    match op {
        CmpOp::Eq => {
            ctx.abc(Opcode::CmpEq, dst, lhs, rhs);
        }
        CmpOp::Ne => {
            let z = frame.alloc_temp(1)?;
            ctx.abc(Opcode::CmpEq, dst, lhs, rhs);
            ctx.emit(Instruction::ad_signed(Opcode::LoadImm, z, 0));
            ctx.abc(Opcode::CmpEq, dst, dst, z);
        }
        CmpOp::LtI64 => {
            ctx.abc(Opcode::CmpLtI64, dst, lhs, rhs);
        }
        CmpOp::LeI64 => {
            ctx.abc(Opcode::CmpLeI64, dst, lhs, rhs);
        }
        CmpOp::GtI64 => {
            ctx.abc(Opcode::CmpLtI64, dst, rhs, lhs);
        }
        CmpOp::GeI64 => {
            ctx.abc(Opcode::CmpLeI64, dst, rhs, lhs);
        }
        CmpOp::LtU64 => {
            ctx.abc(Opcode::CmpLtU64, dst, lhs, rhs);
        }
        CmpOp::LeU64 => {
            ctx.abc(Opcode::CmpLeU64, dst, lhs, rhs);
        }
        CmpOp::EqF64 => {
            ctx.abc(Opcode::CmpEqF64, dst, lhs, rhs);
        }
        CmpOp::NeF64 => {
            let z = frame.alloc_temp(1)?;
            ctx.abc(Opcode::CmpEqF64, dst, lhs, rhs);
            ctx.emit(Instruction::ad_signed(Opcode::LoadImm, z, 0));
            ctx.abc(Opcode::CmpEq, dst, dst, z);
        }
        CmpOp::LtF64 => {
            ctx.abc(Opcode::CmpLtF64, dst, lhs, rhs);
        }
        CmpOp::LeF64 => {
            ctx.abc(Opcode::CmpLeF64, dst, lhs, rhs);
        }
    }
    Ok(())
}

fn bin_opcode(op: BinOp, is_float: bool, is_unsigned: bool) -> Result<Opcode, String> {
    Ok(match (op, is_float) {
        (BinOp::Add, false) => Opcode::AddI64,
        (BinOp::Sub, false) => Opcode::SubI64,
        (BinOp::Mul, false) => Opcode::MulI64,
        (BinOp::Div, false) if is_unsigned => Opcode::DivU64,
        (BinOp::Div, false) => Opcode::DivI64,
        (BinOp::Rem, false) if is_unsigned => Opcode::RemU64,
        (BinOp::Rem, false) => Opcode::RemI64,
        (BinOp::Add, true) => Opcode::AddF64,
        (BinOp::Sub, true) => Opcode::SubF64,
        (BinOp::Mul, true) => Opcode::MulF64,
        (BinOp::Div, true) => Opcode::DivF64,
        (BinOp::BitAnd, false) => Opcode::BitAnd,
        (BinOp::BitOr, false) => Opcode::BitOr,
        (BinOp::BitXor, false) => Opcode::BitXor,
        (BinOp::Shl, false) => Opcode::Shl,
        (BinOp::Shr, false) if is_unsigned => Opcode::ShrU64,
        (BinOp::Shr, false) => Opcode::Shr,
        _ => return Err(format!("unsupported IR binary op {op:?}")),
    })
}
