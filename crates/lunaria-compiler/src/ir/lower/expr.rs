//! Unified single-track expression lowering (`lower_expr`, `lower_expr_as`, `lower_scalar`).

use lunaria_syntax::{AstId, AstNode, BinOp, Symbol, UnaryOp};

use super::helpers::to_cmp_op;
use super::opt_val::OptVal;
use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::FieldAccessKind;
use crate::ir::{InstOp, IrType, Terminator, ValId};
use crate::types::Type;

impl<'a> Lowerer<'a> {
    /// Lowers any expression and coerces it to `expected_ty` (e.g. `T -> ?T` and `nil -> ?T`).
    pub(super) fn lower_expr_as(
        &mut self,
        expr_id: AstId,
        expected_ty: &Type,
    ) -> Result<Option<LoweredVal>, String> {
        if let Type::Optional(inner) = expected_ty {
            if matches!(*self.module.arena.get(expr_id), AstNode::NilLit) {
                return Ok(Some(self.opt_none(inner)));
            }
            let Some(val) = self.lower_expr(expr_id)? else {
                return Ok(None);
            };
            if matches!(val.ty, Type::Optional(_)) {
                return Ok(Some(val));
            }
            return Ok(Some(self.opt_some(val, inner)));
        }
        self.lower_expr(expr_id)
    }

    /// Convenience helper for sites that require a single 1-slot `ValId` (conditions,
    /// indices, scalar operands, ARC handles).
    pub(super) fn lower_scalar(&mut self, expr_id: AstId) -> Result<Option<ValId>, String> {
        Ok(self.lower_expr(expr_id)?.and_then(LoweredVal::into_single))
    }

