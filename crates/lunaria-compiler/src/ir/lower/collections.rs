//! Array literal and indexing lowering.

use lunaria_syntax::{AstId, AstRange};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::ir::sem::{SemOp, SemType};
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

    pub(super) fn lower_index(
        &mut self,
        object: AstId,
        index: AstId,
    ) -> Result<Option<LoweredVal>, String> {
        if let Type::Map(key_ty, val_ty) = self.expr_type(object) {
            return self.lower_map_index(object, index, &key_ty, &val_ty);
        }

        let Type::DynArray(elem) = self.expr_type(object) else {
            return Ok(None);
        };
        let elem = *elem;
        let Some(arr) = self.lower_scalar(object)? else {
            return Ok(None);
        };
        if !self.expr_type(index).is_int() {
            return Err("array indices must be integers".into());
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
}
