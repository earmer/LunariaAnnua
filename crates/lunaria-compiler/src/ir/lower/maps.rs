//! Map lowering (`MapNew`, `MapLit`, `MapFind`/`MapGet`, `m.get(k)`, general map insert, map index assign).

use lunaria_syntax::{AssignOp, AstId, AstNode, AstRange};

use super::opt_val::OptVal;
use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::ir::{BlockId, CmpOp, DEF_PARAM, InstOp, IrType, Terminator, ValId};
use crate::types::Type;

pub(super) struct MapKey<'a> {
    pub ty: &'a Type,
    pub vals: Vec<ValId>,
}

impl<'a> Lowerer<'a> {
    pub(super) fn emit_new_map(&mut self, key_ty: &Type, val_ty: &Type) -> Result<ValId, String> {
        if key_ty.is_int() && (val_ty.is_int() || val_ty.is_float() || *val_ty == Type::Bool) {
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::ArcHandle),
                    InstOp::MapNew {
                        val_slots: 1,
                        key_kind: 0,
                    },
                )
                .1
                .unwrap());
        }
        let key_slots = self.type_slots(key_ty);
        let entry_w = key_slots + self.type_slots(val_ty).max(1);
        let (kam, ksm) = self.type_drop_masks(key_ty)?;
        let (vam, vsm) = self.type_drop_masks(val_ty)?;
        let (svam, svsm) = Self::shift_drop_masks(vam, vsm, u32::from(key_slots))
            .ok_or_else(|| "map entry exceeds 64-slot ARC drop mask limit".to_string())?;
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::ArcHandle),
                InstOp::ArrayNew {
                    elem_slots: entry_w,
                    arc_mask: kam | svam,
                    str_mask: ksm | svsm,
                },
            )
            .1
            .unwrap())
    }

    pub(super) fn emit_general_map_insert(
        &mut self,
        map: ValId,
        key_ty: &Type,
        key_vals: Vec<ValId>,
        val_ty: &Type,
        val_vals: Vec<ValId>,
    ) {
        self.emit_map_write_at(
            map,
            MapKey {
                ty: key_ty,
                vals: key_vals,
            },
            val_ty,
            None,
            &val_vals,
            None,
        );
    }

    pub(super) fn emit_map_write_at(
        &mut self,
        map: ValId,
        key: MapKey<'_>,
        val_ty: &Type,
        field: Option<(u8, &Type)>,
        rhs: &[ValId],
        compound: Option<(AssignOp, IrType)>,
    ) {
        let (off, ty) = field.unwrap_or((0, val_ty));
        let val_width = usize::from(self.type_slots(val_ty).max(1));
        let field_off = key.vals.len() as u8 + off;
        let (idx, miss_bb, hit_bb, done_bb) =
            self.emit_map_lookup_branch(map, key.vals.clone(), *key.ty == Type::Str);

        // Miss path: insert a new `[key..., value...]` entry (zero-padding sibling fields if partial).
        self.cur_bb = miss_bb;
        let miss_vals = if let Some((op, ir_ty)) = compound {
            let zero = self.func.push_inst(miss_bb, Some(ir_ty), InstOp::ConstI64(0)).1.unwrap();
            vec![self.emit_assign_binop(op, zero, rhs[0], ty, ir_ty)]
        } else {
            rhs.to_vec()
        };
        self.emit_str_retains(key.ty, &key.vals);
        self.emit_str_retains(ty, &miss_vals);
        let mut entry = key.vals;
        let end = usize::from(off) + miss_vals.len();
        entry.extend((0..off).map(|_| self.emit_const_i64(0)));
        entry.extend(miss_vals);
        if end < val_width {
            entry.extend((end..val_width).map(|_| self.emit_const_i64(0)));
        }
        self.func.push_inst(
            miss_bb,
            None,
            InstOp::ArrayPush {
                arr: map,
                vals: entry,
            },
        );
        self.func.set_term(
            miss_bb,
            Terminator::Jump {
                target: done_bb,
                args: Vec::new(),
            },
        );

        // Hit path: update the target slots in-place, releasing any overwritten string after storing.
        self.cur_bb = hit_bb;
        let hit_vals = if let Some((op, ir_ty)) = compound {
            let lhs = self.emit_array_load(hit_bb, map, None, idx, field_off, &[ir_ty]).unwrap()[0];
            vec![self.emit_assign_binop(op, lhs, rhs[0], ty, ir_ty)]
        } else {
            rhs.to_vec()
        };
        let old_str = if *ty == Type::Str {
            self.emit_array_load(hit_bb, map, None, idx, field_off, &[IrType::StrLo, IrType::StrHi])
        } else {
            None
        };
        self.emit_str_retains(ty, &hit_vals);
        self.func.push_inst(
            hit_bb,
            None,
            InstOp::ArrayStore {
                arr: map,
                slice_meta: None,
                idx,
                offset: field_off,
                vals: hit_vals,
            },
        );
        if let Some(old) = old_str {
            self.func.push_inst(hit_bb, None, InstOp::StrRelease([old[0], old[1]]));
        }
        self.func.set_term(
            hit_bb,
            Terminator::Jump {
                target: done_bb,
                args: Vec::new(),
            },
        );

        self.cur_bb = done_bb;
    }

    pub(super) fn lower_map_lit(
        &mut self,
        expr_id: AstId,
        entries: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let map_ty = self.expr_type(expr_id);
        let Type::Map(ref key_ty, ref val_ty) = map_ty else {
            return Ok(None);
        };
        let key_ty = (**key_ty).clone();
        let val_ty = (**val_ty).clone();
        let fast_int_map =
            key_ty.is_int() && (val_ty.is_int() || val_ty.is_float() || val_ty == Type::Bool);
        let map = self.emit_new_map(&key_ty, &val_ty)?;
        for &eid in self.module.arena.slice(entries) {
            let AstNode::MapEntry {
                key,
                value,
            } = *self.module.arena.get(eid)
            else {
                return Ok(None);
            };
            if fast_int_map {
                let Some(k) = self.lower_scalar(key)? else {
                    return Ok(None);
                };
                let Some(v) = self.lower_scalar(value)? else {
                    return Ok(None);
                };
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    InstOp::MapInsert {
                        map,
                        key: k,
                        val: v,
                    },
                );
            } else {
                let Some(kval) = self.lower_expr_as(key, &key_ty)? else {
                    return Ok(None);
                };
                let Some(vval) = self.lower_expr_as(value, &val_ty)? else {
                    return Ok(None);
                };
                self.emit_general_map_insert(map, &key_ty, kval.slots, &val_ty, vval.slots);
            }
        }
        Ok(Some(LoweredVal::scalar(map, map_ty)))
    }

    pub(super) fn emit_map_lookup_branch(
        &mut self,
        map: ValId,
        key_vals: Vec<ValId>,
        is_str: bool,
    ) -> (ValId, BlockId, BlockId, BlockId) {
        let idx = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::I64),
                InstOp::MapFind {
                    map,
                    key_vals,
                    is_str,
                },
            )
            .1
            .unwrap();
        let neg1 = self.emit_const_i64(-1);
        let missing = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::Bool),
                InstOp::Cmp {
                    op: CmpOp::Eq,
                    lhs: idx,
                    rhs: neg1,
                },
            )
            .1
            .unwrap();
        let miss_bb = self.func.new_block();
        let hit_bb = self.func.new_block();
        let merge_bb = self.func.new_block();
        self.func.set_term(
            self.cur_bb,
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

    pub(super) fn lower_map_index(
        &mut self,
        object: AstId,
        index: AstId,
        key_ty: &Type,
        val_ty: &Type,
    ) -> Result<Option<LoweredVal>, String> {
        let Some(map) = self.lower_scalar(object)? else {
            return Ok(None);
        };
        if key_ty.is_int() && (val_ty.is_int() || val_ty.is_float() || *val_ty == Type::Bool) {
            let Some(key) = self.lower_scalar(index)? else {
                return Ok(None);
            };
            let Some(vt) = lower_type(self.checked, val_ty) else {
                return Ok(None);
            };
            let found_val = self.func.new_val(IrType::Bool, DEF_PARAM);
            let (iid, res) = self.func.push_inst(
                self.cur_bb,
                Some(vt),
                InstOp::MapGet {
                    map,
                    key,
                    found_val,
                },
            );
            self.func.val_defs[found_val.0 as usize] = iid;
            return Ok(res.map(|v| LoweredVal::scalar(v, val_ty.clone())));
        }
        let Some(kval) = self.lower_expr_as(index, key_ty)? else {
            return Ok(None);
        };
        let key_w = self.type_slots(key_ty);
        let val_w = self.type_slots(val_ty).max(1);
        let (idx, miss_bb, hit_bb, merge_bb) =
            self.emit_map_lookup_branch(map, kval.slots, *key_ty == Type::Str);

        let miss_args: Vec<ValId> = (0..val_w)
            .map(|_| {
                self.func.push_inst(miss_bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap()
            })
            .collect();
        self.func.set_term(
            miss_bb,
            Terminator::Jump {
                target: merge_bb,
                args: miss_args,
            },
        );

        let val_slot_tys = self.slot_ir_types(val_ty);
        let Some(hit_args) = self.emit_array_load(hit_bb, map, None, idx, key_w, &val_slot_tys)
        else {
            return Ok(None);
        };
        self.func.set_term(
            hit_bb,
            Terminator::Jump {
                target: merge_bb,
                args: hit_args,
            },
        );

        self.cur_bb = merge_bb;
        if val_w == 1 {
            let vt = lower_type(self.checked, val_ty).unwrap_or(IrType::I64);
            let out = self.func.add_block_param(merge_bb, vt);
            return Ok(Some(LoweredVal::scalar(out, val_ty.clone())));
        }
        let out: Vec<ValId> =
            val_slot_tys.into_iter().map(|vt| self.func.add_block_param(merge_bb, vt)).collect();
        Ok(Some(LoweredVal::multi(out, val_ty.clone())))
    }

    pub(super) fn lower_assign_map_index(
        &mut self,
        object: AstId,
        index: AstId,
        value: AstId,
        key_ty: &Type,
        val_ty: &Type,
    ) -> Result<bool, String> {
        let Some(map) = self.lower_scalar(object)? else {
            return Ok(false);
        };
        if key_ty.is_int() && (val_ty.is_int() || val_ty.is_float() || *val_ty == Type::Bool) {
            let Some(key) = self.lower_scalar(index)? else {
                return Ok(false);
            };
            let Some(val) = self.lower_scalar(value)? else {
                return Ok(false);
            };
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::MapInsert {
                    map,
                    key,
                    val,
                },
            );
            return Ok(true);
        }
        let Some(kval) = self.lower_expr_as(index, key_ty)? else {
            return Ok(false);
        };
        let Some(vval) = self.lower_expr_as(value, val_ty)? else {
            return Ok(false);
        };
        self.emit_general_map_insert(map, key_ty, kval.slots, val_ty, vval.slots);
        Ok(true)
    }

    pub(super) fn lower_map_get_call(
        &mut self,
        object: AstId,
        key_ast: AstId,
        key_ty: &Type,
        val_ty: &Type,
    ) -> Result<Option<LoweredVal>, String> {
        let Some(map) = self.lower_scalar(object)? else {
            return Ok(None);
        };
        let Some(kval) = self.lower_expr_as(key_ast, key_ty)? else {
            return Ok(None);
        };
        let key_w = self.type_slots(key_ty);
        let val_w = self.type_slots(val_ty).max(1);
        let opt_w = OptVal::total_slots(usize::from(val_w));
        let (idx, miss_bb, hit_bb, merge_bb) =
            self.emit_map_lookup_branch(map, kval.slots, *key_ty == Type::Str);
        let miss_args = self.opt_none_in(miss_bb, val_ty).into_slots();
        self.func.set_term(
            miss_bb,
            Terminator::Jump {
                target: merge_bb,
                args: miss_args,
            },
        );
        let val_slot_tys = self.slot_ir_types(val_ty);
        let Some(val_slots) = self.emit_array_load(hit_bb, map, None, idx, key_w, &val_slot_tys)
        else {
            return Ok(None);
        };
        let hit_args = self.opt_some_in(hit_bb, val_slots, val_ty).into_slots();
        self.func.set_term(
            hit_bb,
            Terminator::Jump {
                target: merge_bb,
                args: hit_args,
            },
        );
        let mut out = Vec::with_capacity(opt_w);
        for _ in 0..opt_w {
            out.push(self.func.add_block_param(merge_bb, IrType::I64));
        }
        self.cur_bb = merge_bb;
        Ok(Some(LoweredVal::multi(out, Type::Optional(Box::new(val_ty.clone())))))
    }
}
