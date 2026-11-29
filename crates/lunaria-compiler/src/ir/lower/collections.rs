//! Array and slice literal, indexing, and slicing lowering.

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp};

use super::Lowerer;
use super::types::lower_type;
use crate::ir::{BlockId, DEF_PARAM, InstOp, IrType, ValId};
use crate::types::Type;

impl<'a> Lowerer<'a> {
    pub(super) fn emit_array_load(
        &mut self,
        bb: BlockId,
        arr: ValId,
        slice_meta: Option<ValId>,
        idx: ValId,
        offset: u8,
        slots: u8,
    ) -> Option<Vec<ValId>> {
        let mut extra_dsts = Vec::with_capacity(slots.saturating_sub(1) as usize);
        for _ in 1..slots {
            extra_dsts.push(self.func.new_val(IrType::I64, DEF_PARAM));
        }
        let (iid, Some(first)) = self.func.push_inst(
            bb,
            Some(IrType::I64),
            InstOp::ArrayLoad {
                arr,
                slice_meta,
                idx,
                offset,
                extra_dsts: extra_dsts.clone(),
            },
        ) else {
            return None;
        };
        for &d in &extra_dsts {
            self.func.val_defs[d.0 as usize] = iid;
        }
        let mut out = Vec::with_capacity(slots as usize);
        out.push(first);
        out.extend(extra_dsts);
        Some(out)
    }

    pub(super) fn check_elem_type(&self, actual: &Type, expected: &Type) -> Result<(), String> {
        if actual != expected
            && !(actual.is_int() && expected.is_int())
            && !(actual.is_float() && expected.is_float())
        {
            return Err(format!("expected `{expected}`, found `{actual}` in bytecode expression"));
        }
        Ok(())
    }

