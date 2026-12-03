//! Unified single-track expression lowering (`lower_expr`, `lower_expr_as`, `lower_scalar`).

use lunaria_syntax::{AstId, AstNode, BinOp, Symbol, UnaryOp};

use super::helpers::to_cmp_op;
use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::FieldAccessKind;
use crate::ir::sem::{SemOp, SemTerminator, SemType};
use crate::ir::{CmpOp, ValId};
use crate::types::Type;

impl<'a> Lowerer<'a> {
    /// Lowers any expression and coerces it to `expected_ty` (e.g. `T -> ?T` and `nil -> ?T`).
    pub(super) fn lower_expr_as(
        &mut self,
        expr_id: AstId,
        expected_ty: &Type,
    ) -> Result<Option<LoweredVal>, String> {
        if let Type::Optional(inner) = expected_ty {
            let Some(opt_sem) = lower_type(expected_ty) else {
                return Ok(None);
            };
            if matches!(*self.module.arena.get(expr_id), AstNode::NilLit) {
                let v = self.func.push_inst(self.cur_bb, Some(opt_sem), SemOp::OptNone).1.unwrap();
                return Ok(Some(LoweredVal::new(v, expected_ty.clone())));
            }
            let Some(val) = self.lower_expr(expr_id)? else {
                return Ok(None);
            };
            if matches!(val.ty, Type::Optional(_)) {
                return Ok(Some(val));
            }
            let inner_val = match val.val {
                Some(v) => v,
                None => self.emit_const_null(SemType::Unit),
            };
            let _ = inner;
            let wrapped = self
                .func
                .push_inst(self.cur_bb, Some(opt_sem), SemOp::OptSome(inner_val))
                .1
                .unwrap();
            return Ok(Some(LoweredVal::new(wrapped, expected_ty.clone())));
        }
        let Some(mut lv) = self.lower_expr(expr_id)? else {
            return Ok(None);
        };
        if expected_ty.is_int()
            && let Some(v) = lv.val
            && let Some(target_sem) = lower_type(expected_ty)
        {
            lv.val = Some(self.coerce_int_sem_type(v, &target_sem));
        }
        Ok(Some(lv))
    }

    /// Convenience helper for sites that require a non-unit `ValId` (conditions,
    /// indices, scalar operands, ARC handles, strings, value structs).
    pub(super) fn lower_scalar(&mut self, expr_id: AstId) -> Result<Option<ValId>, String> {
        Ok(self.lower_expr(expr_id)?.and_then(|val| val.single()))
    }

    /// Unified single-track expression lowerer for all value expressions.
    pub(super) fn lower_expr(&mut self, expr_id: AstId) -> Result<Option<LoweredVal>, String> {
        self.set_span(self.module.arena.span(expr_id));
        match *self.module.arena.get(expr_id) {
            AstNode::IntLit(v) => {
                let ty = self.expr_type(expr_id);
                let val = if lower_type(&ty) == Some(SemType::U64) {
                    self.emit_const_u64(v as u64)
                } else {
                    self.emit_const_i64(v)
                };
                Ok(Some(LoweredVal::new(val, ty)))
            }
            AstNode::FloatLit(v) => {
                let ty = self.expr_type(expr_id);
                Ok(self
                    .func
                    .push_inst(self.cur_bb, Some(SemType::F64), SemOp::ConstF64(v.to_bits()))
                    .1
                    .map(|val| LoweredVal::new(val, ty)))
            }
            AstNode::BoolLit(b) => Ok(Some(LoweredVal::new(self.emit_const_bool(b), Type::Bool))),
            AstNode::NilLit => {
                let ty = self.expr_type(expr_id);
                match ty {
                    Type::Optional(_) => {
                        let Some(sem_ty) = lower_type(&ty) else {
                            return Ok(None);
                        };
                        let v = self
                            .func
                            .push_inst(self.cur_bb, Some(sem_ty), SemOp::OptNone)
                            .1
                            .unwrap();
                        Ok(Some(LoweredVal::new(v, ty)))
                    }
                    Type::Rid
                    | Type::RefStruct(_)
                    | Type::ArenaStruct(_)
                    | Type::DynArray(_)
                    | Type::Unknown => {
                        let Some(sem_ty) = lower_type(&ty) else {
                            return Ok(None);
                        };
                        Ok(Some(LoweredVal::new(self.emit_const_null(sem_ty), ty)))
                    }
                    _ => Ok(None),
                }
            }
            AstNode::StrLit(sym) => {
                let text = self.module.interner.resolve(sym).to_string();
                let v = self.emit_load_str(text);
                Ok(Some(LoweredVal::new(v, Type::Str)))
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
                    .map(|v| LoweredVal::new(v, dst_ty)))
            }
            AstNode::FieldAccess {
                object,
                ..
            } => self.lower_field_access(expr_id, object),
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
                let Some(lv) = self.lower_expr(expr)? else {
                    return Ok(None);
                };
                let val =
                    lv.val.ok_or_else(|| "trailing block target cannot be unit".to_string())?;
                self.func.push_inst(self.cur_bb, None, SemOp::CtxPush(val));
                if !self.lower_stmt(block)? {
                    return Ok(None);
                }
                self.func.push_inst(self.cur_bb, Some(SemType::I64), SemOp::CtxPop);
                Ok(Some(lv))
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
        let Some(tag) = self.checked.enum_variant_tag(eid, vname) else {
            return Ok(None);
        };
        Ok(Some(LoweredVal::new(self.emit_const_i64(i64::from(tag)), ty)))
    }

