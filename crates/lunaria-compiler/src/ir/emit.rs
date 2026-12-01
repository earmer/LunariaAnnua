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
    JmpUnlessAux {
        aux_pc: usize,
        target: BlockId,
    },
    JmpUnlessImm {
        pc: usize,
        op: Opcode,
        a: u8,
        imm: u8,
        target: BlockId,
    },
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
    let mut max_stack = ra.max_stack_size;

    for (rpo_pos, &bb) in ra.rpo.iter().enumerate() {
        block_pcs[bb.0 as usize] = ctx.code.len();
        let next_bb = ra.rpo.get(rpo_pos + 1).copied();
        let block = &func.blocks[bb.0 as usize];

        for &iid in &block.insts {
            let inst = &func.insts[iid.0 as usize];
            if !matches!(inst.op, InstOp::Nop)
                && let (Some(dbg), Some((file_id, line))) = (
                    ctx.debug.as_deref_mut(),
                    func.inst_locs.get(iid.0 as usize).copied().flatten(),
                )
            {
                dbg.push_line(ctx.code.len() as u32, file_id, line);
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
                    let s = reg(*v);
                    if dst != s {
                        ctx.abc(Opcode::Mov, dst, s, 0);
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
                    let tmp = max_stack;
                    max_stack = max_stack.saturating_add(1);
                    if *is_float {
                        ctx.emit_int(tmp, i64::MIN)?;
                        ctx.abc(Opcode::BitXor, dst, tmp, reg(*val));
                    } else {
                        ctx.emit(Instruction::ad_signed(Opcode::LoadImm, tmp, 0));
                        ctx.abc(Opcode::SubI64, dst, tmp, reg(*val));
                    }
                }
                InstOp::BitNot(v) => {
                    let tmp = max_stack;
                    max_stack = max_stack.saturating_add(1);
                    ctx.emit(Instruction::ad_signed(Opcode::LoadImm, tmp, -1));
                    ctx.emit(Instruction::abc(Opcode::BitXor, dst, reg(*v), tmp));
                }
                InstOp::Not(v) => {
                    let tmp = max_stack;
                    max_stack = max_stack.saturating_add(1);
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
                    emit_cmp(ctx, dst, *op, reg(*lhs), reg(*rhs), &mut max_stack);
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
                        let tmp = ra.max_stack_size;
                        max_stack = max_stack.max(tmp.saturating_add(2));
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
                    let width = (1 + extra_dsts.len()) as u8;
                    let tmp_base = ra.max_stack_size;
                    let obj_reg = if let Some(meta) = slice_meta {
                        let s = tmp_base;
                        ctx.emit(Instruction::abc(Opcode::Mov, s, reg(*arr), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, s + 1, reg(*meta), 0));
                        s
                    } else {
                        reg(*arr)
                    };
                    let out_base = tmp_base
                        + if slice_meta.is_some() {
                            2
                        } else {
                            0
                        };
                    max_stack = max_stack.max(out_base.saturating_add(width));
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
                    let width = vals.len() as u8;
                    let tmp_base = ra.max_stack_size;
                    let obj_reg = if let Some(meta) = slice_meta {
                        let s = tmp_base;
                        ctx.emit(Instruction::abc(Opcode::Mov, s, reg(*arr), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, s + 1, reg(*meta), 0));
                        s
                    } else {
                        reg(*arr)
                    };
                    let val_base = tmp_base
                        + if slice_meta.is_some() {
                            2
                        } else {
                            0
                        };
                    max_stack = max_stack.max(val_base.saturating_add(width));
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
                    let tmp = ra.max_stack_size;
                    let obj_reg = if let Some(meta) = slice_meta {
                        ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(*arr), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(*meta), 0));
                        tmp
                    } else {
                        reg(*arr)
                    };
                    let b_base = tmp
                        + if slice_meta.is_some() {
                            2
                        } else {
                            0
                        };
                    let bounds_reg = if let (Some(l), Some(h)) = (lo, hi) {
                        ctx.emit(Instruction::abc(Opcode::Mov, b_base, reg(*l), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, b_base + 1, reg(*h), 0));
                        b_base
                    } else {
                        0
                    };
                    let out_base = b_base
                        + if lo.is_some() {
                            2
                        } else {
                            0
                        };
                    max_stack = max_stack.max(out_base.saturating_add(2));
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
                    let pair = ra.max_stack_size;
                    max_stack = max_stack.max(pair.saturating_add(2));
                    ctx.emit(Instruction::abc(Opcode::MapGet, pair, reg(*map), reg(*key)));
                    ctx.abc(Opcode::Mov, dst, pair, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*found_val), pair + 1, 0));
                }
                InstOp::MapFind {
                    map,
                    key_vals,
                    is_str,
                } => {
                    let k_base = ra.max_stack_size;
                    max_stack = max_stack.max(k_base.saturating_add(key_vals.len() as u8));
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
                    let pair = ra.max_stack_size;
                    max_stack = max_stack.max(pair.saturating_add(2));
                    ctx.emit(Instruction::ad(Opcode::LoadStr, pair, c));
                    ctx.abc(Opcode::Mov, dst, pair, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*len_val), pair + 1, 0));
                }
                InstOp::CmpEqStr {
                    lhs,
                    rhs,
                } => {
                    let tmp = ra.max_stack_size;
                    max_stack = max_stack.max(tmp.saturating_add(4));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(lhs[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(lhs[1]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 2, reg(rhs[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 3, reg(rhs[1]), 0));
                    ctx.abc(Opcode::CmpEqStr, dst, tmp, tmp + 2);
                }
                InstOp::StrRetain(s) => {
                    let tmp = ra.max_stack_size;
                    max_stack = max_stack.max(tmp.saturating_add(2));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(s[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(s[1]), 0));
                    ctx.abc(Opcode::StrRetain, tmp, 0, 0);
                }
                InstOp::StrRelease(s) => {
                    let tmp = ra.max_stack_size;
                    max_stack = max_stack.max(tmp.saturating_add(2));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(s[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(s[1]), 0));
                    ctx.abc(Opcode::StrRelease, tmp, 0, 0);
                }
                InstOp::StrLen {
                    src,
                } => {
                    let tmp = ra.max_stack_size;
                    max_stack = max_stack.max(tmp.saturating_add(2));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(src[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(src[1]), 0));
                    ctx.abc(Opcode::StrLen, dst, tmp, 0);
                }
                InstOp::StrConcat {
                    lhs,
                    rhs,
                    hi_val,
                } => {
                    let tmp = ra.max_stack_size;
                    max_stack = max_stack.max(tmp.saturating_add(6));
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
                    let tmp = ra.max_stack_size;
                    max_stack = max_stack.max(tmp.saturating_add(6));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(src[0]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(src[1]), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 2, reg(*start), 0));
                    ctx.emit(Instruction::abc(Opcode::Mov, tmp + 3, reg(*end), 0));
                    ctx.abc(Opcode::StrSlice, tmp + 4, tmp, tmp + 2);
                    ctx.abc(Opcode::Mov, dst, tmp + 4, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*hi_val), tmp + 5, 0));
                }
                InstOp::FmtNew => {
                    ctx.abc(Opcode::FmtNew, dst, 0, 0);
                }
                InstOp::FmtPush {
                    buf,
                    val,
                    val_hi,
                    kind,
                    spec_packed,
                } => {
                    if let Some(hi) = val_hi {
                        let tmp = ra.max_stack_size;
                        max_stack = max_stack.max(tmp.saturating_add(2));
                        ctx.emit(Instruction::abc(Opcode::Mov, tmp, reg(*val), 0));
                        ctx.emit(Instruction::abc(Opcode::Mov, tmp + 1, reg(*hi), 0));
                        ctx.abc(Opcode::FmtPush, reg(*buf), tmp, *kind);
                    } else {
                        ctx.abc(Opcode::FmtPush, reg(*buf), reg(*val), *kind);
                    }
                    ctx.emit(Instruction(*spec_packed));
                }
                InstOp::FmtFinish {
                    buf,
                    hi_val,
                } => {
                    let tmp = ra.max_stack_size;
                    max_stack = max_stack.max(tmp.saturating_add(2));
                    ctx.abc(Opcode::FmtFinish, tmp, reg(*buf), 0);
                    ctx.abc(Opcode::Mov, dst, tmp, 0);
                    ctx.emit(Instruction::abc(Opcode::Mov, reg(*hi_val), tmp + 1, 0));
                }
                InstOp::CtxPush(v) => {
                    ctx.emit(Instruction::abc(Opcode::CtxPush, reg(*v), 0, 0));
                }
                InstOp::CtxPop => {
                    ctx.abc(Opcode::CtxPop, dst, 0, 0);
                }
                InstOp::ArrHdr {
                    arr,
                    len_val,
                } => {
                    ctx.emit(Instruction::abc(Opcode::ArrHdr, dst, reg(*arr), reg(*len_val)));
                }
                InstOp::BoundsCheck {
                    idx,
                    len,
                } => {
                    ctx.emit(Instruction::abc(Opcode::BoundsCheck, reg(*idx), reg(*len), 0));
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
                InstOp::ArrGet1Raw {
                    data_ptr,
                    idx,
                } => {
                    ctx.emit(Instruction::abc(Opcode::ArrGet1Raw, dst, reg(*data_ptr), reg(*idx)));
                }
                InstOp::ArrSet1Raw {
                    data_ptr,
                    idx,
                    val,
                } => {
                    ctx.emit(Instruction::abc(
                        Opcode::ArrSet1Raw,
                        reg(*val),
                        reg(*data_ptr),
                        reg(*idx),
                    ));
                }
                InstOp::ElemAddr {
                    arr,
                    idx,
                    ..
                } => {
                    ctx.emit(Instruction::abc(Opcode::ElemAddr, dst, reg(*arr), reg(*idx)));
                }
                InstOp::ElemAddrRaw {
                    data_ptr,
                    idx,
                    stride_slots,
                } => match *stride_slots {
                    1 => {
                        ctx.emit(Instruction::abc(Opcode::PtrAdd8, dst, reg(*data_ptr), reg(*idx)));
                    }
                    2 => {
                        ctx.emit(Instruction::abc(
                            Opcode::PtrAdd16,
                            dst,
                            reg(*data_ptr),
                            reg(*idx),
                        ));
                    }
                    n => {
                        ctx.emit(Instruction::abc(
                            Opcode::PtrAddScaled,
                            dst,
                            reg(*data_ptr),
                            reg(*idx),
                        ));
                        ctx.abc(Opcode::Nop, n, 0, 0);
                    }
                },
                InstOp::LoadOff {
                    ptr,
                    slot_off,
                } => {
                    ctx.emit(Instruction::abc(Opcode::LoadOff, dst, reg(*ptr), *slot_off));
                }
                InstOp::StoreOff {
                    ptr,
                    slot_off,
                    val,
                } => {
                    ctx.emit(Instruction::abc(Opcode::StoreOff, reg(*val), reg(*ptr), *slot_off));
                }
                InstOp::CopySlots {
                    dst_ptr,
                    src_ptr,
                    n_slots,
                } => {
                    ctx.emit(Instruction::abc(
                        Opcode::CopySlots,
                        reg(*dst_ptr),
                        reg(*src_ptr),
                        *n_slots,
                    ));
                }
                InstOp::ArenaAlloc {
                    size_bytes,
                    align_shift,
                } => {
                    let s_reg = ra.max_stack_size;
                    max_stack = max_stack.max(s_reg.saturating_add(1));
                    ctx.emit_int(s_reg, i64::from(*size_bytes))?;
                    ctx.abc(Opcode::ArenaAlloc, dst, s_reg, *align_shift);
                }
                InstOp::LoadArenaField {
                    ptr,
                    slot_off,
                } => {
                    ctx.emit(Instruction::abc(Opcode::LoadOff, dst, reg(*ptr), *slot_off));
                }
                InstOp::StoreArenaField {
                    ptr,
                    slot_off,
                    val,
                } => {
                    ctx.emit(Instruction::abc(Opcode::StoreOff, reg(*val), reg(*ptr), *slot_off));
                }
                InstOp::ArcAlloc {
                    size_bytes,
                    arc_mask,
                    str_mask,
                } => {
                    let s_reg = max_stack;
                    max_stack = max_stack.saturating_add(1);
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
                    let arg_base = ra.max_stack_size;
                    let needed = arg_base
                        .checked_add(args.len() as u8)
                        .ok_or_else(|| "call arguments exceed 255 registers".to_string())?;
                    if needed > max_stack {
                        max_stack = needed;
                    }
                    for (i, &a) in args.iter().enumerate() {
                        let d = arg_base + i as u8;
                        let s = reg(a);
                        if d != s {
                            ctx.abc(Opcode::Mov, d, s, 0);
                        }
                    }
                    let vm_idx = ctx.fn_vm_index[callee] as u8;
                    ctx.abc(Opcode::Call, arg_base, vm_idx, dst);
                    for &er in extra_rets {
                        ctx.abc(Opcode::CtxPop, reg(er), 0, 0);
                    }
                }
                InstOp::CallHost {
                    name,
                    args,
                    extra_ret,
                } => {
                    let arg_base = ra.max_stack_size;
                    let ret_slots = if extra_ret.is_some() {
                        2
                    } else {
                        1
                    };
                    let slots = args.len().max(ret_slots) as u8;
                    let needed = arg_base
                        .checked_add(slots)
                        .ok_or_else(|| "host call arguments exceed 255 registers".to_string())?;
                    if needed > max_stack {
                        max_stack = needed;
                    }
                    for (i, &a) in args.iter().enumerate() {
                        let d = arg_base + i as u8;
                        let s = reg(a);
                        if d != s {
                            ctx.abc(Opcode::Mov, d, s, 0);
                        }
                    }
                    let hid = ctx.intern_host_import(name)?;
                    ctx.emit(Instruction::ad(Opcode::CallHost, arg_base, hid));
                    if inst.result.is_some() && dst != arg_base {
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
                    let base = max_stack;
                    let w = vals.len() as u8;
                    max_stack = max_stack.saturating_add(w);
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
        match &block.term {
            Terminator::Jump {
                target,
                args,
            } => {
                emit_block_arg_moves(
                    ctx,
                    &func.blocks[target.0 as usize].params,
                    args,
                    &reg,
                    &mut max_stack,
                );
                // Emit single-instruction `LoopIfLtI64` / `LoopIfLeI64` / `LoopIfGtI64` when
                // `target` is an instruction-free loop header with a `BranchCmp` back to `then_bb`.
                let mut fused_loop = false;
                let t_block = &func.blocks[target.0 as usize];
                if t_block
                    .insts
                    .iter()
                    .all(|&id| matches!(func.insts[id.0 as usize].op, InstOp::Nop))
                    && let Terminator::BranchCmp {
                        op,
                        lhs,
                        rhs,
                        then_bb,
                        then_args,
                        else_bb,
                        else_args,
                    } = &t_block.term
                    && then_args.is_empty()
                    && block_pcs[then_bb.0 as usize] > 0
                    && block_pcs[then_bb.0 as usize] <= ctx.code.len()
                {
                    let loop_op = fused_branch(*op).and_then(|f| f.loop_if);
                    if let Some(lop) = loop_op
                        && let Ok(dist) =
                            u8::try_from(ctx.code.len() - block_pcs[then_bb.0 as usize])
                    {
                        ctx.emit(Instruction::abc(lop, reg(*lhs), reg(*rhs), dist));
                        emit_block_arg_moves(
                            ctx,
                            &func.blocks[else_bb.0 as usize].params,
                            else_args,
                            &reg,
                            &mut max_stack,
                        );
                        if next_bb != Some(*else_bb) {
                            let jpc = ctx.emit(Instruction::e(Opcode::Jmp, 0));
                            patches.push(PatchKind::JmpE {
                                pc: jpc,
                                target: *else_bb,
                            });
                        }
                        fused_loop = true;
                    }
                }
                if !fused_loop && next_bb != Some(*target) {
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
                    &func.blocks[then_bb.0 as usize].params,
                    then_args,
                    &reg,
                    &mut max_stack,
                );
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
                        &func.blocks[else_bb.0 as usize].params,
                        else_args,
                        &reg,
                        &mut max_stack,
                    );
                    if next_bb != Some(*else_bb) {
                        let jpc = ctx.emit(Instruction::e(Opcode::Jmp, 0));
                        patches.push(PatchKind::JmpE {
                            pc: jpc,
                            target: *else_bb,
                        });
                    }
                }
            }
            Terminator::BranchCmp {
                op: cmp_op,
                lhs,
                rhs,
                then_bb,
                then_args,
                else_bb,
                else_args,
            } => {
                let has_else_moves = !else_args.is_empty();
                let mut else_trampoline_patch: Option<usize> = None;
                let else_in_u8_range =
                    ra.rpo.iter().position(|&b| b == *else_bb).is_some_and(|else_rpo| {
                        else_rpo > rpo_pos && {
                            let est: usize = ra.rpo[rpo_pos + 1..else_rpo]
                                .iter()
                                .map(|&b| func.blocks[b.0 as usize].insts.len() * 3 + 6)
                                .sum();
                            est + 6 <= 240
                        }
                    });
                let imm_branch = if !has_else_moves
                    && else_in_u8_range
                    && let Some(def_iid) = (func.val_defs[rhs.0 as usize] != super::DEF_PARAM)
                        .then(|| func.val_defs[rhs.0 as usize])
                    && let InstOp::ConstI64(k) = func.insts[def_iid.0 as usize].op
                {
                    match cmp_op {
                        CmpOp::LtI64 => i8::try_from(k)
                            .ok()
                            .map(|im| (Opcode::JmpUnlessLtI64Imm, reg(*lhs), im as u8)),
                        CmpOp::LeI64 => k
                            .checked_add(1)
                            .and_then(|k1| i8::try_from(k1).ok())
                            .map(|im| (Opcode::JmpUnlessLtI64Imm, reg(*lhs), im as u8)),
                        CmpOp::Eq => i8::try_from(k)
                            .ok()
                            .map(|im| (Opcode::JmpUnlessEqImm, reg(*lhs), im as u8)),
                        _ => None,
                    }
                } else {
                    None
                };

                if let Some((op, a, imm)) = imm_branch {
                    let pc = ctx.abc(op, a, imm, 0);
                    patches.push(PatchKind::JmpUnlessImm {
                        pc,
                        op,
                        a,
                        imm,
                        target: *else_bb,
                    });
                } else {
                    let Some(FusedBranch {
                        unless: op,
                        ..
                    }) = fused_branch(*cmp_op)
                    else {
                        return Err(format!("non-fusible BranchCmp op: {cmp_op:?}"));
                    };
                    ctx.abc(op, reg(*lhs), reg(*rhs), 0);
                    let aux_pc = ctx.emit(Instruction::ad_signed(Opcode::Nop, 0, 0));
                    if has_else_moves {
                        else_trampoline_patch = Some(aux_pc);
                    } else {
                        patches.push(PatchKind::JmpUnlessAux {
                            aux_pc,
                            target: *else_bb,
                        });
                    }
                }

                emit_block_arg_moves(
                    ctx,
                    &func.blocks[then_bb.0 as usize].params,
                    then_args,
                    &reg,
                    &mut max_stack,
                );
                if has_else_moves || next_bb != Some(*then_bb) {
                    let jpc = ctx.emit(Instruction::e(Opcode::Jmp, 0));
                    patches.push(PatchKind::JmpE {
                        pc: jpc,
                        target: *then_bb,
                    });
                }

                if let Some(patch_pc) = else_trampoline_patch {
                    let tramp_pc = ctx.code.len();
                    let off = i16::try_from(tramp_pc as isize - patch_pc as isize)
                        .map_err(|_| "branch exceeds i16 range".to_string())?;
                    ctx.code[patch_pc] = Instruction::ad_signed(Opcode::Nop, 0, off);
                    emit_block_arg_moves(
                        ctx,
                        &func.blocks[else_bb.0 as usize].params,
                        else_args,
                        &reg,
                        &mut max_stack,
                    );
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
                for &v in vals.iter().skip(1).rev() {
                    ctx.emit(Instruction::abc(Opcode::CtxPush, reg(v), 0, 0));
                }
                let r = vals.first().copied().map(reg).unwrap_or(0);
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
                let off = (target_pc as isize - pc as isize) as i32;
                let op = if off < 0 {
                    Opcode::JmpBack
                } else {
                    Opcode::Jmp
                };
                ctx.code[pc] = Instruction::e(op, off);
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
            PatchKind::JmpUnlessAux {
                aux_pc,
                target,
            } => {
                let target_pc = block_pcs[target.0 as usize];
                let off = i16::try_from(target_pc as isize - aux_pc as isize)
                    .map_err(|_| "branch exceeds i16 range".to_string())?;
                ctx.code[aux_pc] = Instruction::ad_signed(Opcode::Nop, 0, off);
            }
            PatchKind::JmpUnlessImm {
                pc,
                op,
                a,
                imm,
                target,
            } => {
                let target_pc = block_pcs[target.0 as usize];
                let off = u8::try_from(target_pc.saturating_sub(pc))
                    .map_err(|_| "short imm branch exceeds u8 range".to_string())?;
                ctx.code[pc] = Instruction::abc(op, a, imm, off);
            }
        }
    }

    Ok(max_stack.max(1))
}

/// Emits parallel register moves for block parameters, breaking cycles via a scratch register.
fn emit_block_arg_moves(
    ctx: &mut EmitContext<'_>,
    params: &[ValId],
    args: &[ValId],
    reg: &impl Fn(ValId) -> u8,
    max_stack: &mut u8,
) {
    let mut pending: Vec<(u8, u8)> = params
        .iter()
        .zip(args.iter())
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
            let scratch = *max_stack;
            *max_stack = max_stack.saturating_add(1);
            let (d, s) = pending[0];
            ctx.abc(Opcode::Mov, scratch, s, 0);
            pending[0] = (d, scratch);
        }
    }
}

