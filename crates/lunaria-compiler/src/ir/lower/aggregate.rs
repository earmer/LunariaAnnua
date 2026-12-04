//! Aggregate expression lowering (value structs, allocated ref structs,
//! strings, and `str.slice`).

use lunaria_syntax::{AstId, AstNode, AstRange};

use super::{LoweredVal, Lowerer};
use crate::ir::ValId;
use crate::ir::sem::{SemOp, SemType};
use crate::types::{Type, TypeDefId};

impl<'a> Lowerer<'a> {
    pub(super) fn lower_str_concat(
        &mut self,
        lhs: AstId,
        rhs: AstId,
    ) -> Result<Option<LoweredVal>, String> {
        let (Some(lv), Some(rv)) = (self.lower_scalar(lhs)?, self.lower_scalar(rhs)?) else {
            return Ok(None);
        };
        let res = self
            .func
            .push_inst(
                self.cur_bb,
                Some(SemType::Str),
                SemOp::StrConcat {
                    lhs: lv,
                    rhs: rv,
                },
            )
            .1
            .unwrap();
        Ok(Some(LoweredVal::new(res, Type::Str)))
    }

    fn collect_struct_lit_fields(
        &mut self,
        id: TypeDefId,
        fields: AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        let Some(s) = self.checked.get_struct(id) else {
            return Ok(None);
        };
        let field_defs: Vec<(String, Type)> =
            s.fields.iter().map(|f| (f.name.clone(), f.ty.clone())).collect();
        let mut vals: Vec<Option<ValId>> = vec![None; field_defs.len()];
        for &fid in self.module.arena.slice(fields) {
            let AstNode::StructLitField {
                name,
                value,
            } = *self.module.arena.get(fid)
            else {
                return Ok(None);
            };
            let fname = self.module.interner.resolve(name);
            let Some((idx, (_, fty))) =
                field_defs.iter().enumerate().find(|(_, (n, _))| n == fname)
            else {
                return Ok(None);
            };
            let Some(fval) = self.lower_expr_as(value, fty)? else {
                return Ok(None);
            };
            let v = match fval.val {
                Some(v) => v,
                None => self.emit_const_null(SemType::Unit),
            };
            vals[idx] = Some(v);
        }
        for (idx, (_, fty)) in field_defs.iter().enumerate() {
            if vals[idx].is_none() {
                vals[idx] = Some(self.emit_default_val_non_empty(fty)?);
            }
        }
        Ok(Some(vals.into_iter().map(|v| v.unwrap()).collect()))
    }

    pub(super) fn lower_struct_lit(
        &mut self,
        expr_id: AstId,
        fields: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let ty = self.expr_type(expr_id);
        let Type::Struct(id) = ty else {
            return Ok(None);
        };
        let Some(field_vals) = self.collect_struct_lit_fields(id, fields)? else {
            return Ok(None);
        };
        let val = self
            .func
            .push_inst(
                self.cur_bb,
                Some(SemType::Struct(id)),
                SemOp::StructMake {
                    def: id,
                    fields: field_vals,
                },
            )
            .1
            .unwrap();
        Ok(Some(LoweredVal::new(val, ty)))
    }

    pub(super) fn lower_allocated_struct(
        &mut self,
        id: TypeDefId,
        fields: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let Some(field_vals) = self.collect_struct_lit_fields(id, fields)? else {
            return Ok(None);
        };
        let obj = self
            .func
            .push_inst(
                self.cur_bb,
                Some(SemType::RefStruct(id)),
                SemOp::RefMake {
                    def: id,
                    fields: field_vals,
                },
            )
            .1
            .unwrap();
        Ok(Some(LoweredVal::new(obj, Type::RefStruct(id))))
    }

    pub(super) fn lower_str_slice_call(
        &mut self,
        object: AstId,
        args: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let arg_ids: Vec<AstId> = self.module.arena.slice(args).to_vec();
        if arg_ids.len() != 2 {
            return Ok(None);
        }
        let Some(src) = self.lower_scalar(object)? else {
            return Ok(None);
        };
        let AstNode::CallArg {
            value: start_ast,
            ..
        } = *self.module.arena.get(arg_ids[0])
        else {
            return Ok(None);
        };
        let AstNode::CallArg {
            value: end_ast,
            ..
        } = *self.module.arena.get(arg_ids[1])
        else {
            return Ok(None);
        };
        let (Some(start), Some(end)) = (self.lower_scalar(start_ast)?, self.lower_scalar(end_ast)?)
        else {
            return Ok(None);
        };
        let res = self
            .func
            .push_inst(
                self.cur_bb,
                Some(SemType::Str),
                SemOp::StrSlice {
                    src,
                    start,
                    end,
                },
            )
            .1
            .unwrap();
        Ok(Some(LoweredVal::new(res, Type::Str)))
    }
}