    fn lower_unary(&mut self, op: UnaryOp, operand: AstId) -> Result<Option<LoweredVal>, String> {
        let Some(val) = self.lower_scalar(operand)? else {
            return Ok(None);
        };
        let ty = self.expr_type(operand);
        let Some(sem_ty) = lower_type(&ty) else {
            return Ok(None);
        };
        let (res_ty, sem_op) = match op {
            UnaryOp::Neg => (
                sem_ty,
                SemOp::Neg {
                    val,
                },
            ),
            UnaryOp::BitNot => (sem_ty, SemOp::BitNot(val)),
            UnaryOp::Not => (SemType::Bool, SemOp::Not(val)),
        };
        let out_ty = if op == UnaryOp::Not {
            Type::Bool
        } else {
            ty
        };
        Ok(self
            .func
            .push_inst(self.cur_bb, Some(res_ty), sem_op)
            .1
            .map(|v| LoweredVal::new(v, out_ty)))
    }

    fn lower_field_access(
        &mut self,
        expr_id: AstId,
        object: AstId,
    ) -> Result<Option<LoweredVal>, String> {
        let Some(kind) = self.checked.field_access_kind(self.mod_id, expr_id).cloned() else {
            return Ok(None);
        };
        let field_ty = self.expr_type(expr_id);
        match kind {
            FieldAccessKind::EnumVariant {
                tag,
                ..
            } => Ok(Some(LoweredVal::new(self.emit_const_i64(i64::from(tag)), field_ty))),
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
                    .map(|v| LoweredVal::new(v, Type::I64)))
            }
            FieldAccessKind::StructField {
                struct_ty,
                field,
            } => {
                let Some((_, field_idx)) = self.field_index(&struct_ty, &field) else {
                    return Ok(None);
                };
                let Some(field_sem_ty) = lower_type(&field_ty) else {
                    return Ok(None);
                };
                if let Some((base_ast, field_path, is_arena)) = self.resolve_mem_field(expr_id) {
                    let Some(obj) = self.lower_scalar(base_ast)? else {
                        return Ok(None);
                    };
                    let (&first_idx, rest) = field_path.split_first().unwrap();
                    let first_sem_ty = if rest.is_empty() {
                        field_sem_ty.clone()
                    } else {
                        match self.expr_type(base_ast) {
                            Type::RefStruct(id) | Type::ArenaStruct(id) => self
                                .checked
                                .get_struct(id)
                                .and_then(|s| s.fields.get(first_idx))
                                .and_then(|f| lower_type(&f.ty))
                                .ok_or_else(|| format!("unknown field {first_idx} on {id:?}"))?,
                            _ => return Ok(None),
                        }
                    };
                    let get_op = if is_arena {
                        SemOp::ArenaFieldGet {
                            ptr: obj,
                            field_idx: first_idx,
                        }
                    } else {
                        SemOp::RefFieldGet {
                            obj,
                            field_idx: first_idx,
                        }
                    };
                    let first_val = self
                        .func
                        .push_inst(self.cur_bb, Some(first_sem_ty.clone()), get_op)
                        .1
                        .unwrap();
                    let val = if rest.is_empty() {
                        first_val
                    } else {
                        self.emit_field_get_path(first_val, first_sem_ty, rest)?
                    };
                    return Ok(Some(LoweredVal::new(val, field_ty)));
                }
                if let Some((oname, full_path)) = self.resolve_local_struct_field(expr_id)
                    && let Some(lv) = self.env.get(&oname).cloned()
                    && let Some(base) = lv.val
                {
                    let Some(base_sem_ty) = lower_type(&lv.ty) else {
                        return Ok(None);
                    };
                    let val = self.emit_field_get_path(base, base_sem_ty, &full_path)?;
                    return Ok(Some(LoweredVal::new(val, field_ty)));
                }
                // Array / slice element field (`a[parent].priority`) -> ArrFieldGet!
                if let AstNode::Index {
                    object: arr_ast,
                    index: idx_ast,
                } = *self.module.arena.get(object)
                    && matches!(self.expr_type(arr_ast), Type::DynArray(_) | Type::Slice(_))
                {
                    let Some(arr) = self.lower_scalar(arr_ast)? else {
                        return Ok(None);
                    };
                    let Some(idx) = self.lower_scalar(idx_ast)? else {
                        return Ok(None);
                    };
                    let val = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(field_sem_ty),
                            SemOp::ArrFieldGet {
                                arr,
                                idx,
                                field_path: vec![field_idx],
                            },
                        )
                        .1
                        .unwrap();
                    return Ok(Some(LoweredVal::new(val, field_ty)));
                }
                // General fallback for arbitrary value-struct expressions (`mv["k"].a`, `get_struct().a`, `(s).a`).
                let Some(obj_val) = self.lower_scalar(object)? else {
                    return Ok(None);
                };
                let val = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(field_sem_ty),
                        SemOp::FieldGet {
                            base: obj_val,
                            field_idx,
                        },
                    )
                    .1
                    .unwrap();
                Ok(Some(LoweredVal::new(val, field_ty)))
            }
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
                .map(|v| LoweredVal::new(v, Type::Bool)));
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
                let Some(opt_val) = self.lower_scalar(opt_expr)? else {
                    return Ok(None);
                };
                let is_some = self
                    .func
                    .push_inst(self.cur_bb, Some(SemType::Bool), SemOp::OptIsSome(opt_val))
                    .1
                    .unwrap();
                let value = if op == BinOp::Eq {
                    self.func
                        .push_inst(self.cur_bb, Some(SemType::Bool), SemOp::Not(is_some))
                        .1
                        .unwrap()
                } else {
                    is_some
                };
                return Ok(Some(LoweredVal::new(value, Type::Bool)));
            }
            if lhs_is_nil || rhs_is_nil {
                let non_nil = if rhs_is_nil {
                    lhs
                } else {
                    rhs
                };
                let Some(v) = self.lower_scalar(non_nil)? else {
                    return Ok(None);
                };
                let v_ty = self.func.val_types[v.0 as usize].clone();
                let null_v = self.emit_const_null(v_ty);
                let (cl, cr) = if rhs_is_nil {
                    (v, null_v)
                } else {
                    (null_v, v)
                };
                let cmp_op = if op == BinOp::Eq {
                    CmpOp::Eq
                } else {
                    CmpOp::Ne
                };
                return Ok(self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(SemType::Bool),
                        SemOp::Cmp {
                            op: cmp_op,
                            lhs: cl,
                            rhs: cr,
                        },
                    )
                    .1
                    .map(|res| LoweredVal::new(res, Type::Bool)));
            }
        }
        if matches!(op, BinOp::Eq | BinOp::Ne) && self.expr_type(lhs) == Type::Str {
            let (Some(lv), Some(rv)) = (self.lower_scalar(lhs)?, self.lower_scalar(rhs)?) else {
                return Ok(None);
            };
            let eq = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(SemType::Bool),
                    SemOp::CmpEqStr {
                        lhs: lv,
                        rhs: rv,
                    },
                )
                .1
                .unwrap();
            let res = if op == BinOp::Ne {
                self.func.push_inst(self.cur_bb, Some(SemType::Bool), SemOp::Not(eq)).1.unwrap()
            } else {
                eq
            };
            return Ok(Some(LoweredVal::new(res, Type::Bool)));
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
        if let Some((cmp_op, mut cl, mut cr)) = to_cmp_op(op, lty.is_float(), is_unsigned, l, r) {
            if self.func.val_types[cl.0 as usize] != self.func.val_types[cr.0 as usize] {
                let target = if is_unsigned {
                    SemType::U64
                } else {
                    SemType::I64
                };
                cl = self.coerce_int_sem_type(cl, &target);
                cr = self.coerce_int_sem_type(cr, &target);
            }
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(SemType::Bool),
                    SemOp::Cmp {
                        op: cmp_op,
                        lhs: cl,
                        rhs: cr,
                    },
                )
                .1
                .map(|v| LoweredVal::new(v, Type::Bool)));
        }
        if op == BinOp::Add
            && !lty.is_float()
            && !is_unsigned
            && self.func.val_types[l.0 as usize] == SemType::I64
            && let AstNode::IntLit(k) = *self.module.arena.get(rhs)
            && let Ok(imm) = i8::try_from(k)
        {
            let res_ty = self.expr_type(expr_id);
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(SemType::I64),
                    SemOp::AddI64Imm {
                        lhs: l,
                        imm,
                    },
                )
                .1
                .map(|v| LoweredVal::new(v, res_ty)));
        }
        let res_ty = self.expr_type(expr_id);
        let sem_ty =
            lower_type(&res_ty).unwrap_or_else(|| self.func.val_types[l.0 as usize].clone());
        let cl = self.coerce_int_sem_type(l, &sem_ty);
        let cr = self.coerce_int_sem_type(r, &sem_ty);
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(sem_ty),
                SemOp::BinOp {
                    op,
                    lhs: cl,
                    rhs: cr,
                },
            )
            .1
            .map(|v| LoweredVal::new(v, res_ty)))
    }

    fn lower_coalesce(&mut self, lhs: AstId, rhs: AstId) -> Result<Option<LoweredVal>, String> {
        let Some(opt_lv) = self.lower_expr(lhs)? else {
            return Ok(None);
        };
        let Type::Optional(inner) = opt_lv.ty else {
            return Ok(None);
        };
        let Some(opt_val) = opt_lv.val else {
            return Ok(None);
        };
        let Some(inner_sem) = lower_type(&inner) else {
            return Ok(None);
        };
        let is_some = self
            .func
            .push_inst(self.cur_bb, Some(SemType::Bool), SemOp::OptIsSome(opt_val))
            .1
            .unwrap();
        let some_bb = self.func.new_block();
        let rhs_bb = self.func.new_block();
        let merge_bb = self.func.new_block();

        self.func.set_term(
            self.cur_bb,
            SemTerminator::Branch {
                cond: is_some,
                then_bb: some_bb,
                then_args: Vec::new(),
                else_bb: rhs_bb,
                else_args: Vec::new(),
            },
        );

        self.cur_bb = some_bb;
        let unwrapped = self
            .func
            .push_inst(self.cur_bb, Some(inner_sem.clone()), SemOp::OptUnwrap(opt_val))
            .1
            .unwrap();
        let some_args = if *inner == Type::Unit {
            Vec::new()
        } else {
            vec![unwrapped]
        };
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: merge_bb,
                args: some_args,
            },
        );

        self.cur_bb = rhs_bb;
        let Some(rhs_lv) = self.lower_expr_as(rhs, &inner)? else {
            return Ok(None);
        };
        let rhs_args = rhs_lv.val.into_iter().collect();
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: merge_bb,
                args: rhs_args,
            },
        );

        self.cur_bb = merge_bb;
        if *inner == Type::Unit {
            Ok(Some(LoweredVal::unit()))
        } else {
            let merge_param = self.func.add_block_param(merge_bb, inner_sem);
            Ok(Some(LoweredVal::new(merge_param, *inner)))
        }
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
                    Some(SemType::Bool),
                    SemOp::BinOp {
                        op: bit,
                        lhs: l,
                        rhs: r,
                    },
                )
                .1);
        }
        let rhs_bb = self.func.new_block();
        let merge_bb = self.func.new_block();
        let res_param = self.func.add_block_param(merge_bb, SemType::Bool);
        if op == BinOp::And {
            let false_val = self.emit_const_bool(false);
            self.func.set_term(
                self.cur_bb,
                SemTerminator::Branch {
                    cond: l,
                    then_bb: rhs_bb,
                    then_args: Vec::new(),
                    else_bb: merge_bb,
                    else_args: vec![false_val],
                },
            );
        } else {
            let true_val = self.emit_const_bool(true);
            self.func.set_term(
                self.cur_bb,
                SemTerminator::Branch {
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
            SemTerminator::Jump {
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
            Type::DynArray(_) | Type::Slice(_) => {
                let Some(arr) = self.lower_scalar(object)? else {
                    return Ok(Some(None));
                };
                Ok(Some(
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(SemType::I64),
                            SemOp::ArrLen {
                                arr,
                            },
                        )
                        .1,
                ))
            }
            Type::Map(_, _) => {
                let Some(map) = self.lower_scalar(object)? else {
                    return Ok(Some(None));
                };
                Ok(Some(
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(SemType::I64),
                            SemOp::MapLen {
                                map,
                            },
                        )
                        .1,
                ))
            }
            Type::Str => {
                let Some(s) = self.lower_scalar(object)? else {
                    return Ok(Some(None));
                };
                Ok(Some(self.func.push_inst(self.cur_bb, Some(SemType::I64), SemOp::StrLen(s)).1))
            }
            _ => Ok(None),
        }
    }
}
