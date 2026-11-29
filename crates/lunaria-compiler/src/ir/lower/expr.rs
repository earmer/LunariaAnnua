//! Scalar expression lowering (`lower_expr` and category-specific helpers).

use lunaria_syntax::{AstId, AstNode, BinOp, Symbol, UnaryOp};

use super::helpers::to_cmp_op;
use super::types::lower_type;
use super::{EnvVal, Lowerer};
use crate::ir::{InstOp, IrType, Terminator, ValId};
use crate::types::Type;

impl<'a> Lowerer<'a> {
    pub(super) fn lower_expr(&mut self, expr_id: AstId) -> Result<Option<ValId>, String> {
        self.set_span(self.module.arena.span(expr_id));
        match *self.module.arena.get(expr_id) {
            AstNode::IntLit(v) => Ok(Some(self.emit_const_i64(v))),
            AstNode::FloatLit(v) => Ok(self
                .func
                .push_inst(self.cur_bb, Some(IrType::F64), InstOp::ConstF64(v.to_bits()))
                .1),
            AstNode::BoolLit(b) => {
                Ok(self.func.push_inst(self.cur_bb, Some(IrType::Bool), InstOp::ConstBool(b)).1)
            }
            AstNode::NilLit => {
                let ty = self.expr_type(expr_id);
                if matches!(
                    ty,
                    Type::Rid
                        | Type::RefStruct(_)
                        | Type::ArenaStruct(_)
                        | Type::DynArray(_)
                        | Type::Unknown
                ) {
                    Ok(Some(self.emit_const_i64(0)))
                } else {
                    Ok(None)
                }
            }
            AstNode::EnumShorthand {
                name,
            } => self.lower_enum_shorthand(expr_id, name),
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                if let Some(v) = self.env.get(name).and_then(EnvVal::as_scalar) {
                    return Ok(Some(v));
                }
                if let Some(cinfo) =
                    self.checked.module_consts.get(&(self.mod_id, name.to_string()))
                {
                    return self.lower_expr(cinfo.init);
                }
                Ok(None)
            }
            AstNode::Cast {
                expr,
                ..
            } => {
                let Some(val) = self.lower_expr(expr)? else {
                    return Ok(None);
                };
                let src_ty = self.expr_type(expr);
                let dst_ty = self.expr_type(expr_id);
                self.lower_scalar_cast(val, &src_ty, &dst_ty)
            }
            AstNode::FieldAccess {
                object,
                field,
            } => self.lower_field_access(expr_id, object, field),
            AstNode::Unary {
                op,
                operand,
            } => self.lower_unary(op, operand),
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => self.lower_binop(op, lhs, rhs),
            AstNode::Index {
                object,
                index,
            } => self.lower_index(object, index),
            AstNode::StructLit {
                fields,
                ..
            } => {
                let (id, is_arena) = match self.expr_type(expr_id) {
                    Type::RefStruct(id) => (id, false),
                    Type::ArenaStruct(id) => (id, true),
                    _ => return Ok(None),
                };
                self.lower_allocated_struct(id, is_arena, fields)
            }
            AstNode::MapLit {
                entries,
            } => self.lower_map_lit(expr_id, entries),
            AstNode::ArrayLit {
                elems,
            } => self.lower_array_lit(expr_id, elems),
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            } => self.lower_scalar_call(expr_id, callee, args),
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                let Some(val) = self.lower_expr(expr)? else {
                    return Ok(None);
                };
                self.func.push_inst(self.cur_bb, None, InstOp::CtxPush(val));
                if !self.lower_stmt(block)? {
                    return Ok(None);
                }
                self.func.push_inst(self.cur_bb, Some(IrType::I64), InstOp::CtxPop);
                Ok(Some(val))
            }
            ref node => Err(format!("unsupported expression {node:?}")),
        }
    }

    fn lower_enum_shorthand(
        &mut self,
        expr_id: AstId,
        name: Symbol,
    ) -> Result<Option<ValId>, String> {
        let Type::Enum(eid) = self.expr_type(expr_id) else {
            return Ok(None);
        };
        let vname = self.module.interner.resolve(name);
        let Some(tag) = self
            .checked
            .get_enum(eid)
            .and_then(|e| e.variants.iter().find(|v| v.name == vname))
            .map(|v| v.tag)
        else {
            return Ok(None);
        };
        Ok(Some(self.emit_const_i64(i64::from(tag))))
    }

    fn lower_unary(&mut self, op: UnaryOp, operand: AstId) -> Result<Option<ValId>, String> {
        let Some(val) = self.lower_expr(operand)? else {
            return Ok(None);
        };
        let ty = self.expr_type(operand);
        let Some(ir_ty) = lower_type(self.checked, &ty) else {
            return Ok(None);
        };
        let inst_op = match op {
            UnaryOp::Neg => InstOp::Neg {
                val,
                is_float: ty.is_float(),
            },
            UnaryOp::BitNot => InstOp::BitNot(val),
            UnaryOp::Not => InstOp::Not(val),
        };
        Ok(self.func.push_inst(self.cur_bb, Some(ir_ty), inst_op).1)
    }

    fn lower_field_access(
        &mut self,
        expr_id: AstId,
        object: AstId,
        _field: Symbol,
    ) -> Result<Option<ValId>, String> {
        use crate::checker::FieldAccessKind;

        let Some(kind) = self.checked.field_access_kind(self.mod_id, expr_id).cloned() else {
            return Ok(None);
        };
        match kind {
            FieldAccessKind::EnumVariant {
                tag,
                ..
            } => Ok(Some(self.emit_const_i64(i64::from(tag)))),
            FieldAccessKind::ModuleConst {
                module: target_mod,
                name,
            } => {
                let Some(cinfo) = self.checked.module_consts.get(&(target_mod, name)) else {
                    return Ok(None);
                };
                let saved_mod = self.mod_id;
                let saved_module = self.module;
                self.mod_id = target_mod;
                self.module = self.graph.get(target_mod);
                let res = self.lower_expr(cinfo.init);
                self.mod_id = saved_mod;
                self.module = saved_module;
                res
            }
            FieldAccessKind::BuiltinLen => {
                let obj_ty = self.expr_type(object);
                Ok(self.try_lower_len_field(object, &obj_ty)?.flatten())
            }
            FieldAccessKind::StructField {
                struct_ty,
                field,
            } => {
                let Some((off, slots)) = self.field_offset(&struct_ty, &field) else {
                    return Ok(None);
                };
                if let Some((base_ast, off, is_arena)) = self.resolve_mem_field(expr_id) {
                    let Some(obj) = self.lower_expr(base_ast)? else {
                        return Ok(None);
                    };
                    let fty =
                        lower_type(self.checked, &self.expr_type(expr_id)).unwrap_or(IrType::I64);
                    return Ok(Some(self.emit_mem_load(obj, off, is_arena, fty)));
                }
                // Scalarized local struct field (`item.priority` or `a.p.y`) -> direct ValId (0 instructions!).
                if let Some((oname, full_off)) = self.resolve_local_struct_field(expr_id)
                    && let Some(EnvVal::Struct(vs)) = self.env.get(&oname)
                {
                    return Ok(vs.get(full_off as usize).copied());
                }
                // Array element field (`a[parent].priority`) -> ElemAddr + LoadOff!
                if let AstNode::Index {
                    object: arr_ast,
                    index: idx_ast,
                } = *self.module.arena.get(object)
                    && matches!(self.expr_type(arr_ast), Type::DynArray(_))
                {
                    let Some(arr) = self.lower_expr(arr_ast)? else {
                        return Ok(None);
                    };
                    let Some(idx) = self.lower_expr(idx_ast)? else {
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
                    let fty =
                        lower_type(self.checked, &self.expr_type(expr_id)).unwrap_or(IrType::I64);
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(fty),
                            InstOp::LoadOff {
                                ptr,
                                slot_off: off,
                            },
                        )
                        .1);
                }
                Ok(None)
            }
            FieldAccessKind::ModuleFn(_)
            | FieldAccessKind::ModuleType(_)
            | FieldAccessKind::Method(_)
            | FieldAccessKind::OptionalField {
                ..
            }
            | FieldAccessKind::ErrorMessage => Ok(None),
        }
    }

    fn lower_binop(&mut self, op: BinOp, lhs: AstId, rhs: AstId) -> Result<Option<ValId>, String> {
        if matches!(op, BinOp::Range | BinOp::RangeInclusive) {
            return Ok(None);
        }
        if matches!(op, BinOp::And | BinOp::Or) {
            return self.lower_logical_binop(op, lhs, rhs);
        }
        if matches!(op, BinOp::Eq | BinOp::Ne) && self.expr_type(lhs) == Type::Str {
            let (Some(lv), Some(rv)) = (self.lower_struct_expr(lhs)?, self.lower_struct_expr(rhs)?)
            else {
                return Ok(None);
            };
            let eq = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::Bool),
                    InstOp::CmpEqStr {
                        lhs: [lv[0], lv[1]],
                        rhs: [rv[0], rv[1]],
                    },
                )
                .1
                .unwrap();
            return Ok(Some(if op == BinOp::Ne {
                self.func.push_inst(self.cur_bb, Some(IrType::Bool), InstOp::Not(eq)).1.unwrap()
            } else {
                eq
            }));
        }
        let lty = self.expr_type(lhs);
        // Fold `x + imm8` and `x - imm8` into `AddI64Imm` (hot-loop win).
        if !lty.is_float()
            && !lty.is_unsigned_int()
            && let AstNode::IntLit(k) = *self.module.arena.get(rhs)
        {
            let imm_opt = match op {
                BinOp::Add => i8::try_from(k).ok(),
                BinOp::Sub => k.checked_neg().and_then(|nk| i8::try_from(nk).ok()),
                _ => None,
            };
            if let Some(imm) = imm_opt {
                let Some(l) = self.lower_expr(lhs)? else {
                    return Ok(None);
                };
                return Ok(self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(IrType::I64),
                        InstOp::AddI64Imm {
                            lhs: l,
                            imm,
                        },
                    )
                    .1);
            }
        }
        let Some(l) = self.lower_expr(lhs)? else {
            return Ok(None);
        };
        let Some(r) = self.lower_expr(rhs)? else {
            return Ok(None);
        };
        let rty = self.expr_type(rhs);
        let is_unsigned = lty.is_unsigned_int() || rty.is_unsigned_int();
        if let Some((cmp, cl, cr)) = to_cmp_op(op, lty.is_float(), is_unsigned, l, r) {
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::Bool),
                    InstOp::Cmp {
                        op: cmp,
                        lhs: cl,
                        rhs: cr,
                    },
                )
                .1);
        }
        let Some(ir_ty) = lower_type(self.checked, &lty) else {
            return Ok(None);
        };
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(ir_ty),
                InstOp::BinOp {
                    op,
                    lhs: l,
                    rhs: r,
                    is_float: lty.is_float(),
                    is_unsigned,
                },
            )
            .1)
    }

    fn lower_logical_binop(
        &mut self,
        op: BinOp,
        lhs: AstId,
        rhs: AstId,
    ) -> Result<Option<ValId>, String> {
        let Some(l) = self.lower_expr(lhs)? else {
            return Ok(None);
        };
        if self.is_pure_bool_expr(rhs) {
            let Some(r) = self.lower_expr(rhs)? else {
                return Ok(None);
            };
            let bit = if op == BinOp::And {
                BinOp::BitAnd
            } else {
                BinOp::BitOr
            };
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::Bool),
                    InstOp::BinOp {
                        op: bit,
                        lhs: l,
                        rhs: r,
                        is_float: false,
                        is_unsigned: false,
                    },
                )
                .1);
        }
        let rhs_bb = self.func.new_block();
        let merge_bb = self.func.new_block();
        let res_param = self.func.add_block_param(merge_bb, IrType::Bool);
        if op == BinOp::And {
            let false_val = self
                .func
                .push_inst(self.cur_bb, Some(IrType::Bool), InstOp::ConstBool(false))
                .1
                .unwrap();
            self.func.set_term(
                self.cur_bb,
                Terminator::Branch {
                    cond: l,
                    then_bb: rhs_bb,
                    then_args: Vec::new(),
                    else_bb: merge_bb,
                    else_args: vec![false_val],
                },
            );
        } else {
            let true_val = self
                .func
                .push_inst(self.cur_bb, Some(IrType::Bool), InstOp::ConstBool(true))
                .1
                .unwrap();
            self.func.set_term(
                self.cur_bb,
                Terminator::Branch {
                    cond: l,
                    then_bb: merge_bb,
                    then_args: vec![true_val],
                    else_bb: rhs_bb,
                    else_args: Vec::new(),
                },
            );
        }
        self.cur_bb = rhs_bb;
        let Some(r) = self.lower_expr(rhs)? else {
            return Ok(None);
        };
        self.func.set_term(
            self.cur_bb,
            Terminator::Jump {
                target: merge_bb,
                args: vec![r],
            },
        );
        self.cur_bb = merge_bb;
        Ok(Some(res_param))
    }

    fn try_lower_len_field(
        &mut self,
        object: AstId,
        obj_ty: &Type,
    ) -> Result<Option<Option<ValId>>, String> {
        match obj_ty {
            Type::DynArray(_) | Type::Map(_, _) => {
                let Some(arr) = self.lower_expr(object)? else {
                    return Ok(Some(None));
                };
                Ok(Some(
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::ArrayLen {
                                arr,
                                slice_meta: None,
                            },
                        )
                        .1,
                ))
            }
            Type::Str => {
                let Some(vs) = self.lower_struct_expr(object)? else {
                    return Ok(Some(None));
                };
                Ok(Some(
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::StrLen {
                                src: [vs[0], vs[1]],
                            },
                        )
                        .1,
                ))
            }
            Type::Slice(_) => {
                let Some(vs) = self.lower_struct_expr(object)? else {
                    return Ok(Some(None));
                };
                Ok(Some(
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::ArrayLen {
                                arr: vs[0],
                                slice_meta: Some(vs[1]),
                            },
                        )
                        .1,
                ))
            }
            _ => Ok(None),
        }
    }
}