/// Fused compare-and-branch encodings. One table serves both
/// `Terminator::BranchCmp` (`unless`) and the instruction-free loop-header form
/// (`loop_if`), so the two emission paths cannot disagree on a comparison.
struct FusedBranch {
    unless: Opcode,
    loop_if: Option<Opcode>,
}

fn fused_branch(op: CmpOp) -> Option<FusedBranch> {
    Some(match op {
        CmpOp::Eq => FusedBranch {
            unless: Opcode::JmpUnlessEq,
            loop_if: None,
        },
        CmpOp::Ne => FusedBranch {
            unless: Opcode::JmpUnlessNe,
            loop_if: None,
        },
        CmpOp::LtI64 => FusedBranch {
            unless: Opcode::JmpUnlessLtI64,
            loop_if: Some(Opcode::LoopIfLtI64),
        },
        CmpOp::LeI64 => FusedBranch {
            unless: Opcode::JmpUnlessLeI64,
            loop_if: Some(Opcode::LoopIfLeI64),
        },
        CmpOp::GtI64 => FusedBranch {
            unless: Opcode::JmpUnlessGtI64,
            loop_if: Some(Opcode::LoopIfGtI64),
        },
        CmpOp::GeI64 => FusedBranch {
            unless: Opcode::JmpUnlessGeI64,
            loop_if: None,
        },
        _ => return None,
    })
}

fn emit_cmp(ctx: &mut EmitContext<'_>, dst: u8, op: CmpOp, lhs: u8, rhs: u8, max_stack: &mut u8) {
    match op {
        CmpOp::Eq => {
            ctx.abc(Opcode::CmpEq, dst, lhs, rhs);
        }
        CmpOp::Ne => {
            let z = *max_stack;
            *max_stack = max_stack.saturating_add(1);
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
            let z = *max_stack;
            *max_stack = max_stack.saturating_add(1);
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