    /// Unified single-track expression lowerer for all 1-slot and multi-slot expressions.
    pub(super) fn lower_expr(&mut self, expr_id: AstId) -> Result<Option<LoweredVal>, String> {
        self.set_span(self.module.arena.span(expr_id));
        match *self.module.arena.get(expr_id) {
            AstNode::IntLit(v) => {
                let ty = self.expr_type(expr_id);
                Ok(Some(LoweredVal::scalar(self.emit_const_i64(v), ty)))
            }
            AstNode::FloatLit(v) => {
                let ty = self.expr_type(expr_id);
                Ok(self
                    .func
                    .push_inst(self.cur_bb, Some(IrType::F64), InstOp::ConstF64(v.to_bits()))
                    .1
                    .map(|val| LoweredVal::scalar(val, ty)))
            }
            AstNode::BoolLit(b) => Ok(self
                .func
                .push_inst(self.cur_bb, Some(IrType::Bool), InstOp::ConstBool(b))
                .1
                .map(|val| LoweredVal::scalar(val, Type::Bool))),
            AstNode::NilLit => {
                let ty = self.expr_type(expr_id);
                match ty {
                    Type::Optional(inner) => Ok(Some(self.opt_none(&inner))),
                    Type::Rid
                    | Type::RefStruct(_)
                    | Type::ArenaStruct(_)
                    | Type::DynArray(_)
                    | Type::Unknown => Ok(Some(LoweredVal::scalar(self.emit_const_i64(0), ty))),
                    _ => Ok(None),
                }
            }
            AstNode::StrLit(sym) => {
                let text = self.module.interner.resolve(sym).to_string();
                Ok(self.emit_load_str(text).map(|s| LoweredVal::multi(s.to_vec(), Type::Str)))
            }
            AstNode::FormatStr {
                parts,
            } => self.lower_fmt_string(parts),
            AstNode::EnumShorthand {
                name,
            } => self.lower_enum_shorthand(expr_id, name),
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                if let Some(lv) = self.env.get(name) {
                    return Ok(Some(lv.clone()));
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
                let Some(val) = self.lower_scalar(expr)? else {
                    return Ok(None);
                };
                let src_ty = self.expr_type(expr);
                let dst_ty = self.expr_type(expr_id);
                Ok(self
                    .lower_scalar_cast(val, &src_ty, &dst_ty)?
                    .map(|v| LoweredVal::scalar(v, dst_ty)))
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
            } => self.lower_binop(expr_id, op, lhs, rhs),
            AstNode::Index {
                object,
                index,
            } => self.lower_index(object, index),
            AstNode::StructLit {
                fields,
                ..
            } => match self.expr_type(expr_id) {
                Type::Struct(_) => self.lower_struct_lit(expr_id, fields),
                Type::RefStruct(id) => self.lower_allocated_struct(id, false, fields),
                Type::ArenaStruct(id) => self.lower_allocated_struct(id, true, fields),
                _ => Ok(None),
            },
            AstNode::MapLit {
                entries,
            } => self.lower_map_lit(expr_id, entries),
            AstNode::ArrayLit {
                elems,
            } => match self.expr_type(expr_id) {
                Type::Slice(_) => self.lower_slice_lit(expr_id, elems),
                Type::DynArray(_) => self.lower_array_lit(expr_id, elems),
                _ => Ok(None),
            },
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            } => self.lower_call(expr_id, callee, args),
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                let Some(val) = self.lower_scalar(expr)? else {
                    return Ok(None);
                };
                self.func.push_inst(self.cur_bb, None, InstOp::CtxPush(val));
                if !self.lower_stmt(block)? {
                    return Ok(None);
                }
                self.func.push_inst(self.cur_bb, Some(IrType::I64), InstOp::CtxPop);
                Ok(Some(LoweredVal::scalar(val, self.expr_type(expr))))
            }
            ref node => Err(format!("unsupported expression {node:?}")),
        }
    }

    fn lower_enum_shorthand(
        &mut self,
        expr_id: AstId,
        name: Symbol,
    ) -> Result<Option<LoweredVal>, String> {
        let ty = self.expr_type(expr_id);
        let Type::Enum(eid) = ty else {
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
        Ok(Some(LoweredVal::scalar(self.emit_const_i64(i64::from(tag)), ty)))
    }

    fn lower_unary(&mut self, op: UnaryOp, operand: AstId) -> Result<Option<LoweredVal>, String> {
        let Some(val) = self.lower_scalar(operand)? else {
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
        let out_ty = if op == UnaryOp::Not {
            Type::Bool
        } else {
            ty
        };
        Ok(self
            .func
            .push_inst(self.cur_bb, Some(ir_ty), inst_op)
            .1
            .map(|v| LoweredVal::scalar(v, out_ty)))
    }

    fn lower_field_access(
        &mut self,
        expr_id: AstId,
        object: AstId,
        _field: Symbol,
    ) -> Result<Option<LoweredVal>, String> {
        let Some(kind) = self.checked.field_access_kind(self.mod_id, expr_id).cloned() else {
            return Ok(None);
        };
        let field_ty = self.expr_type(expr_id);
        match kind {
            FieldAccessKind::EnumVariant {
                tag,
                ..
            } => Ok(Some(LoweredVal::scalar(self.emit_const_i64(i64::from(tag)), field_ty))),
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
                Ok(self
                    .try_lower_len_field(object, &obj_ty)?
                    .flatten()
                    .map(|v| LoweredVal::scalar(v, Type::I64)))
            }
            FieldAccessKind::StructField {
                struct_ty,
                field,
            } => {
                let Some((off, slots)) = self.field_offset(&struct_ty, &field) else {
                    return Ok(None);
                };
                let w = self.type_slots(&field_ty).max(1);
                if let Some((base_ast, mem_off, is_arena)) = self.resolve_mem_field(expr_id) {
                    let Some(obj) = self.lower_scalar(base_ast)? else {
                        return Ok(None);
                    };
                    if w == 1 {
                        let fty = lower_type(self.checked, &field_ty).unwrap_or(IrType::I64);
                        let v = self.emit_mem_load(obj, mem_off, is_arena, fty);
                        return Ok(Some(LoweredVal::scalar(v, field_ty)));
                    }
                    let (am, sm) = self.type_drop_masks(&field_ty)?;
                    let out = (0..w)
                        .map(|i| {
                            let ir_ty = if (am & (1u64 << i)) != 0 {
                                IrType::ArcHandle
                            } else if (sm & (1u64 << i)) != 0 {
                                IrType::StrLo
                            } else if i > 0 && (sm & (1u64 << (i - 1))) != 0 {
                                IrType::StrHi
                            } else {
                                IrType::I64
                            };
                            self.emit_mem_load(obj, mem_off + i, is_arena, ir_ty)
                        })
                        .collect();
                    return Ok(Some(LoweredVal::multi(out, field_ty)));
                }
                // Scalarized local struct field (`item.priority` or `a.p.y`) -> direct ValId(s).
                if let Some((oname, full_off)) = self.resolve_local_struct_field(expr_id)
                    && let Some(lv) = self.env.get(&oname)
                {
                    let start = full_off as usize;
                    let end = start + w as usize;
                    if end <= lv.slots.len() {
                        return Ok(Some(LoweredVal::multi(
                            lv.slots[start..end].to_vec(),
                            field_ty,
                        )));
                    }
                }
                // Array element field (`a[parent].priority`) -> ElemAddr + LoadOff!
                if let AstNode::Index {
                    object: arr_ast,
                    index: idx_ast,
                } = *self.module.arena.get(object)
                    && matches!(self.expr_type(arr_ast), Type::DynArray(_))
                {
                    let Some(arr) = self.lower_scalar(arr_ast)? else {
                        return Ok(None);
                    };
                    let Some(idx) = self.lower_scalar(idx_ast)? else {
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
                    if w == 1 {
                        let fty = lower_type(self.checked, &field_ty).unwrap_or(IrType::I64);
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
                            .1
                            .map(|v| LoweredVal::scalar(v, field_ty)));
                    }
                    let out = (0..w)
                        .map(|i| {
                            self.func
                                .push_inst(
                                    self.cur_bb,
                                    Some(IrType::I64),
                                    InstOp::LoadOff {
                                        ptr,
                                        slot_off: off + i,
                                    },
                                )
                                .1
                                .unwrap()
                        })
                        .collect();
                    return Ok(Some(LoweredVal::multi(out, field_ty)));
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

    fn lower_binop(
        &mut self,
        expr_id: AstId,
        op: BinOp,
        lhs: AstId,
        rhs: AstId,
    ) -> Result<Option<LoweredVal>, String> {
        if matches!(op, BinOp::Range | BinOp::RangeInclusive) {
            return Ok(None);
        }
        if op == BinOp::Coalesce {
            return self.lower_coalesce(lhs, rhs);
        }
        if matches!(op, BinOp::And | BinOp::Or) {
            return Ok(self
                .lower_logical_binop(op, lhs, rhs)?
                .map(|v| LoweredVal::scalar(v, Type::Bool)));
        }
        if op == BinOp::Add && self.expr_type(lhs) == Type::Str {
            return self.lower_str_concat(lhs, rhs);
        }
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let lhs_is_nil = matches!(*self.module.arena.get(lhs), AstNode::NilLit);
            let rhs_is_nil = matches!(*self.module.arena.get(rhs), AstNode::NilLit);
            let opt_ast = if rhs_is_nil && matches!(self.expr_type(lhs), Type::Optional(_)) {
                Some(lhs)
            } else if lhs_is_nil && matches!(self.expr_type(rhs), Type::Optional(_)) {
                Some(rhs)
            } else {
                None
            };
            if let Some(opt_expr) = opt_ast {
                let Some(opt_lv) = self.lower_expr(opt_expr)? else {
                    return Ok(None);
                };
                let cmp = if op == BinOp::Eq {
                    self.opt_is_none(opt_lv)
                } else {
                    self.opt_is_some(opt_lv)
                };
                return Ok(cmp.map(|v| LoweredVal::scalar(v, Type::Bool)));
            }
        }
        if matches!(op, BinOp::Eq | BinOp::Ne) && self.expr_type(lhs) == Type::Str {
            let (Some(lv), Some(rv)) = (self.lower_expr(lhs)?, self.lower_expr(rhs)?) else {
                return Ok(None);
            };
            let eq = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::Bool),
                    InstOp::CmpEqStr {
                        lhs: [lv.slots[0], lv.slots[1]],
                        rhs: [rv.slots[0], rv.slots[1]],
                    },
                )
                .1
                .unwrap();
            let res = if op == BinOp::Ne {
                self.func.push_inst(self.cur_bb, Some(IrType::Bool), InstOp::Not(eq)).1.unwrap()
            } else {
                eq
            };
            return Ok(Some(LoweredVal::scalar(res, Type::Bool)));
        }

        let Some(l) = self.lower_scalar(lhs)? else {
            return Ok(None);
        };
        let Some(r) = self.lower_scalar(rhs)? else {
            return Ok(None);
        };
        let lty = self.expr_type(lhs);
        let rty = self.expr_type(rhs);
        let is_unsigned = lty.is_unsigned_int() || rty.is_unsigned_int();
        if let Some((cmp_op, cl, cr)) = to_cmp_op(op, lty.is_float(), is_unsigned, l, r) {
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::Bool),
                    InstOp::Cmp {
                        op: cmp_op,
                        lhs: cl,
                        rhs: cr,
                    },
                )
                .1
                .map(|v| LoweredVal::scalar(v, Type::Bool)));
        }
        if op == BinOp::Add
            && !lty.is_float()
            && let AstNode::IntLit(k) = *self.module.arena.get(rhs)
            && let Ok(imm) = i8::try_from(k)
        {
            let ir_ty = if is_unsigned {
                IrType::U64
            } else {
                IrType::I64
            };
            let res_ty = self.expr_type(expr_id);
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(ir_ty),
                    InstOp::AddI64Imm {
                        lhs: l,
                        imm,
                    },
                )
                .1
                .map(|v| LoweredVal::scalar(v, res_ty)));
        }
        let ir_ty = if lty.is_float() {
            IrType::F64
        } else if is_unsigned {
            IrType::U64
        } else {
            IrType::I64
        };
        let res_ty = self.expr_type(expr_id);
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
            .1
            .map(|v| LoweredVal::scalar(v, res_ty)))
    }

    fn lower_coalesce(&mut self, lhs: AstId, rhs: AstId) -> Result<Option<LoweredVal>, String> {
        let Some(opt_lv) = self.lower_expr(lhs)? else {
            return Ok(None);
        };
        let Some((tag, payload)) = OptVal::unpack(opt_lv) else {
            return Ok(None);
        };
        let inner_ty = payload.ty.clone();
        let rhs_bb = self.func.new_block();
        let merge_bb = self.func.new_block();
        let merge_params: Vec<ValId> = payload
            .slots
            .iter()
            .map(|&v| {
                let ir_ty = self.func.val_types[v.0 as usize];
                self.func.add_block_param(merge_bb, ir_ty)
            })
            .collect();
        self.func.set_term(
            self.cur_bb,
            Terminator::Branch {
                cond: tag,
                then_bb: merge_bb,
                then_args: payload.slots,
                else_bb: rhs_bb,
                else_args: Vec::new(),
            },
        );
        self.cur_bb = rhs_bb;
        let Some(rhs_lv) = self.lower_expr_as(rhs, &inner_ty)? else {
            return Ok(None);
        };
        self.func.set_term(
            self.cur_bb,
            Terminator::Jump {
                target: merge_bb,
                args: rhs_lv.slots,
            },
        );
        self.cur_bb = merge_bb;
        Ok(Some(LoweredVal::multi(merge_params, inner_ty)))
    }

    fn lower_logical_binop(
        &mut self,
        op: BinOp,
        lhs: AstId,
        rhs: AstId,
    ) -> Result<Option<ValId>, String> {
        let Some(l) = self.lower_scalar(lhs)? else {
            return Ok(None);
        };
        if self.is_pure_bool_expr(rhs) {
            let Some(r) = self.lower_scalar(rhs)? else {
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
        let Some(r) = self.lower_scalar(rhs)? else {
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
                let Some(arr) = self.lower_scalar(object)? else {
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
                let Some(lv) = self.lower_expr(object)? else {
                    return Ok(Some(None));
                };
                Ok(Some(
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::StrLen {
                                src: [lv.slots[0], lv.slots[1]],
                            },
                        )
                        .1,
                ))
            }
            Type::Slice(_) => {
                let Some(lv) = self.lower_expr(object)? else {
                    return Ok(Some(None));
                };
                Ok(Some(
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::ArrayLen {
                                arr: lv.slots[0],
                                slice_meta: Some(lv.slots[1]),
                            },
                        )
                        .1,
                ))
            }
            _ => Ok(None),
        }
    }
}
