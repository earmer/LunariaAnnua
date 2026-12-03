//! Slot expansion: lowers [`SemFunc`] (1 logical value = 1 `ValId`) into
//! [`IrFunc`] (flat multi-slot SSA IR with explicit `Retain`/`Release`/`StrRetain`/`StrRelease`).

use crate::ir::sem::{SemFunc, SemOp, SemStructTable, SemTerminator, SemType};
use crate::ir::{BlockId, CmpOp, DEF_PARAM, InstOp, IrFunc, IrType, Terminator, ValId};
use crate::types::{ModuleId, TypeDefId};

/// Flattens a [`SemType`] into its per-slot [`IrType`]s.
pub fn slot_ir_types(ty: &SemType, structs: &SemStructTable) -> Vec<IrType> {
    match ty {
        SemType::Unit => Vec::new(),
        SemType::Bool => vec![IrType::Bool],
        SemType::I64 => vec![IrType::I64],
        SemType::U64 => vec![IrType::U64],
        SemType::F64 => vec![IrType::F64],
        SemType::Str => vec![IrType::StrLo, IrType::StrHi],
        SemType::Slice(_) => vec![IrType::ArcHandle, IrType::I64],
        SemType::DynArray(_)
        | SemType::Map {
            ..
        }
        | SemType::RefStruct(_)
        | SemType::FmtBuf => {
            vec![IrType::ArcHandle]
        }
        SemType::ArenaStruct(_) => vec![IrType::ArenaPtr],
        SemType::Optional(inner) => {
            let mut out = vec![IrType::I64];
            let inner_slots = slot_ir_types(inner, structs);
            if inner_slots.is_empty() {
                out.push(IrType::I64);
            } else {
                out.extend(inner_slots);
            }
            out
        }
        SemType::Struct(def) => {
            let mut out = Vec::new();
            if let Some(s) = structs.get(def) {
                for f in &s.fields {
                    out.extend(slot_ir_types(f, structs));
                }
            }
            if out.is_empty() {
                out.push(IrType::I64);
            }
            out
        }
    }
}

fn shift_drop_masks(arc: u64, str_: u64, shift: u32) -> Option<(u64, u64)> {
    let fits = |m: u64| m == 0 || (shift < 64 && (64 - m.leading_zeros()) + shift <= 64);
    (fits(arc) && fits(str_))
        .then(|| (arc.checked_shl(shift).unwrap_or(0), str_.checked_shl(shift).unwrap_or(0)))
}

fn struct_fields_drop_masks(
    def: TypeDefId,
    structs: &SemStructTable,
) -> Result<(u64, u64), String> {
    let Some(s) = structs.get(&def) else {
        return Ok((0, 0));
    };
    let (mut arc_mask, mut str_mask, mut off) = (0u64, 0u64, 0u32);
    for f in &s.fields {
        let (fam, fsm) = drop_masks(f, structs)?;
        let (sam, ssm) = shift_drop_masks(fam, fsm, off)
            .ok_or_else(|| "struct ARC/str field exceeds 64-slot drop mask limit".to_string())?;
        arc_mask |= sam;
        str_mask |= ssm;
        off += slot_ir_types(f, structs).len() as u32;
    }
    Ok((arc_mask, str_mask))
}

/// Computes `(arc_mask, str_mask)` for a value of type `ty`.
pub fn drop_masks(ty: &SemType, structs: &SemStructTable) -> Result<(u64, u64), String> {
    match ty {
        SemType::DynArray(_)
        | SemType::Map {
            ..
        }
        | SemType::RefStruct(_)
        | SemType::Slice(_) => Ok((1, 0)),
        SemType::Str => Ok((0, 1)),
        SemType::Struct(def) => struct_fields_drop_masks(*def, structs),
        SemType::Optional(inner) => {
            let (am, sm) = drop_masks(inner, structs)?;
            shift_drop_masks(am, sm, 1)
                .ok_or_else(|| "optional ARC/str payload exceeds 64-slot drop mask limit".into())
        }
        SemType::Unit
        | SemType::Bool
        | SemType::I64
        | SemType::U64
        | SemType::F64
        | SemType::FmtBuf
        | SemType::ArenaStruct(_) => Ok((0, 0)),
    }
}

fn sem_to_ir_ret_ty(ty: &SemType, structs: &SemStructTable) -> IrType {
    match ty {
        SemType::Unit => IrType::Unit,
        SemType::Bool => IrType::Bool,
        SemType::I64 => IrType::I64,
        SemType::U64 => IrType::U64,
        SemType::F64 => IrType::F64,
        SemType::DynArray(_)
        | SemType::Map {
            ..
        }
        | SemType::RefStruct(_)
        | SemType::FmtBuf => IrType::ArcHandle,
        SemType::ArenaStruct(_) => IrType::ArenaPtr,
        SemType::Str | SemType::Slice(_) => IrType::Struct {
            def: TypeDefId {
                module: ModuleId(0),
                index: usize::MAX,
            },
            slots: 2,
        },
        SemType::Optional(_) => IrType::Struct {
            def: TypeDefId {
                module: ModuleId(0),
                index: usize::MAX - 1,
            },
            slots: slot_ir_types(ty, structs).len() as u8,
        },
        SemType::Struct(def) => IrType::Struct {
            def: *def,
            slots: slot_ir_types(ty, structs).len() as u8,
        },
    }
}

fn emit_arc_op(
    ir: &mut IrFunc,
    bb: BlockId,
    ty: &SemType,
    slots: &[ValId],
    structs: &SemStructTable,
    retain: bool,
) {
    match ty {
        SemType::DynArray(_)
        | SemType::Map {
            ..
        }
        | SemType::RefStruct(_)
        | SemType::Slice(_) => {
            if let Some(&h) = slots.first() {
                let op = if retain {
                    InstOp::Retain(h)
                } else {
                    InstOp::Release(h)
                };
                ir.push_inst(bb, None, op);
            }
        }
        SemType::Str => {
            if slots.len() >= 2 {
                let pair = [slots[0], slots[1]];
                let op = if retain {
                    InstOp::StrRetain(pair)
                } else {
                    InstOp::StrRelease(pair)
                };
                ir.push_inst(bb, None, op);
            }
        }
        SemType::Optional(inner) => {
            if slots.len() > 1 {
                emit_arc_op(ir, bb, inner, &slots[1..], structs, retain);
            }
        }
        SemType::Struct(def) => {
            if let Some(s) = structs.get(def) {
                let mut off = 0usize;
                for f in &s.fields {
                    let w = slot_ir_types(f, structs).len();
                    if off + w <= slots.len() {
                        emit_arc_op(ir, bb, f, &slots[off..off + w], structs, retain);
                    }
                    off += w;
                }
            }
        }
        SemType::Unit
        | SemType::Bool
        | SemType::I64
        | SemType::U64
        | SemType::F64
        | SemType::FmtBuf
        | SemType::ArenaStruct(_) => {}
    }
}

/// Recursively emits `Retain` / `StrRetain` for `slots` of type `ty`.
pub fn expand_retain(
    ir: &mut IrFunc,
    bb: BlockId,
    ty: &SemType,
    slots: &[ValId],
    structs: &SemStructTable,
) {
    emit_arc_op(ir, bb, ty, slots, structs, true);
}

/// Recursively emits `Release` / `StrRelease` for `slots` of type `ty`.
pub fn expand_drop(
    ir: &mut IrFunc,
    bb: BlockId,
    ty: &SemType,
    slots: &[ValId],
    structs: &SemStructTable,
) {
    emit_arc_op(ir, bb, ty, slots, structs, false);
}

fn struct_field_slot_range(
    structs: &SemStructTable,
    def: TypeDefId,
    field_idx: usize,
) -> Result<(u8, &SemType), String> {
    let s = structs.get(&def).ok_or_else(|| format!("unknown struct {def:?}"))?;
    let fty =
        s.fields.get(field_idx).ok_or_else(|| format!("field_idx {field_idx} out of bounds"))?;
    let mut off = 0usize;
    for f in &s.fields[..field_idx] {
        off += slot_ir_types(f, structs).len();
    }
    Ok((off as u8, fty))
}