    pub(super) fn lower_array_lit(
        &mut self,
        expr_id: AstId,
        elems: AstRange,
    ) -> Result<Option<ValId>, String> {
        let Type::DynArray(elem) = self.expr_type(expr_id) else {
            return Ok(None);
        };
        let Some(et) = lower_type(self.checked, &elem) else {
            return Ok(None);
        };
        let (arc_mask, str_mask) = self.type_drop_masks(&elem)?;
        let arr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::ArcHandle),
                InstOp::ArrayNew {
                    elem_slots: et.slots().max(1),
                    arc_mask,
                    str_mask,
                },
            )
            .1
            .unwrap();
        for &eid in self.module.arena.slice(elems) {
            let actual = self.expr_type(eid);
            self.check_elem_type(&actual, &elem)?;
            let Some(vals) = self.lower_any_vals(eid, &elem)? else {
                return Ok(None);
            };
            self.emit_str_retains(&elem, &vals);
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::ArrayPush {
                    arr,
                    vals,
                },
            );
        }
        Ok(Some(arr))
    }

    pub(super) fn lower_slice_lit(
        &mut self,
        expr_id: AstId,
        elems: AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        let Type::Slice(elem) = self.expr_type(expr_id) else {
            return Ok(None);
        };
        let Some(et) = lower_type(self.checked, &elem) else {
            return Ok(None);
        };
        let (arc_mask, str_mask) = self.type_drop_masks(&elem)?;
        let arr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::ArcHandle),
                InstOp::ArrayNew {
                    elem_slots: et.slots().max(1),
                    arc_mask,
                    str_mask,
                },
            )
            .1
            .unwrap();
        for &eid in self.module.arena.slice(elems) {
            let Some(vals) = self.lower_any_vals(eid, &elem)? else {
                return Ok(None);
            };
            self.emit_str_retains(&elem, &vals);
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::ArrayPush {
                    arr,
                    vals,
                },
            );
        }
        let out_meta = self.func.new_val(IrType::I64, DEF_PARAM);
        let (iid, Some(out_arr)) = self.func.push_inst(
            self.cur_bb,
            Some(IrType::I64),
            InstOp::ArraySlice {
                arr,
                slice_meta: None,
                lo: None,
                hi: None,
                flags: 4,
                out_meta,
            },
        ) else {
            return Ok(None);
        };
        self.func.val_defs[out_meta.0 as usize] = iid;
        Ok(Some(vec![out_arr, out_meta]))
    }

    pub(super) fn lower_index(
        &mut self,
        object: AstId,
        index: AstId,
    ) -> Result<Option<ValId>, String> {
        if matches!(
            *self.module.arena.get(index),
            AstNode::FullRange
                | AstNode::Binary {
                    op: BinOp::Range | BinOp::RangeInclusive,
                    ..
                }
        ) {
            return Ok(None);
        }
        if let Type::Map(key_ty, val_ty) = self.expr_type(object) {
            return self.lower_map_index(object, index, &key_ty, &val_ty);
        }
        if let Type::Slice(elem) = self.expr_type(object) {
            if !self.expr_type(index).is_int() {
                return Err("array indices and slice endpoints must be integers".into());
            }
            let Some(sv) = self.lower_struct_expr(object)? else {
                return Ok(None);
            };
            let Some(idx) = self.lower_expr(index)? else {
                return Ok(None);
            };
            let Some(et) = lower_type(self.checked, &elem) else {
                return Ok(None);
            };
            if et.slots() != 1 {
                return Ok(None);
            }
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(et),
                    InstOp::ArrayLoad {
                        arr: sv[0],
                        slice_meta: Some(sv[1]),
                        idx,
                        offset: 0,
                        extra_dsts: Vec::new(),
                    },
                )
                .1);
        }
        let Type::DynArray(elem) = self.expr_type(object) else {
            return Ok(None);
        };
        if !self.expr_type(index).is_int() {
            return Err("array indices and slice endpoints must be integers".into());
        }
        let Some(et) = lower_type(self.checked, &elem) else {
            return Ok(None);
        };
        if et.slots() != 1 {
            return Ok(None);
        }
        let Some(arr) = self.lower_expr(object)? else {
            return Ok(None);
        };
        let Some(idx) = self.lower_expr(index)? else {
            return Ok(None);
        };
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(et),
                InstOp::ArrGet1 {
                    arr,
                    idx,
                },
            )
            .1)
    }

    pub(super) fn lower_struct_index(
        &mut self,
        object: AstId,
        index: AstId,
    ) -> Result<Option<Vec<ValId>>, String> {
        // Slice creation (`a[lo..hi]`, `a[lo..=hi]`, `a[..]`)
        let slice_flags = match *self.module.arena.get(index) {
            AstNode::FullRange => Some((4u8, None)),
            AstNode::Binary {
                op: BinOp::Range,
                lhs,
                rhs,
            } => Some((0u8, Some((lhs, rhs)))),
            AstNode::Binary {
                op: BinOp::RangeInclusive,
                lhs,
                rhs,
            } => Some((2u8, Some((lhs, rhs)))),
            _ => None,
        };
        if let Some((base_flags, bounds)) = slice_flags {
            return self.lower_slice_creation(object, base_flags, bounds);
        }

        let (elem, arr, slice_meta) = match self.expr_type(object) {
            Type::DynArray(elem) => {
                let Some(a) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                (*elem, a, None)
            }
            Type::Slice(elem) => {
                let Some(vs) = self.lower_struct_expr(object)? else {
                    return Ok(None);
                };
                (*elem, vs[0], Some(vs[1]))
            }
            _ => return Ok(None),
        };
        if !self.expr_type(index).is_int() {
            return Err("array indices and slice endpoints must be integers".into());
        }
        let slots = self.type_slots(&elem);
        if slots <= 1 && !matches!(elem, Type::Struct(_)) {
            return Ok(None);
        }
        let Some(idx) = self.lower_expr(index)? else {
            return Ok(None);
        };
        if slice_meta.is_some() || !matches!(elem, Type::Struct(_)) {
            return Ok(self.emit_array_load(self.cur_bb, arr, slice_meta, idx, 0, slots));
        }
        let Type::Struct(id) = elem else {
            unreachable!()
        };
        let Some(s) = self.checked.get_struct(id) else {
            return Ok(None);
        };
        let ptr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::Ptr),
                InstOp::ElemAddr {
                    arr,
                    idx,
                    stride_slots: slots,
                },
            )
            .1
            .unwrap();
        let mut vals = Vec::with_capacity(slots as usize);
        for off in 0..slots {
            let ft = lower_type(self.checked, &s.fields[off as usize].ty).unwrap_or(IrType::I64);
            let v = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(ft),
                    InstOp::LoadOff {
                        ptr,
                        slot_off: off,
                    },
                )
                .1
                .unwrap();
            vals.push(v);
        }
        Ok(Some(vals))
    }

    fn lower_slice_creation(
        &mut self,
        object: AstId,
        base_flags: u8,
        bounds: Option<(AstId, AstId)>,
    ) -> Result<Option<Vec<ValId>>, String> {
        let obj_ty = self.expr_type(object);
        let (arr, slice_meta, is_slice) = match obj_ty {
            Type::DynArray(_) => {
                let Some(a) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                (a, None, false)
            }
            Type::Slice(_) => {
                let Some(vs) = self.lower_struct_expr(object)? else {
                    return Ok(None);
                };
                (vs[0], Some(vs[1]), true)
            }
            _ => return Ok(None),
        };
        let (lo, hi) = if let Some((l_ast, h_ast)) = bounds {
            if !self.expr_type(l_ast).is_int() || !self.expr_type(h_ast).is_int() {
                return Err("array indices and slice endpoints must be integers".into());
            }
            let (Some(l), Some(h)) = (self.lower_expr(l_ast)?, self.lower_expr(h_ast)?) else {
                return Ok(None);
            };
            (Some(l), Some(h))
        } else {
            (None, None)
        };
        let out_meta = self.func.new_val(IrType::I64, DEF_PARAM);
        let (iid, Some(out_arr)) = self.func.push_inst(
            self.cur_bb,
            Some(IrType::ArcHandle),
            InstOp::ArraySlice {
                arr,
                slice_meta,
                lo,
                hi,
                flags: base_flags | u8::from(is_slice),
                out_meta,
            },
        ) else {
            return Ok(None);
        };
        self.func.val_defs[out_meta.0 as usize] = iid;
        Ok(Some(vec![out_arr, out_meta]))
    }
}
