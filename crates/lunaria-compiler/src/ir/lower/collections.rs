//! Array and slice literal, indexing, and slicing lowering.

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::ir::sem::{SemOp, SemType, SliceRange};
use crate::types::Type;

impl<'a> Lowerer<'a> {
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
        let Some(elem_ty) = lower_type(&elem) else {
            return Ok(None);
        };
        let arr_sem = SemType::DynArray(Box::new(elem_ty.clone()));
        let arr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(arr_sem),
                SemOp::ArrNew {
                    elem_ty,
                },
            )
            .1
            .unwrap();
        for &eid in self.module.arena.slice(elems) {
            let actual = self.expr_type(eid);
            self.check_elem_type(&actual, &elem)?;
            let Some(val) = self.lower_expr_as(eid, &elem)?.and_then(|v| v.val) else {
                return Ok(None);
            };
            self.func.push_inst(
                self.cur_bb,
                None,
                SemOp::ArrPush {
                    arr,
                    val,
                },
            );
        }
        Ok(Some(LoweredVal::new(arr, arr_ty)))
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
        let Some(elem_ty) = lower_type(&elem) else {
            return Ok(None);
        };
        let arr_sem = SemType::DynArray(Box::new(elem_ty.clone()));
        let slice_sem = SemType::Slice(Box::new(elem_ty.clone()));
        let arr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(arr_sem),
                SemOp::ArrNew {
                    elem_ty,
                },
            )
            .1
            .unwrap();
        for &eid in self.module.arena.slice(elems) {
            let Some(val) = self.lower_expr_as(eid, &elem)?.and_then(|v| v.val) else {
                return Ok(None);
            };
            self.func.push_inst(
                self.cur_bb,
                None,
                SemOp::ArrPush {
                    arr,
                    val,
                },
            );
        }
        let out = self
            .func
            .push_inst(
                self.cur_bb,
                Some(slice_sem),
                SemOp::ArrSlice {
                    arr,
                    from_slice: false,
                    range: SliceRange::Full,
                },
            )
            .1
            .unwrap();
        Ok(Some(LoweredVal::new(out, slice_ty)))
    }

    pub(super) fn lower_index(
        &mut self,
        object: AstId,
        index: AstId,
    ) -> Result<Option<LoweredVal>, String> {
        // Slice creation (`a[lo..hi]`, `a[lo..=hi]`, `a[..]`)
        let slice_range = match *self.module.arena.get(index) {
            AstNode::FullRange => Some((false, None)),
            AstNode::Binary {
                op: BinOp::Range,
                lhs,
                rhs,
            } => Some((false, Some((lhs, rhs)))),
            AstNode::Binary {
                op: BinOp::RangeInclusive,
                lhs,
                rhs,
            } => Some((true, Some((lhs, rhs)))),
            _ => None,
        };
        if let Some((inclusive, bounds)) = slice_range {
            return self.lower_slice_creation(object, inclusive, bounds);
        }

        if let Type::Map(key_ty, val_ty) = self.expr_type(object) {
            return self.lower_map_index(object, index, &key_ty, &val_ty);
        }

        let elem = match self.expr_type(object) {
            Type::DynArray(elem) | Type::Slice(elem) => *elem,
            _ => return Ok(None),
        };
        let Some(arr) = self.lower_scalar(object)? else {
            return Ok(None);
        };
        if !self.expr_type(index).is_int() {
            return Err("array indices and slice endpoints must be integers".into());
        }
        let Some(idx) = self.lower_scalar(index)? else {
            return Ok(None);
        };
        let Some(et) = lower_type(&elem) else {
            return Ok(None);
        };
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(et),
                SemOp::ArrGet {
                    arr,
                    idx,
                },
            )
            .1
            .map(|v| LoweredVal::new(v, elem)))
    }

    fn lower_slice_creation(
        &mut self,
        object: AstId,
        inclusive: bool,
        bounds: Option<(AstId, AstId)>,
    ) -> Result<Option<LoweredVal>, String> {
        let obj_ty = self.expr_type(object);
        let (from_slice, elem_ty) = match obj_ty {
            Type::DynArray(elem) => (false, *elem),
            Type::Slice(elem) => (true, *elem),
            _ => return Ok(None),
        };
        let Some(arr) = self.lower_scalar(object)? else {
            return Ok(None);
        };
        let range = if let Some((l_ast, h_ast)) = bounds {
            if !self.expr_type(l_ast).is_int() || !self.expr_type(h_ast).is_int() {
                return Err("array indices and slice endpoints must be integers".into());
            }
            let (Some(lo), Some(hi)) = (self.lower_scalar(l_ast)?, self.lower_scalar(h_ast)?)
            else {
                return Ok(None);
            };
            if inclusive {
                SliceRange::Inclusive {
                    lo,
                    hi,
                }
            } else {
                SliceRange::Exclusive {
                    lo,
                    hi,
                }
            }
        } else {
            SliceRange::Full
        };
        let Some(elem_sem) = lower_type(&elem_ty) else {
            return Ok(None);
        };
        let slice_sem = SemType::Slice(Box::new(elem_sem));
        let out = self
            .func
            .push_inst(
                self.cur_bb,
                Some(slice_sem),
                SemOp::ArrSlice {
                    arr,
                    from_slice,
                    range,
                },
            )
            .1
            .unwrap();
        Ok(Some(LoweredVal::new(out, Type::Slice(Box::new(elem_ty)))))
    }
}