fn resolve_elem_field_path<'a>(
    structs: &'a SemStructTable,
    mut ty: &'a SemType,
    path: &[usize],
) -> Result<(u8, &'a SemType), String> {
    let mut off = 0u8;
    for &idx in path {
        let SemType::Struct(def) = ty else {
            return Err(format!("field_path traverses non-struct `{ty:?}`"));
        };
        let (foff, fty) = struct_field_slot_range(structs, *def, idx)?;
        off = off.saturating_add(foff);
        ty = fty;
    }
    Ok((off, ty))
}

fn emit_array_load(
    ir: &mut IrFunc,
    bb: BlockId,
    arr: ValId,
    slice_meta: Option<ValId>,
    idx: ValId,
    offset: u8,
    slot_tys: &[IrType],
) -> Vec<ValId> {
    let Some((&first_ty, rest_tys)) = slot_tys.split_first() else {
        return Vec::new();
    };
    let mut extra_dsts = Vec::with_capacity(rest_tys.len());
    for &ty in rest_tys {
        extra_dsts.push(ir.new_val(ty, DEF_PARAM));
    }
    let (iid, Some(first)) = ir.push_inst(
        bb,
        Some(first_ty),
        InstOp::ArrayLoad {
            arr,
            slice_meta,
            idx,
            offset,
            extra_dsts: extra_dsts.clone(),
        },
    ) else {
        return Vec::new();
    };
    for &d in &extra_dsts {
        ir.val_defs[d.0 as usize] = iid;
    }
    let mut out = Vec::with_capacity(slot_tys.len());
    out.push(first);
    out.extend(extra_dsts);
    out
}

fn emit_map_lookup_branch(
    ir: &mut IrFunc,
    cur_bb: BlockId,
    map: ValId,
    key_vals: Vec<ValId>,
    is_str: bool,
) -> (ValId, BlockId, BlockId, BlockId) {
    let idx = ir
        .push_inst(
            cur_bb,
            Some(IrType::I64),
            InstOp::MapFind {
                map,
                key_vals,
                is_str,
            },
        )
        .1
        .unwrap();
    let neg1 = ir.push_inst(cur_bb, Some(IrType::I64), InstOp::ConstI64(-1)).1.unwrap();
    let missing = ir
        .push_inst(
            cur_bb,
            Some(IrType::Bool),
            InstOp::Cmp {
                op: CmpOp::Eq,
                lhs: idx,
                rhs: neg1,
            },
        )
        .1
        .unwrap();
    let miss_bb = ir.new_block();
    let hit_bb = ir.new_block();
    let merge_bb = ir.new_block();
    ir.set_term(
        cur_bb,
        Terminator::Branch {
            cond: missing,
            then_bb: miss_bb,
            then_args: Vec::new(),
            else_bb: hit_bb,
            else_args: Vec::new(),
        },
    );
    (idx, miss_bb, hit_bb, merge_bb)
}

fn is_fast_map(key_ty: &SemType, val_ty: &SemType) -> bool {
    matches!(key_ty, SemType::I64 | SemType::U64)
        && matches!(val_ty, SemType::I64 | SemType::U64 | SemType::F64 | SemType::Bool)
}

fn emit_const_zero_slots(ir: &mut IrFunc, bb: BlockId, ir_tys: &[IrType]) -> Vec<ValId> {
    ir_tys
        .iter()
        .map(|&t| {
            let op = match t {
                IrType::Bool => InstOp::ConstBool(false),
                IrType::F64 => InstOp::ConstF64(0),
                _ => InstOp::ConstI64(0),
            };
            ir.push_inst(bb, Some(t), op).1.unwrap()
        })
        .collect()
}

/// Expands a [`SemFunc`] into a flat multi-slot [`IrFunc`].
pub fn expand_slots(sem: &SemFunc, structs: &SemStructTable) -> Result<IrFunc, String> {
    let mut ir = IrFunc::new(sem.fn_id, sem.name.clone(), sem_to_ir_ret_ty(&sem.ret_ty, structs));
    let mut val_map: Vec<Vec<ValId>> = vec![Vec::new(); sem.val_types.len()];
    let mut block_map: Vec<BlockId> = Vec::with_capacity(sem.blocks.len());

    for _ in 0..sem.blocks.len() {
        block_map.push(ir.new_block());
    }

    for (sem_v, sem_ty, owned) in &sem.params {
        let ir_tys = slot_ir_types(sem_ty, structs);
        let mut slots = Vec::with_capacity(ir_tys.len());
        for ir_ty in ir_tys {
            let iv = ir.new_val(ir_ty, DEF_PARAM);
            ir.params.push((iv, ir_ty, *owned));
            slots.push(iv);
        }
        val_map[sem_v.0 as usize] = slots;
    }

    for (b_idx, sem_bb) in sem.blocks.iter().enumerate() {
        let ir_bb = block_map[b_idx];
        for &sem_p in &sem_bb.params {
            let ir_tys = slot_ir_types(&sem.val_types[sem_p.0 as usize], structs);
            let mut slots = Vec::with_capacity(ir_tys.len());
            for ir_ty in ir_tys {
                slots.push(ir.add_block_param(ir_bb, ir_ty));
            }
            val_map[sem_p.0 as usize] = slots;
        }
    }

    let rpo_blocks = sem.rpo();
    let mut visited = vec![false; sem.blocks.len()];
    let mut order = Vec::with_capacity(sem.blocks.len());
    for bb in rpo_blocks {
        visited[bb.0 as usize] = true;
        order.push(bb);
    }
    for (i, &was_visited) in visited.iter().enumerate() {
        if !was_visited {
            order.push(BlockId(i as u32));
        }
    }

    for sem_bb_id in order {
        let sem_bb = &sem.blocks[sem_bb_id.0 as usize];
        let mut cur_bb = block_map[sem_bb_id.0 as usize];

        for &iid in &sem_bb.insts {
            let inst = &sem.insts[iid.0 as usize];
            ir.cur_loc = sem.inst_locs[iid.0 as usize];
            let res_slots = expand_inst(sem, structs, &mut ir, &mut cur_bb, &val_map, inst)?;
            if let Some(res_v) = inst.result {
                val_map[res_v.0 as usize] = res_slots;
            }
        }

        ir.cur_loc = None;
        let flatten_args = |args: &[ValId]| -> Vec<ValId> {
            args.iter().flat_map(|v| val_map[v.0 as usize].iter().copied()).collect()
        };
        let term = match &sem_bb.term {
            SemTerminator::Jump {
                target,
                args,
            } => Terminator::Jump {
                target: block_map[target.0 as usize],
                args: flatten_args(args),
            },
            SemTerminator::Branch {
                cond,
                then_bb,
                then_args,
                else_bb,
                else_args,
            } => Terminator::Branch {
                cond: val_map[cond.0 as usize][0],
                then_bb: block_map[then_bb.0 as usize],
                then_args: flatten_args(then_args),
                else_bb: block_map[else_bb.0 as usize],
                else_args: flatten_args(else_args),
            },
            SemTerminator::Return {
                val,
            } => Terminator::Return {
                vals: val.map(|v| val_map[v.0 as usize].clone()).unwrap_or_default(),
            },
            SemTerminator::Unreachable => Terminator::Unreachable,
        };
        ir.set_term(cur_bb, term);
    }

    ir.recompute_preds();
    Ok(ir)
}

