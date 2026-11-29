//! Array and slice literal, indexing, and slicing lowering.

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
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
            && !matches!(expected, Type::Optional(_))
        {
            return Err(format!("expected `{expected}`, found `{actual}` in bytecode expression"));
        }
        Ok(())
    }

    pub(super) fn lower_array_lit(
        &mut self,
        expr_id: AstId,
        elems: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let arr_ty = self.expr_type(expr_id);
        let Type::DynArray(ref elem) = arr_ty else {
            return Ok(None);
        };
        let elem = (**elem).clone();
        let elem_slots = self.type_slots(&elem).max(1);
        let (arc_mask, str_mask) = self.type_drop_masks(&elem)?;
        let arr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::ArcHandle),
                InstOp::ArrayNew {
                    elem_slots,
                    arc_mask,
                    str_mask,
                },
            )
            .1
            .unwrap();
        for &eid in self.module.arena.slice(elems) {
            let actual = self.expr_type(eid);
            self.check_elem_type(&actual, &elem)?;
            let Some(val) = self.lower_expr_as(eid, &elem)? else {
                return Ok(None);
            };
            self.emit_str_retains(&elem, &val.slots);
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::ArrayPush {
                    arr,
                    vals: val.slots,
                },
            );
        }
        Ok(Some(LoweredVal::scalar(arr, arr_ty)))
    }

    pub(super) fn lower_slice_lit(
        &mut self,
        expr_id: AstId,
        elems: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let slice_ty = self.expr_type(expr_id);
        let Type::Slice(ref elem) = slice_ty else {
            return Ok(None);
        };
        let elem = (**elem).clone();
        let elem_slots = self.type_slots(&elem).max(1);
        let (arc_mask, str_mask) = self.type_drop_masks(&elem)?;
        let arr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::ArcHandle),
                InstOp::ArrayNew {
                    elem_slots,
                    arc_mask,
                    str_mask,
                },
            )
            .1
            .unwrap();
        for &eid in self.module.arena.slice(elems) {
            let Some(val) = self.lower_expr_as(eid, &elem)? else {
                return Ok(None);
            };
            self.emit_str_retains(&elem, &val.slots);
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::ArrayPush {
                    arr,
                    vals: val.slots,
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
        Ok(Some(LoweredVal::multi(vec![out_arr, out_meta], slice_ty)))
    }

    pub(super) fn lower_index(
        &mut self,
        object: AstId,
        index: AstId,
    ) -> Result<Option<LoweredVal>, String> {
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

        if let Type::Map(key_ty, val_ty) = self.expr_type(object) {
            return self.lower_map_index(object, index, &key_ty, &val_ty);
        }

        let (elem, arr, slice_meta) = match self.expr_type(object) {
            Type::DynArray(elem) => {
                let Some(a) = self.lower_scalar(object)? else {
                    return Ok(None);
                };
                (*elem, a, None)
            }
            Type::Slice(elem) => {
                let Some(lv) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                (*elem, lv.slots[0], Some(lv.slots[1]))
            }
            _ => return Ok(None),
        };
        if !self.expr_type(index).is_int() {
            return Err("array indices and slice endpoints must be integers".into());
        }
        let Some(idx) = self.lower_scalar(index)? else {
            return Ok(None);
        };
        let slots = self.type_slots(&elem).max(1);
        if slots == 1 {
            let Some(et) = lower_type(self.checked, &elem) else {
                return Ok(None);
            };
            let op = if let Some(meta) = slice_meta {
                InstOp::ArrayLoad {
                    arr,
                    slice_meta: Some(meta),
                    idx,
                    offset: 0,
                    extra_dsts: Vec::new(),
                }
            } else {
                InstOp::ArrGet1 {
                    arr,
                    idx,
                }
            };
            return Ok(self
                .func
                .push_inst(self.cur_bb, Some(et), op)
                .1
                .map(|v| LoweredVal::scalar(v, elem)));
        }

        if slice_meta.is_some() || !matches!(elem, Type::Struct(_)) {
            return Ok(self
                .emit_array_load(self.cur_bb, arr, slice_meta, idx, 0, slots)
                .map(|vs| LoweredVal::multi(vs, elem)));
        }

        let Type::Struct(id) = elem else {
            unreachable!()
        };
        let Some(s) = self.checked.get_struct(id) else {
            return Ok(None);
        };
        let mut slot_tys = Vec::with_capacity(slots as usize);
        for f in &s.fields {
            let fw = self.type_slots(&f.ty).max(1);
            if fw == 1 {
                slot_tys.push(lower_type(self.checked, &f.ty).unwrap_or(IrType::I64));
            } else {
                for _ in 0..fw {
                    slot_tys.push(IrType::I64);
                }
            }
        }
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
        for (off, ft) in slot_tys.into_iter().enumerate() {
            let v = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(ft),
                    InstOp::LoadOff {
                        ptr,
                        slot_off: off as u8,
                    },
                )
                .1
                .unwrap();
            vals.push(v);
        }
        Ok(Some(LoweredVal::multi(vals, elem)))
    }

    fn lower_slice_creation(
        &mut self,
        object: AstId,
        base_flags: u8,
        bounds: Option<(AstId, AstId)>,
    ) -> Result<Option<LoweredVal>, String> {
        let obj_ty = self.expr_type(object);
        let (arr, slice_meta, is_slice, elem_ty) = match obj_ty {
            Type::DynArray(elem) => {
                let Some(a) = self.lower_scalar(object)? else {
                    return Ok(None);
                };
                (a, None, false, *elem)
            }
            Type::Slice(elem) => {
                let Some(lv) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                (lv.slots[0], Some(lv.slots[1]), true, *elem)
            }
            _ => return Ok(None),
        };
        let (lo, hi) = if let Some((l_ast, h_ast)) = bounds {
            if !self.expr_type(l_ast).is_int() || !self.expr_type(h_ast).is_int() {
                return Err("array indices and slice endpoints must be integers".into());
            }
            let (Some(l), Some(h)) = (self.lower_scalar(l_ast)?, self.lower_scalar(h_ast)?) else {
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
        Ok(Some(LoweredVal::multi(vec![out_arr, out_meta], Type::Slice(Box::new(elem_ty)))))
    }
}
