//! Map lowering (`MapNew`, `MapLit`, `MapGet`, `MapIndex`, `MapSet`).

use lunaria_syntax::{AstId, AstNode, AstRange};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::ir::ValId;
use crate::ir::sem::{SemOp, SemType};
use crate::types::Type;

impl<'a> Lowerer<'a> {
    pub(super) fn emit_new_map(&mut self, key_ty: &Type, val_ty: &Type) -> Result<ValId, String> {
        let key_sem =
            lower_type(key_ty).ok_or_else(|| format!("cannot lower map key `{key_ty}`"))?;
        let val_sem =
            lower_type(val_ty).ok_or_else(|| format!("cannot lower map val `{val_ty}`"))?;
        let map_sem = SemType::Map {
            key: Box::new(key_sem.clone()),
            val: Box::new(val_sem.clone()),
        };
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(map_sem),
                SemOp::MapNew {
                    key_ty: key_sem,
                    val_ty: val_sem,
                },
            )
            .1
            .unwrap())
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
        let map = self.emit_new_map(&key_ty, &val_ty)?;
        for &eid in self.module.arena.slice(entries) {
            let AstNode::MapEntry {
                key,
                value,
            } = *self.module.arena.get(eid)
            else {
                return Ok(None);
            };
            let Some(kval) = self.lower_expr_as(key, &key_ty)?.and_then(|v| v.val) else {
                return Ok(None);
            };
            let Some(vval) = self.lower_expr_as(value, &val_ty)?.and_then(|v| v.val) else {
                return Ok(None);
            };
            self.func.push_inst(
                self.cur_bb,
                None,
                SemOp::MapSet {
                    map,
                    key: kval,
                    val: vval,
                },
            );
        }
        Ok(Some(LoweredVal::new(map, map_ty)))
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
        let Some(key) = self.lower_expr_as(index, key_ty)?.and_then(|v| v.val) else {
            return Ok(None);
        };
        let Some(vt) = lower_type(val_ty) else {
            return Ok(None);
        };
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(vt),
                SemOp::MapIndex {
                    map,
                    key,
                },
            )
            .1
            .map(|v| LoweredVal::new(v, val_ty.clone())))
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
        let Some(key) = self.lower_expr_as(index, key_ty)?.and_then(|v| v.val) else {
            return Ok(false);
        };
        let Some(val) = self.lower_expr_as(value, val_ty)?.and_then(|v| v.val) else {
            return Ok(false);
        };
        self.func.push_inst(
            self.cur_bb,
            None,
            SemOp::MapSet {
                map,
                key,
                val,
            },
        );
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
        let Some(key) = self.lower_expr_as(key_ast, key_ty)?.and_then(|v| v.val) else {
            return Ok(None);
        };
        let Some(vt) = lower_type(val_ty) else {
            return Ok(None);
        };
        let opt_sem = SemType::Optional(Box::new(vt));
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(opt_sem),
                SemOp::MapGet {
                    map,
                    key,
                },
            )
            .1
            .map(|v| LoweredVal::new(v, Type::Optional(Box::new(val_ty.clone())))))
    }
}