fn expand_inst(
    sem: &SemFunc,
    structs: &SemStructTable,
    ir: &mut IrFunc,
    cur_bb: &mut BlockId,
    val_map: &[Vec<ValId>],
    inst: &crate::ir::sem::SemInst,
) -> Result<Vec<ValId>, String> {
    let bb = *cur_bb;
    let res_ty = inst.result.map(|r| &sem.val_types[r.0 as usize]);

    match &inst.op {
        SemOp::ConstI64(v) => {
            Ok(vec![ir.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(*v)).1.unwrap()])
        }
        SemOp::ConstU64(v) => {
            Ok(vec![ir.push_inst(bb, Some(IrType::U64), InstOp::ConstI64(*v as i64)).1.unwrap()])
        }
        SemOp::ConstF64(bits) => {
            Ok(vec![ir.push_inst(bb, Some(IrType::F64), InstOp::ConstF64(*bits)).1.unwrap()])
        }
        SemOp::ConstBool(b) => {
            Ok(vec![ir.push_inst(bb, Some(IrType::Bool), InstOp::ConstBool(*b)).1.unwrap()])
        }
        SemOp::ConstNull => {
            let ir_tys = res_ty.map(|t| slot_ir_types(t, structs)).unwrap_or_default();
            Ok(emit_const_zero_slots(ir, bb, &ir_tys))
        }
        SemOp::Copy(v) => {
            let vty = &sem.val_types[v.0 as usize];
            let ir_tys = slot_ir_types(vty, structs);
            Ok(val_map[v.0 as usize]
                .iter()
                .zip(ir_tys)
                .map(|(&s, t)| ir.push_inst(bb, Some(t), InstOp::Copy(s)).1.unwrap())
                .collect())
        }
        SemOp::BinOp {
            op,
            lhs,
            rhs,
        } => {
            let lty = &sem.val_types[lhs.0 as usize];
            let ir_ty = slot_ir_types(lty, structs)[0];
            let r = ir
                .push_inst(
                    bb,
                    Some(ir_ty),
                    InstOp::BinOp {
                        op: *op,
                        lhs: val_map[lhs.0 as usize][0],
                        rhs: val_map[rhs.0 as usize][0],
                        is_float: *lty == SemType::F64,
                        is_unsigned: *lty == SemType::U64,
                    },
                )
                .1
                .unwrap();
            Ok(vec![r])
        }
        SemOp::AddI64Imm {
            lhs,
            imm,
        } => Ok(vec![
            ir.push_inst(
                bb,
                Some(IrType::I64),
                InstOp::AddI64Imm {
                    lhs: val_map[lhs.0 as usize][0],
                    imm: *imm,
                },
            )
            .1
            .unwrap(),
        ]),
        SemOp::Neg {
            val,
        } => {
            let vty = &sem.val_types[val.0 as usize];
            let ir_ty = slot_ir_types(vty, structs)[0];
            Ok(vec![
                ir.push_inst(
                    bb,
                    Some(ir_ty),
                    InstOp::Neg {
                        val: val_map[val.0 as usize][0],
                        is_float: *vty == SemType::F64,
                    },
                )
                .1
                .unwrap(),
            ])
        }
        SemOp::BitNot(val) => {
            let ir_ty = slot_ir_types(&sem.val_types[val.0 as usize], structs)[0];
            Ok(vec![
                ir.push_inst(bb, Some(ir_ty), InstOp::BitNot(val_map[val.0 as usize][0]))
                    .1
                    .unwrap(),
            ])
        }
        SemOp::Not(val) => Ok(vec![
            ir.push_inst(bb, Some(IrType::Bool), InstOp::Not(val_map[val.0 as usize][0]))
                .1
                .unwrap(),
        ]),
        SemOp::Cast {
            val,
            kind,
        } => {
            let ir_ty = res_ty.map(|t| slot_ir_types(t, structs)[0]).unwrap_or(IrType::I64);
            let op = if *kind == u8::MAX {
                InstOp::Copy(val_map[val.0 as usize][0])
            } else {
                InstOp::Cast {
                    val: val_map[val.0 as usize][0],
                    kind: *kind,
                }
            };
            Ok(vec![ir.push_inst(bb, Some(ir_ty), op).1.unwrap()])
        }
        SemOp::Cmp {
            op,
            lhs,
            rhs,
        } => Ok(vec![
            ir.push_inst(
                bb,
                Some(IrType::Bool),
                InstOp::Cmp {
                    op: *op,
                    lhs: val_map[lhs.0 as usize][0],
                    rhs: val_map[rhs.0 as usize][0],
                },
            )
            .1
            .unwrap(),
        ]),
        SemOp::OptNone => {
            let ir_tys = res_ty.map(|t| slot_ir_types(t, structs)).unwrap_or_default();
            Ok(emit_const_zero_slots(ir, bb, &ir_tys))
        }
        SemOp::OptSome(v) => {
            let tag = ir.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(1)).1.unwrap();
            let mut out = vec![tag];
            let payload = &val_map[v.0 as usize];
            if payload.is_empty() {
                out.push(ir.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap());
            } else {
                out.extend_from_slice(payload);
            }
            Ok(out)
        }
        SemOp::OptIsSome(v) => {
            let tag = val_map[v.0 as usize][0];
            let zero = ir.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
            Ok(vec![
                ir.push_inst(
                    bb,
                    Some(IrType::Bool),
                    InstOp::Cmp {
                        op: CmpOp::Ne,
                        lhs: tag,
                        rhs: zero,
                    },
                )
                .1
                .unwrap(),
            ])
        }
        SemOp::OptUnwrap(v) => {
            let SemType::Optional(inner) = &sem.val_types[v.0 as usize] else {
                return Err("OptUnwrap on non-optional".into());
            };
            let inner_tys = slot_ir_types(inner, structs);
            Ok(val_map[v.0 as usize][1..]
                .iter()
                .zip(inner_tys)
                .map(|(&s, t)| ir.push_inst(bb, Some(t), InstOp::Copy(s)).1.unwrap())
                .collect())
        }
        SemOp::StructMake {
            def,
            fields,
        } => {
            let ir_tys = slot_ir_types(&SemType::Struct(*def), structs);
            let flat: Vec<ValId> =
                fields.iter().flat_map(|f| val_map[f.0 as usize].iter().copied()).collect();
            if flat.is_empty() {
                return Ok(emit_const_zero_slots(ir, bb, &ir_tys));
            }
            Ok(flat
                .into_iter()
                .zip(ir_tys)
                .map(|(s, t)| ir.push_inst(bb, Some(t), InstOp::Copy(s)).1.unwrap())
                .collect())
        }
        SemOp::FieldGet {
            base,
            field_idx,
        } => {
            let SemType::Struct(def) = sem.val_types[base.0 as usize] else {
                return Err("FieldGet on non-struct".into());
            };
            let (off, fty) = struct_field_slot_range(structs, def, *field_idx)?;
            let ir_tys = slot_ir_types(fty, structs);
            let start = usize::from(off);
            Ok(val_map[base.0 as usize][start..start + ir_tys.len()]
                .iter()
                .zip(ir_tys)
                .map(|(&s, t)| ir.push_inst(bb, Some(t), InstOp::Copy(s)).1.unwrap())
                .collect())
        }
        SemOp::FieldSet {
            base,
            field_idx,
            val,
        } => {
            let SemType::Struct(def) = sem.val_types[base.0 as usize] else {
                return Err("FieldSet on non-struct".into());
            };
            let (off, _) = struct_field_slot_range(structs, def, *field_idx)?;
            let mut slots = val_map[base.0 as usize].clone();
            let new_slots = &val_map[val.0 as usize];
            let start = usize::from(off);
            slots[start..start + new_slots.len()].copy_from_slice(new_slots);
            let ir_tys = slot_ir_types(&SemType::Struct(def), structs);
            Ok(slots
                .into_iter()
                .zip(ir_tys)
                .map(|(s, t)| ir.push_inst(bb, Some(t), InstOp::Copy(s)).1.unwrap())
                .collect())
        }
        SemOp::RefMake {
            def,
            fields,
        } => {
            let total_slots = slot_ir_types(&SemType::Struct(*def), structs).len();
            let size_bytes = u16::try_from(total_slots.max(1) * 8)
                .map_err(|_| "ref struct size exceeds u16::MAX".to_string())?;
            let (arc_mask, str_mask) = struct_fields_drop_masks(*def, structs)?;
            let obj = ir
                .push_inst(
                    bb,
                    Some(IrType::ArcHandle),
                    InstOp::ArcAlloc {
                        size_bytes,
                        arc_mask,
                        str_mask,
                    },
                )
                .1
                .unwrap();
            let sdef = structs.get(def).ok_or_else(|| format!("unknown struct {def:?}"))?;
            let mut off = 0u8;
            for (f_ty, &f_val) in sdef.fields.iter().zip(fields.iter()) {
                let f_slots = &val_map[f_val.0 as usize];
                if f_ty.needs_arc(structs) {
                    expand_retain(ir, bb, f_ty, f_slots, structs);
                }
                for (i, &s) in f_slots.iter().enumerate() {
                    ir.push_inst(
                        bb,
                        None,
                        InstOp::StoreField {
                            obj,
                            slot_off: off + i as u8,
                            val: s,
                        },
                    );
                }
                off = off.saturating_add(f_slots.len() as u8);
            }
            Ok(vec![obj])
        }
        SemOp::RefFieldGet {
            obj,
            field_idx,
        } => {
            let SemType::RefStruct(def) = sem.val_types[obj.0 as usize] else {
                return Err("RefFieldGet on non-RefStruct".into());
            };
            let (off, fty) = struct_field_slot_range(structs, def, *field_idx)?;
            let obj_v = val_map[obj.0 as usize][0];
            let ir_tys = slot_ir_types(fty, structs);
            let loaded: Vec<ValId> = ir_tys
                .into_iter()
                .enumerate()
                .map(|(i, t)| {
                    ir.push_inst(
                        bb,
                        Some(t),
                        InstOp::LoadField {
                            obj: obj_v,
                            slot_off: off + i as u8,
                        },
                    )
                    .1
                    .unwrap()
                })
                .collect();
            if fty.needs_arc(structs) {
                expand_retain(ir, bb, fty, &loaded, structs);
            }
            Ok(loaded)
        }
        SemOp::RefFieldSet {
            obj,
            field_idx,
            val,
        } => {
            let SemType::RefStruct(def) = sem.val_types[obj.0 as usize] else {
                return Err("RefFieldSet on non-RefStruct".into());
            };
            let (off, fty) = struct_field_slot_range(structs, def, *field_idx)?;
            let obj_v = val_map[obj.0 as usize][0];
            let new_slots = &val_map[val.0 as usize];
            let needs_arc = fty.needs_arc(structs);
            let old_slots = if needs_arc {
                expand_retain(ir, bb, fty, new_slots, structs);
                let ir_tys = slot_ir_types(fty, structs);
                Some(
                    ir_tys
                        .into_iter()
                        .enumerate()
                        .map(|(i, t)| {
                            ir.push_inst(
                                bb,
                                Some(t),
                                InstOp::LoadField {
                                    obj: obj_v,
                                    slot_off: off + i as u8,
                                },
                            )
                            .1
                            .unwrap()
                        })
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            };
            for (i, &s) in new_slots.iter().enumerate() {
                ir.push_inst(
                    bb,
                    None,
                    InstOp::StoreField {
                        obj: obj_v,
                        slot_off: off + i as u8,
                        val: s,
                    },
                );
            }
            if let Some(old) = old_slots {
                expand_drop(ir, bb, fty, &old, structs);
            }
            Ok(Vec::new())
        }
        SemOp::ArenaMake {
            def,
            fields,
        } => {
            let total_slots = slot_ir_types(&SemType::Struct(*def), structs).len();
            let size_bytes = u16::try_from(total_slots.max(1) * 8)
                .map_err(|_| "arena struct size exceeds u16::MAX".to_string())?;
            let ptr = ir
                .push_inst(
                    bb,
                    Some(IrType::ArenaPtr),
                    InstOp::ArenaAlloc {
                        size_bytes,
                        align_shift: 3,
                    },
                )
                .1
                .unwrap();
            let mut off = 0u8;
            for &f_val in fields {
                let f_slots = &val_map[f_val.0 as usize];
                for (i, &s) in f_slots.iter().enumerate() {
                    ir.push_inst(
                        bb,
                        None,
                        InstOp::StoreArenaField {
                            ptr,
                            slot_off: off + i as u8,
                            val: s,
                        },
                    );
                }
                off = off.saturating_add(f_slots.len() as u8);
            }
            Ok(vec![ptr])
        }
        SemOp::ArenaFieldGet {
            ptr,
            field_idx,
        } => {
            let SemType::ArenaStruct(def) = sem.val_types[ptr.0 as usize] else {
                return Err("ArenaFieldGet on non-ArenaStruct".into());
            };
            let (off, fty) = struct_field_slot_range(structs, def, *field_idx)?;
            let ptr_v = val_map[ptr.0 as usize][0];
            let ir_tys = slot_ir_types(fty, structs);
            Ok(ir_tys
                .into_iter()
                .enumerate()
                .map(|(i, t)| {
                    ir.push_inst(
                        bb,
                        Some(t),
                        InstOp::LoadArenaField {
                            ptr: ptr_v,
                            slot_off: off + i as u8,
                        },
                    )
                    .1
                    .unwrap()
                })
                .collect())
        }
        SemOp::ArenaFieldSet {
            ptr,
            field_idx,
            val,
        } => {
            let SemType::ArenaStruct(def) = sem.val_types[ptr.0 as usize] else {
                return Err("ArenaFieldSet on non-ArenaStruct".into());
            };
            let (off, _) = struct_field_slot_range(structs, def, *field_idx)?;
            let ptr_v = val_map[ptr.0 as usize][0];
            for (i, &s) in val_map[val.0 as usize].iter().enumerate() {
                ir.push_inst(
                    bb,
                    None,
                    InstOp::StoreArenaField {
                        ptr: ptr_v,
                        slot_off: off + i as u8,
                        val: s,
                    },
                );
            }
            Ok(Vec::new())
        }
        SemOp::ArrNew {
            elem_ty,
        } => {
            let elem_slots = slot_ir_types(elem_ty, structs).len().max(1) as u8;
            let (arc_mask, str_mask) = drop_masks(elem_ty, structs)?;
            Ok(vec![
                ir.push_inst(
                    bb,
                    Some(IrType::ArcHandle),
                    InstOp::ArrayNew {
                        elem_slots,
                        arc_mask,
                        str_mask,
                    },
                )
                .1
                .unwrap(),
            ])
        }
        SemOp::ArrPush {
            arr,
            val,
        } => {
            let SemType::DynArray(elem_ty) = &sem.val_types[arr.0 as usize] else {
                return Err("ArrPush on non-DynArray".into());
            };
            let val_slots = &val_map[val.0 as usize];
            if elem_ty.needs_arc(structs) {
                expand_retain(ir, bb, elem_ty, val_slots, structs);
            }
            ir.push_inst(
                bb,
                None,
                InstOp::ArrayPush {
                    arr: val_map[arr.0 as usize][0],
                    vals: val_slots.clone(),
                },
            );
            Ok(Vec::new())
        }
        SemOp::ArrLen {
            arr,
        } => {
            let slots = &val_map[arr.0 as usize];
            let slice_meta = (slots.len() > 1).then(|| slots[1]);
            Ok(vec![
                ir.push_inst(
                    bb,
                    Some(IrType::I64),
                    InstOp::ArrayLen {
                        arr: slots[0],
                        slice_meta,
                    },
                )
                .1
                .unwrap(),
            ])
        }
        SemOp::ArrGet {
            arr,
            idx,
        } => {
            let (elem_ty, slice_meta) = match &sem.val_types[arr.0 as usize] {
                SemType::DynArray(e) => (e.as_ref(), None),
                SemType::Slice(e) => (e.as_ref(), Some(val_map[arr.0 as usize][1])),
                _ => return Err("ArrGet on non-array".into()),
            };
            let arr_v = val_map[arr.0 as usize][0];
            let idx_v = val_map[idx.0 as usize][0];
            let elem_ir_tys = slot_ir_types(elem_ty, structs);
            let loaded = if elem_ir_tys.len() == 1 && slice_meta.is_none() {
                vec![
                    ir.push_inst(
                        bb,
                        Some(elem_ir_tys[0]),
                        InstOp::ArrGet1 {
                            arr: arr_v,
                            idx: idx_v,
                        },
                    )
                    .1
                    .unwrap(),
                ]
            } else {
                emit_array_load(ir, bb, arr_v, slice_meta, idx_v, 0, &elem_ir_tys)
            };
            if elem_ty.needs_arc(structs) {
                expand_retain(ir, bb, elem_ty, &loaded, structs);
            }
            Ok(loaded)
        }
        SemOp::ArrSet {
            arr,
            idx,
            val,
        } => {
            let (elem_ty, slice_meta) = match &sem.val_types[arr.0 as usize] {
                SemType::DynArray(e) => (e.as_ref(), None),
                SemType::Slice(e) => (e.as_ref(), Some(val_map[arr.0 as usize][1])),
                _ => return Err("ArrSet on non-array".into()),
            };
            let arr_v = val_map[arr.0 as usize][0];
            let idx_v = val_map[idx.0 as usize][0];
            let new_slots = &val_map[val.0 as usize];
            let needs_arc = elem_ty.needs_arc(structs);
            let old_slots = if needs_arc {
                expand_retain(ir, bb, elem_ty, new_slots, structs);
                let elem_ir_tys = slot_ir_types(elem_ty, structs);
                Some(if elem_ir_tys.len() == 1 && slice_meta.is_none() {
                    vec![
                        ir.push_inst(
                            bb,
                            Some(elem_ir_tys[0]),
                            InstOp::ArrGet1 {
                                arr: arr_v,
                                idx: idx_v,
                            },
                        )
                        .1
                        .unwrap(),
                    ]
                } else {
                    emit_array_load(ir, bb, arr_v, slice_meta, idx_v, 0, &elem_ir_tys)
                })
            } else {
                None
            };
            if new_slots.len() == 1 && slice_meta.is_none() {
                ir.push_inst(
                    bb,
                    None,
                    InstOp::ArrSet1 {
                        arr: arr_v,
                        idx: idx_v,
                        val: new_slots[0],
                    },
                );
            } else {
                ir.push_inst(
                    bb,
                    None,
                    InstOp::ArrayStore {
                        arr: arr_v,
                        slice_meta,
                        idx: idx_v,
                        offset: 0,
                        vals: new_slots.clone(),
                    },
                );
            }
            if let Some(old) = old_slots {
                expand_drop(ir, bb, elem_ty, &old, structs);
            }
            Ok(Vec::new())
        }
        SemOp::ArrFieldGet {
            arr,
            idx,
            field_path,
        } => {
            let (elem_ty, slice_meta) = match &sem.val_types[arr.0 as usize] {
                SemType::DynArray(e) => (e.as_ref(), None),
                SemType::Slice(e) => (e.as_ref(), Some(val_map[arr.0 as usize][1])),
                _ => return Err("ArrFieldGet on non-array".into()),
            };
            let (off, fty) = resolve_elem_field_path(structs, elem_ty, field_path)?;
            let ir_tys = slot_ir_types(fty, structs);
            let loaded = emit_array_load(
                ir,
                bb,
                val_map[arr.0 as usize][0],
                slice_meta,
                val_map[idx.0 as usize][0],
                off,
                &ir_tys,
            );
            if fty.needs_arc(structs) {
                expand_retain(ir, bb, fty, &loaded, structs);
            }
            Ok(loaded)
        }
        SemOp::ArrFieldSet {
            arr,
            idx,
            field_path,
            val,
        } => {
            let (elem_ty, slice_meta) = match &sem.val_types[arr.0 as usize] {
                SemType::DynArray(e) => (e.as_ref(), None),
                SemType::Slice(e) => (e.as_ref(), Some(val_map[arr.0 as usize][1])),
                _ => return Err("ArrFieldSet on non-array".into()),
            };
            let (off, fty) = resolve_elem_field_path(structs, elem_ty, field_path)?;
            let arr_v = val_map[arr.0 as usize][0];
            let idx_v = val_map[idx.0 as usize][0];
            let new_slots = &val_map[val.0 as usize];
            let needs_arc = fty.needs_arc(structs);
            let old_slots = if needs_arc {
                expand_retain(ir, bb, fty, new_slots, structs);
                let ir_tys = slot_ir_types(fty, structs);
                Some(emit_array_load(ir, bb, arr_v, slice_meta, idx_v, off, &ir_tys))
            } else {
                None
            };
            ir.push_inst(
                bb,
                None,
                InstOp::ArrayStore {
                    arr: arr_v,
                    slice_meta,
                    idx: idx_v,
                    offset: off,
                    vals: new_slots.clone(),
                },
            );
            if let Some(old) = old_slots {
                expand_drop(ir, bb, fty, &old, structs);
            }
            Ok(Vec::new())
        }
        SemOp::ArrSlice {
            arr,
            lo,
            hi,
            flags,
        } => {
            let slots = &val_map[arr.0 as usize];
            let slice_meta = (slots.len() > 1).then(|| slots[1]);
            let out_meta = ir.new_val(IrType::I64, DEF_PARAM);
            let (iid, Some(out_arr)) = ir.push_inst(
                bb,
                Some(IrType::ArcHandle),
                InstOp::ArraySlice {
                    arr: slots[0],
                    slice_meta,
                    lo: lo.map(|v| val_map[v.0 as usize][0]),
                    hi: hi.map(|v| val_map[v.0 as usize][0]),
                    flags: *flags,
                    out_meta,
                },
            ) else {
                return Err("ArraySlice produced no value".into());
            };
            ir.val_defs[out_meta.0 as usize] = iid;
            Ok(vec![out_arr, out_meta])
        }
        SemOp::MapNew {
            key_ty,
            val_ty,
        } => {
            if is_fast_map(key_ty, val_ty) {
                Ok(vec![
                    ir.push_inst(
                        bb,
                        Some(IrType::ArcHandle),
                        InstOp::MapNew {
                            val_slots: 1,
                            key_kind: 0,
                        },
                    )
                    .1
                    .unwrap(),
                ])
            } else {
                let key_slots = slot_ir_types(key_ty, structs).len() as u8;
                let entry_w = key_slots + slot_ir_types(val_ty, structs).len().max(1) as u8;
                let (kam, ksm) = drop_masks(key_ty, structs)?;
                let (vam, vsm) = drop_masks(val_ty, structs)?;
                let (svam, svsm) = shift_drop_masks(vam, vsm, u32::from(key_slots))
                    .ok_or_else(|| "map entry exceeds 64-slot ARC drop mask limit".to_string())?;
                Ok(vec![
                    ir.push_inst(
                        bb,
                        Some(IrType::ArcHandle),
                        InstOp::ArrayNew {
                            elem_slots: entry_w,
                            arc_mask: kam | svam,
                            str_mask: ksm | svsm,
                        },
                    )
                    .1
                    .unwrap(),
                ])
            }
        }
        SemOp::MapLen {
            map,
        } => Ok(vec![
            ir.push_inst(
                bb,
                Some(IrType::I64),
                InstOp::ArrayLen {
                    arr: val_map[map.0 as usize][0],
                    slice_meta: None,
                },
            )
            .1
            .unwrap(),
        ]),
        SemOp::MapGet {
            map,
            key,
        } => {
            let SemType::Map {
                key: key_ty,
                val: val_ty,
            } = &sem.val_types[map.0 as usize]
            else {
                return Err("MapGet on non-Map".into());
            };
            let map_v = val_map[map.0 as usize][0];
            let key_slots = val_map[key.0 as usize].clone();
            if is_fast_map(key_ty, val_ty) {
                let vt = slot_ir_types(val_ty, structs)[0];
                let found_val = ir.new_val(IrType::Bool, DEF_PARAM);
                let (iid, Some(val)) = ir.push_inst(
                    bb,
                    Some(vt),
                    InstOp::MapGet {
                        map: map_v,
                        key: key_slots[0],
                        found_val,
                    },
                ) else {
                    return Err("MapGet produced no value".into());
                };
                ir.val_defs[found_val.0 as usize] = iid;
                let tag = ir.push_inst(bb, Some(IrType::I64), InstOp::Copy(found_val)).1.unwrap();
                return Ok(vec![tag, val]);
            }
            let key_w = slot_ir_types(key_ty, structs).len() as u8;
            let val_ir_tys = slot_ir_types(val_ty, structs);
            let opt_ir_tys = slot_ir_types(&SemType::Optional(val_ty.clone()), structs);
            let (idx, miss_bb, hit_bb, merge_bb) =
                emit_map_lookup_branch(ir, bb, map_v, key_slots, **key_ty == SemType::Str);

            let miss_args = emit_const_zero_slots(ir, miss_bb, &opt_ir_tys);
            ir.set_term(
                miss_bb,
                Terminator::Jump {
                    target: merge_bb,
                    args: miss_args,
                },
            );

            let tag_some = ir.push_inst(hit_bb, Some(IrType::I64), InstOp::ConstI64(1)).1.unwrap();
            let mut hit_args = vec![tag_some];
            if val_ir_tys.is_empty() {
                hit_args
                    .push(ir.push_inst(hit_bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap());
            } else {
                let loaded = emit_array_load(ir, hit_bb, map_v, None, idx, key_w, &val_ir_tys);
                if val_ty.needs_arc(structs) {
                    expand_retain(ir, hit_bb, val_ty, &loaded, structs);
                }
                hit_args.extend(loaded);
            }
            ir.set_term(
                hit_bb,
                Terminator::Jump {
                    target: merge_bb,
                    args: hit_args,
                },
            );

            *cur_bb = merge_bb;
            Ok(opt_ir_tys.into_iter().map(|t| ir.add_block_param(merge_bb, t)).collect())
        }
        SemOp::MapIndex {
            map,
            key,
        } => {
            let SemType::Map {
                key: key_ty,
                val: val_ty,
            } = &sem.val_types[map.0 as usize]
            else {
                return Err("MapIndex on non-Map".into());
            };
            let map_v = val_map[map.0 as usize][0];
            let key_slots = val_map[key.0 as usize].clone();
            if is_fast_map(key_ty, val_ty) {
                let vt = slot_ir_types(val_ty, structs)[0];
                let found_val = ir.new_val(IrType::Bool, DEF_PARAM);
                let (iid, Some(val)) = ir.push_inst(
                    bb,
                    Some(vt),
                    InstOp::MapGet {
                        map: map_v,
                        key: key_slots[0],
                        found_val,
                    },
                ) else {
                    return Err("MapGet produced no value".into());
                };
                ir.val_defs[found_val.0 as usize] = iid;
                return Ok(vec![val]);
            }
            let key_w = slot_ir_types(key_ty, structs).len() as u8;
            let val_ir_tys = slot_ir_types(val_ty, structs);
            let (idx, miss_bb, hit_bb, merge_bb) =
                emit_map_lookup_branch(ir, bb, map_v, key_slots, **key_ty == SemType::Str);

            let miss_args = emit_const_zero_slots(ir, miss_bb, &val_ir_tys);
            ir.set_term(
                miss_bb,
                Terminator::Jump {
                    target: merge_bb,
                    args: miss_args,
                },
            );

            let hit_args = emit_array_load(ir, hit_bb, map_v, None, idx, key_w, &val_ir_tys);
            if val_ty.needs_arc(structs) {
                expand_retain(ir, hit_bb, val_ty, &hit_args, structs);
            }
            ir.set_term(
                hit_bb,
                Terminator::Jump {
                    target: merge_bb,
                    args: hit_args,
                },
            );

            *cur_bb = merge_bb;
            Ok(val_ir_tys.into_iter().map(|t| ir.add_block_param(merge_bb, t)).collect())
        }
        SemOp::MapSet {
            map,
            key,
            val,
        } => {
            let SemType::Map {
                key: key_ty,
                val: val_ty,
            } = &sem.val_types[map.0 as usize]
            else {
                return Err("MapSet on non-Map".into());
            };
            let map_v = val_map[map.0 as usize][0];
            let key_slots = &val_map[key.0 as usize];
            let val_slots = &val_map[val.0 as usize];
            if is_fast_map(key_ty, val_ty) {
                ir.push_inst(
                    bb,
                    None,
                    InstOp::MapInsert {
                        map: map_v,
                        key: key_slots[0],
                        val: val_slots[0],
                    },
                );
                return Ok(Vec::new());
            }
            let key_w = key_slots.len() as u8;
            let (idx, miss_bb, hit_bb, merge_bb) =
                emit_map_lookup_branch(ir, bb, map_v, key_slots.clone(), **key_ty == SemType::Str);

            // Miss path: retain key and value, push new [key..., val...] entry.
            if key_ty.needs_arc(structs) {
                expand_retain(ir, miss_bb, key_ty, key_slots, structs);
            }
            if val_ty.needs_arc(structs) {
                expand_retain(ir, miss_bb, val_ty, val_slots, structs);
            }
            let mut entry = key_slots.clone();
            if val_slots.is_empty() {
                entry
                    .push(ir.push_inst(miss_bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap());
            } else {
                entry.extend_from_slice(val_slots);
            }
            ir.push_inst(
                miss_bb,
                None,
                InstOp::ArrayPush {
                    arr: map_v,
                    vals: entry,
                },
            );
            ir.set_term(
                miss_bb,
                Terminator::Jump {
                    target: merge_bb,
                    args: Vec::new(),
                },
            );

            // Hit path: retain new -> load old -> store new -> drop old.
            let val_ir_tys = slot_ir_types(val_ty, structs);
            let old_slots = if val_ty.needs_arc(structs) {
                expand_retain(ir, hit_bb, val_ty, val_slots, structs);
                Some(emit_array_load(ir, hit_bb, map_v, None, idx, key_w, &val_ir_tys))
            } else {
                None
            };
            if !val_slots.is_empty() {
                ir.push_inst(
                    hit_bb,
                    None,
                    InstOp::ArrayStore {
                        arr: map_v,
                        slice_meta: None,
                        idx,
                        offset: key_w,
                        vals: val_slots.clone(),
                    },
                );
            }
            if let Some(old) = old_slots {
                expand_drop(ir, hit_bb, val_ty, &old, structs);
            }
            ir.set_term(
                hit_bb,
                Terminator::Jump {
                    target: merge_bb,
                    args: Vec::new(),
                },
            );

            *cur_bb = merge_bb;
            Ok(Vec::new())
        }
        SemOp::MapNext {
            map,
            cursor,
        } => Ok(vec![
            ir.push_inst(
                bb,
                Some(IrType::I64),
                InstOp::MapNext {
                    map: val_map[map.0 as usize][0],
                    cursor: val_map[cursor.0 as usize][0],
                },
            )
            .1
            .unwrap(),
        ]),
        SemOp::MapEntryKey {
            map,
            entry_idx,
        } => {
            let SemType::Map {
                key: key_ty,
                ..
            } = &sem.val_types[map.0 as usize]
            else {
                return Err("MapEntryKey on non-Map".into());
            };
            let ir_tys = slot_ir_types(key_ty, structs);
            let loaded = emit_array_load(
                ir,
                bb,
                val_map[map.0 as usize][0],
                None,
                val_map[entry_idx.0 as usize][0],
                0,
                &ir_tys,
            );
            if key_ty.needs_arc(structs) {
                expand_retain(ir, bb, key_ty, &loaded, structs);
            }
            Ok(loaded)
        }
        SemOp::MapEntryVal {
            map,
            entry_idx,
        } => {
            let SemType::Map {
                key: key_ty,
                val: val_ty,
            } = &sem.val_types[map.0 as usize]
            else {
                return Err("MapEntryVal on non-Map".into());
            };
            let key_w = slot_ir_types(key_ty, structs).len() as u8;
            let ir_tys = slot_ir_types(val_ty, structs);
            let loaded = emit_array_load(
                ir,
                bb,
                val_map[map.0 as usize][0],
                None,
                val_map[entry_idx.0 as usize][0],
                key_w,
                &ir_tys,
            );
            if val_ty.needs_arc(structs) {
                expand_retain(ir, bb, val_ty, &loaded, structs);
            }
            Ok(loaded)
        }
        SemOp::LoadStr {
            text,
        } => {
            let len_val = ir.new_val(IrType::StrHi, DEF_PARAM);
            let (iid, Some(ptr)) = ir.push_inst(
                bb,
                Some(IrType::StrLo),
                InstOp::LoadStr {
                    text: text.clone(),
                    len_val,
                },
            ) else {
                return Err("LoadStr produced no value".into());
            };
            ir.val_defs[len_val.0 as usize] = iid;
            Ok(vec![ptr, len_val])
        }
        SemOp::CmpEqStr {
            lhs,
            rhs,
        } => {
            let l = &val_map[lhs.0 as usize];
            let r = &val_map[rhs.0 as usize];
            Ok(vec![
                ir.push_inst(
                    bb,
                    Some(IrType::Bool),
                    InstOp::CmpEqStr {
                        lhs: [l[0], l[1]],
                        rhs: [r[0], r[1]],
                    },
                )
                .1
                .unwrap(),
            ])
        }
        SemOp::StrLen(s) => {
            let sv = &val_map[s.0 as usize];
            Ok(vec![
                ir.push_inst(
                    bb,
                    Some(IrType::I64),
                    InstOp::StrLen {
                        src: [sv[0], sv[1]],
                    },
                )
                .1
                .unwrap(),
            ])
        }
        SemOp::StrConcat {
            lhs,
            rhs,
        } => {
            let l = &val_map[lhs.0 as usize];
            let r = &val_map[rhs.0 as usize];
            let hi_val = ir.new_val(IrType::StrHi, DEF_PARAM);
            let (iid, Some(lo_val)) = ir.push_inst(
                bb,
                Some(IrType::StrLo),
                InstOp::StrConcat {
                    lhs: [l[0], l[1]],
                    rhs: [r[0], r[1]],
                    hi_val,
                },
            ) else {
                return Err("StrConcat produced no value".into());
            };
            ir.val_defs[hi_val.0 as usize] = iid;
            Ok(vec![lo_val, hi_val])
        }
        SemOp::StrSlice {
            src,
            start,
            end,
        } => {
            let sv = &val_map[src.0 as usize];
            let hi_val = ir.new_val(IrType::StrHi, DEF_PARAM);
            let (iid, Some(lo_val)) = ir.push_inst(
                bb,
                Some(IrType::StrLo),
                InstOp::StrSlice {
                    src: [sv[0], sv[1]],
                    start: val_map[start.0 as usize][0],
                    end: val_map[end.0 as usize][0],
                    hi_val,
                },
            ) else {
                return Err("StrSlice produced no value".into());
            };
            ir.val_defs[hi_val.0 as usize] = iid;
            Ok(vec![lo_val, hi_val])
        }
        SemOp::FmtNew => {
            Ok(vec![ir.push_inst(bb, Some(IrType::ArcHandle), InstOp::FmtNew).1.unwrap()])
        }
        SemOp::FmtPush {
            buf,
            val,
            kind,
            spec_packed,
        } => {
            let v_slots = &val_map[val.0 as usize];
            let val_hi = (v_slots.len() > 1).then(|| v_slots[1]);
            ir.push_inst(
                bb,
                None,
                InstOp::FmtPush {
                    buf: val_map[buf.0 as usize][0],
                    val: v_slots[0],
                    val_hi,
                    kind: *kind,
                    spec_packed: *spec_packed,
                },
            );
            Ok(Vec::new())
        }
        SemOp::FmtFinish {
            buf,
        } => {
            let hi_val = ir.new_val(IrType::StrHi, DEF_PARAM);
            let (iid, Some(lo_val)) = ir.push_inst(
                bb,
                Some(IrType::StrLo),
                InstOp::FmtFinish {
                    buf: val_map[buf.0 as usize][0],
                    hi_val,
                },
            ) else {
                return Err("FmtFinish produced no value".into());
            };
            ir.val_defs[hi_val.0 as usize] = iid;
            Ok(vec![lo_val, hi_val])
        }
        SemOp::Call {
            callee,
            args,
        } => {
            let flat_args: Vec<ValId> =
                args.iter().flat_map(|v| val_map[v.0 as usize].iter().copied()).collect();
            let Some(rty) = res_ty else {
                ir.push_inst(
                    bb,
                    Some(IrType::Unit),
                    InstOp::Call {
                        callee: *callee,
                        args: flat_args,
                        extra_rets: Vec::new(),
                        ret_arc_mask: 0,
                        ret_str_mask: 0,
                    },
                );
                return Ok(Vec::new());
            };
            let ret_ir_tys = slot_ir_types(rty, structs);
            if ret_ir_tys.is_empty() {
                ir.push_inst(
                    bb,
                    Some(IrType::Unit),
                    InstOp::Call {
                        callee: *callee,
                        args: flat_args,
                        extra_rets: Vec::new(),
                        ret_arc_mask: 0,
                        ret_str_mask: 0,
                    },
                );
                return Ok(Vec::new());
            }
            let (ret_arc_mask, ret_str_mask) = drop_masks(rty, structs)?;
            let mut extra_rets = Vec::with_capacity(ret_ir_tys.len() - 1);
            for &t in &ret_ir_tys[1..] {
                extra_rets.push(ir.new_val(t, DEF_PARAM));
            }
            let (iid, Some(first)) = ir.push_inst(
                bb,
                Some(ret_ir_tys[0]),
                InstOp::Call {
                    callee: *callee,
                    args: flat_args,
                    extra_rets: extra_rets.clone(),
                    ret_arc_mask,
                    ret_str_mask,
                },
            ) else {
                return Err("Call produced no value".into());
            };
            for &er in &extra_rets {
                ir.val_defs[er.0 as usize] = iid;
            }
            let mut out = Vec::with_capacity(ret_ir_tys.len());
            out.push(first);
            out.extend(extra_rets);
            Ok(out)
        }
        SemOp::CallHost {
            name,
            args,
        } => {
            let flat_args: Vec<ValId> =
                args.iter().flat_map(|v| val_map[v.0 as usize].iter().copied()).collect();
            let ret_ir_tys = res_ty.map(|t| slot_ir_types(t, structs)).unwrap_or_default();
            match ret_ir_tys.as_slice() {
                [] => {
                    ir.push_inst(
                        bb,
                        None,
                        InstOp::CallHost {
                            name: name.clone(),
                            args: flat_args,
                            extra_ret: None,
                        },
                    );
                    Ok(Vec::new())
                }
                [t0] => Ok(vec![
                    ir.push_inst(
                        bb,
                        Some(*t0),
                        InstOp::CallHost {
                            name: name.clone(),
                            args: flat_args,
                            extra_ret: None,
                        },
                    )
                    .1
                    .unwrap(),
                ]),
                [t0, t1, ..] => {
                    let extra_ret = ir.new_val(*t1, DEF_PARAM);
                    let (iid, Some(first)) = ir.push_inst(
                        bb,
                        Some(*t0),
                        InstOp::CallHost {
                            name: name.clone(),
                            args: flat_args,
                            extra_ret: Some(extra_ret),
                        },
                    ) else {
                        return Err("CallHost produced no value".into());
                    };
                    ir.val_defs[extra_ret.0 as usize] = iid;
                    Ok(vec![first, extra_ret])
                }
            }
        }
        SemOp::RetainVal(v) => {
            expand_retain(ir, bb, &sem.val_types[v.0 as usize], &val_map[v.0 as usize], structs);
            Ok(Vec::new())
        }
        SemOp::DropVal(v) => {
            expand_drop(ir, bb, &sem.val_types[v.0 as usize], &val_map[v.0 as usize], structs);
            Ok(Vec::new())
        }
        SemOp::CtxPush(v) => {
            ir.push_inst(bb, None, InstOp::CtxPush(val_map[v.0 as usize][0]));
            Ok(Vec::new())
        }
        SemOp::CtxPop => Ok(vec![ir.push_inst(bb, Some(IrType::I64), InstOp::CtxPop).1.unwrap()]),
        SemOp::Nop => {
            ir.push_inst(bb, None, InstOp::Nop);
            Ok(Vec::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::FnId;
    use crate::ir::sem::SemStructDef;
    use crate::ir::verify::verify_ir;
    use crate::types::StructKind;

    fn item_struct_table() -> (SemStructTable, TypeDefId, TypeDefId) {
        let item_def = TypeDefId {
            module: ModuleId(0),
            index: 0,
        };
        let box_def = TypeDefId {
            module: ModuleId(0),
            index: 1,
        };
        let mut structs = SemStructTable::new();
        structs.insert(
            item_def,
            SemStructDef {
                fields: vec![SemType::Str, SemType::I64],
                kind: StructKind::Value,
            },
        );
        structs.insert(
            box_def,
            SemStructDef {
                fields: vec![SemType::Str],
                kind: StructKind::Ref,
            },
        );
        (structs, item_def, box_def)
    }

    #[test]
    fn expand_str_retain_and_drop() {
        let structs = SemStructTable::new();
        let mut sem = SemFunc::new(FnId(0), "str_test".into(), SemType::Unit);
        let bb = sem.new_block();
        let s = sem
            .push_inst(
                bb,
                Some(SemType::Str),
                SemOp::LoadStr {
                    text: "hi".into(),
                },
            )
            .1
            .unwrap();
        sem.push_inst(bb, None, SemOp::RetainVal(s));
        sem.push_inst(bb, None, SemOp::DropVal(s));
        sem.set_term(
            bb,
            SemTerminator::Return {
                val: None,
            },
        );

        verify_ir(&sem, &structs).unwrap();
        let ir = expand_slots(&sem, &structs).unwrap();

        assert!(ir.insts.iter().any(|i| matches!(i.op, InstOp::LoadStr { .. })));
        assert!(ir.insts.iter().any(|i| matches!(i.op, InstOp::StrRetain(_))));
        assert!(ir.insts.iter().any(|i| matches!(i.op, InstOp::StrRelease(_))));
    }

    #[test]
    fn expand_optional_str_ops_and_drop() {
        let structs = SemStructTable::new();
        let opt_str = SemType::Optional(Box::new(SemType::Str));
        let mut sem = SemFunc::new(FnId(0), "opt_str_test".into(), SemType::Bool);
        let bb = sem.new_block();

        let none_v = sem.push_inst(bb, Some(opt_str.clone()), SemOp::OptNone).1.unwrap();
        let s = sem
            .push_inst(
                bb,
                Some(SemType::Str),
                SemOp::LoadStr {
                    text: "ok".into(),
                },
            )
            .1
            .unwrap();
        let some_v = sem.push_inst(bb, Some(opt_str), SemOp::OptSome(s)).1.unwrap();
        let is_some = sem.push_inst(bb, Some(SemType::Bool), SemOp::OptIsSome(some_v)).1.unwrap();
        let unwrapped = sem.push_inst(bb, Some(SemType::Str), SemOp::OptUnwrap(some_v)).1.unwrap();
        sem.push_inst(bb, None, SemOp::DropVal(none_v));
        sem.push_inst(bb, None, SemOp::DropVal(some_v));
        sem.push_inst(bb, None, SemOp::DropVal(unwrapped));
        sem.set_term(
            bb,
            SemTerminator::Return {
                val: Some(is_some),
            },
        );

        verify_ir(&sem, &structs).unwrap();
        let ir = expand_slots(&sem, &structs).unwrap();

        let str_releases =
            ir.insts.iter().filter(|i| matches!(i.op, InstOp::StrRelease(_))).count();
        assert_eq!(str_releases, 3);
    }

    #[test]
    fn expand_struct_item_drop_and_arr_get() {
        let (structs, item_def, _) = item_struct_table();
        let item_ty = SemType::Struct(item_def);
        let mut sem = SemFunc::new(FnId(0), "item_test".into(), SemType::Unit);
        let bb = sem.new_block();

        let s = sem
            .push_inst(
                bb,
                Some(SemType::Str),
                SemOp::LoadStr {
                    text: "a".into(),
                },
            )
            .1
            .unwrap();
        let n = sem.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(42)).1.unwrap();
        let item = sem
            .push_inst(
                bb,
                Some(item_ty.clone()),
                SemOp::StructMake {
                    def: item_def,
                    fields: vec![s, n],
                },
            )
            .1
            .unwrap();
        let arr = sem
            .push_inst(
                bb,
                Some(SemType::DynArray(Box::new(item_ty.clone()))),
                SemOp::ArrNew {
                    elem_ty: item_ty.clone(),
                },
            )
            .1
            .unwrap();
        sem.push_inst(
            bb,
            None,
            SemOp::ArrPush {
                arr,
                val: item,
            },
        );
        let idx = sem.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(0)).1.unwrap();
        let got = sem
            .push_inst(
                bb,
                Some(item_ty),
                SemOp::ArrGet {
                    arr,
                    idx,
                },
            )
            .1
            .unwrap();
        sem.push_inst(bb, None, SemOp::DropVal(got));
        sem.push_inst(bb, None, SemOp::DropVal(arr));
        sem.set_term(
            bb,
            SemTerminator::Return {
                val: None,
            },
        );

        verify_ir(&sem, &structs).unwrap();
        let ir = expand_slots(&sem, &structs).unwrap();

        // ArrPush retains item's str, ArrGet retains loaded item's str.
        let str_retains = ir.insts.iter().filter(|i| matches!(i.op, InstOp::StrRetain(_))).count();
        assert_eq!(str_retains, 2);
        assert!(ir.insts.iter().any(|i| matches!(i.op, InstOp::StrRelease(_))));
        assert!(ir.insts.iter().any(|i| matches!(i.op, InstOp::Release(_))));
    }

    #[test]
    fn expand_overwrite_retains_new_and_drops_old() {
        let (structs, item_def, box_def) = item_struct_table();
        let item_ty = SemType::Struct(item_def);
        let mut sem = SemFunc::new(FnId(0), "overwrite_test".into(), SemType::Unit);
        let bb = sem.new_block();

        let s = sem
            .push_inst(
                bb,
                Some(SemType::Str),
                SemOp::LoadStr {
                    text: "v".into(),
                },
            )
            .1
            .unwrap();
        let n = sem.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(1)).1.unwrap();
        let item = sem
            .push_inst(
                bb,
                Some(item_ty.clone()),
                SemOp::StructMake {
                    def: item_def,
                    fields: vec![s, n],
                },
            )
            .1
            .unwrap();
        let arr = sem
            .push_inst(
                bb,
                Some(SemType::DynArray(Box::new(item_ty.clone()))),
                SemOp::ArrNew {
                    elem_ty: item_ty.clone(),
                },
            )
            .1
            .unwrap();
        let idx = sem.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(0)).1.unwrap();
        sem.push_inst(
            bb,
            None,
            SemOp::ArrSet {
                arr,
                idx,
                val: item,
            },
        );

        let map = sem
            .push_inst(
                bb,
                Some(SemType::Map {
                    key: Box::new(SemType::Str),
                    val: Box::new(SemType::Str),
                }),
                SemOp::MapNew {
                    key_ty: SemType::Str,
                    val_ty: SemType::Str,
                },
            )
            .1
            .unwrap();
        sem.push_inst(
            bb,
            None,
            SemOp::MapSet {
                map,
                key: s,
                val: s,
            },
        );

        let ref_obj = sem
            .push_inst(
                bb,
                Some(SemType::RefStruct(box_def)),
                SemOp::RefMake {
                    def: box_def,
                    fields: vec![s],
                },
            )
            .1
            .unwrap();
        sem.push_inst(
            bb,
            None,
            SemOp::RefFieldSet {
                obj: ref_obj,
                field_idx: 0,
                val: s,
            },
        );
        sem.set_term(
            bb,
            SemTerminator::Return {
                val: None,
            },
        );

        verify_ir(&sem, &structs).unwrap();
        let ir = expand_slots(&sem, &structs).unwrap();

        // ArrSet: retain new -> ArrayLoad old -> ArrayStore new -> StrRelease old
        let arr_store_pos = ir
            .insts
            .iter()
            .position(|i| {
                matches!(
                    i.op,
                    InstOp::ArrayStore {
                        offset: 0,
                        ..
                    }
                )
            })
            .unwrap();
        assert!(ir.insts[..arr_store_pos].iter().any(|i| matches!(i.op, InstOp::StrRetain(_))));
        assert!(ir.insts[..arr_store_pos].iter().any(|i| matches!(i.op, InstOp::ArrayLoad { .. })));
        assert!(
            ir.insts[arr_store_pos + 1..].iter().any(|i| matches!(i.op, InstOp::StrRelease(_)))
        );

        // RefFieldSet: retain new -> LoadField old -> StoreField new -> StrRelease old
        let store_field_positions: Vec<usize> = ir
            .insts
            .iter()
            .enumerate()
            .filter_map(|(idx, i)| matches!(i.op, InstOp::StoreField { .. }).then_some(idx))
            .collect();
        let last_store = *store_field_positions.last().unwrap();
        assert!(ir.insts[..last_store].iter().any(|i| matches!(i.op, InstOp::LoadField { .. })));
        assert!(ir.insts[last_store + 1..].iter().any(|i| matches!(i.op, InstOp::StrRelease(_))));
    }
}
