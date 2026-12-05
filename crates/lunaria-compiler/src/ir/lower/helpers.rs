//! Acyclic IR emission primitives, field resolution, casts, and AST inspection helpers.

use std::collections::{BTreeMap, BTreeSet};

use lunaria_syntax::{AssignOp, AstId, AstNode, BinOp, Span, line_col_from_offset};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::{FieldTarget, IdentTarget, LocalId};
use crate::ir::sem::{SemCastKind, SemFunc, SemOp, SemType};
use crate::ir::{CmpOp, DEF_PARAM, ValId};
use crate::types::Type;

pub(super) fn bind_param(func: &mut SemFunc, ty: &Type) -> Option<LoweredVal> {
    let sem_ty = lower_type(ty)?;
    if sem_ty == SemType::Unit {
        return Some(LoweredVal::unit());
    }
    let v = func.new_val(sem_ty.clone(), DEF_PARAM);
    func.params.push((v, sem_ty, false));
    Some(LoweredVal::new(v, ty.clone()))
}

pub(super) fn assign_to_bin(op: AssignOp) -> BinOp {
    match op {
        AssignOp::AddAssign => BinOp::Add,
        AssignOp::SubAssign => BinOp::Sub,
        AssignOp::MulAssign => BinOp::Mul,
        AssignOp::DivAssign => BinOp::Div,
        AssignOp::RemAssign => BinOp::Rem,
        AssignOp::Assign => unreachable!(),
    }
}

pub(super) fn to_cmp_op(
    op: BinOp,
    is_float: bool,
    is_unsigned: bool,
    l: ValId,
    r: ValId,
) -> Option<(CmpOp, ValId, ValId)> {
    match op {
        BinOp::Eq => Some((
            if is_float {
                CmpOp::EqF64
            } else {
                CmpOp::Eq
            },
            l,
            r,
        )),
        BinOp::Ne => Some((
            if is_float {
                CmpOp::NeF64
            } else {
                CmpOp::Ne
            },
            l,
            r,
        )),
        BinOp::Lt => Some((
            if is_float {
                CmpOp::LtF64
            } else if is_unsigned {
                CmpOp::LtU64
            } else {
                CmpOp::LtI64
            },
            l,
            r,
        )),
        BinOp::Le => Some((
            if is_float {
                CmpOp::LeF64
            } else if is_unsigned {
                CmpOp::LeU64
            } else {
                CmpOp::LeI64
            },
            l,
            r,
        )),
        BinOp::Gt => {
            if is_float {
                Some((CmpOp::LtF64, r, l))
            } else if is_unsigned {
                Some((CmpOp::LtU64, r, l))
            } else {
                Some((CmpOp::GtI64, l, r))
            }
        }
        BinOp::Ge => {
            if is_float {
                Some((CmpOp::LeF64, r, l))
            } else if is_unsigned {
                Some((CmpOp::LeU64, r, l))
            } else {
                Some((CmpOp::GeI64, l, r))
            }
        }
        _ => None,
    }
}

pub(super) fn collect_env_vars(
    env: &BTreeMap<LocalId, LoweredVal>,
    vars: &[LocalId],
) -> Vec<ValId> {
    vars.iter().filter_map(|k| env[k].val).collect()
}

impl<'a> Lowerer<'a> {
    pub(super) fn expr_type(&self, id: AstId) -> Type {
        self.checked.expr_type(self.mod_id, id).cloned().unwrap_or(Type::Unknown)
    }

    pub(super) fn set_span(&mut self, span: Span) {
        self.current_span = span;
        if let Some(fid) = self.file_id {
            let (line, _) =
                line_col_from_offset(self.module.source.as_bytes(), span.start as usize);
            self.func.cur_loc = Some((fid, line));
        }
    }

    pub(super) fn emit_const_i64(&mut self, v: i64) -> ValId {
        self.func.push_inst(self.cur_bb, Some(SemType::I64), SemOp::ConstI64(v)).1.unwrap()
    }

    pub(super) fn emit_const_u64(&mut self, v: u64) -> ValId {
        self.func.push_inst(self.cur_bb, Some(SemType::U64), SemOp::ConstU64(v)).1.unwrap()
    }

    pub(super) fn emit_const_bool(&mut self, b: bool) -> ValId {
        self.func.push_inst(self.cur_bb, Some(SemType::Bool), SemOp::ConstBool(b)).1.unwrap()
    }

    pub(super) fn emit_const_null(&mut self, ty: SemType) -> ValId {
        self.func.push_inst(self.cur_bb, Some(ty.clone()), SemOp::ConstNull(ty)).1.unwrap()
    }

    pub(super) fn emit_load_str(&mut self, text: String) -> ValId {
        self.func
            .push_inst(
                self.cur_bb,
                Some(SemType::Str),
                SemOp::LoadStr {
                    text,
                },
            )
            .1
            .unwrap()
    }

    pub(super) fn coerce_int_sem_type(&mut self, val: ValId, target: &SemType) -> ValId {
        let cur = &self.func.val_types[val.0 as usize];
        if cur == target {
            return val;
        }
        if matches!(cur, SemType::I64 | SemType::U64)
            && matches!(target, SemType::I64 | SemType::U64)
        {
            return self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(target.clone()),
                    SemOp::Cast {
                        val,
                        kind: SemCastKind::IntBitcast,
                    },
                )
                .1
                .unwrap();
        }
        val
    }

    pub(super) fn emit_assign_binop(
        &mut self,
        op: AssignOp,
        lhs: ValId,
        rhs: ValId,
        sem_ty: &SemType,
    ) -> ValId {
        let lhs = self.coerce_int_sem_type(lhs, sem_ty);
        let rhs = self.coerce_int_sem_type(rhs, sem_ty);
        self.func
            .push_inst(
                self.cur_bb,
                Some(sem_ty.clone()),
                SemOp::BinOp {
                    op: assign_to_bin(op),
                    lhs,
                    rhs,
                },
            )
            .1
            .unwrap()
    }

    pub(super) fn is_pure_bool_expr(&self, id: AstId) -> bool {
        match *self.module.arena.get(id) {
            AstNode::IntLit(_) | AstNode::BoolLit(_) | AstNode::Ident(_) => true,
            AstNode::Unary {
                operand,
                ..
            } => self.is_pure_bool_expr(operand),
            AstNode::FieldAccess {
                object,
                ..
            } => {
                matches!(self.expr_type(object), Type::Struct(_)) && self.is_pure_bool_expr(object)
            }
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => {
                !matches!(op, BinOp::Div | BinOp::Rem)
                    && self.is_pure_bool_expr(lhs)
                    && self.is_pure_bool_expr(rhs)
            }
            _ => false,
        }
    }

    /// Collects `LocalId`s of outer variables assigned inside `ast_id`.
    ///
    /// Walks the shared AST child structure and stops at scope boundaries (closures and
    /// nested declarations): assignments there are not loop-carried in this frame.
    pub(super) fn collect_assigned_vars(&self, ast_id: AstId, out: &mut BTreeSet<LocalId>) {
        let arena = &self.module.arena;
        match *arena.get(ast_id) {
            AstNode::Closure {
                ..
            }
            | AstNode::FnDecl {
                ..
            }
            | AstNode::Module {
                ..
            } => return,
            AstNode::Assign {
                target,
                ..
            } => {
                let mut cur = target;
                loop {
                    match *arena.get(cur) {
                        AstNode::Ident(_) => {
                            if let Some(IdentTarget::Local(lid)) =
                                self.checked.ident_resolutions.get(&(self.mod_id, cur))
                            {
                                out.insert(*lid);
                            }
                            break;
                        }
                        AstNode::FieldAccess {
                            object,
                            ..
                        }
                        | AstNode::Index {
                            object,
                            ..
                        } => cur = object,
                        _ => break,
                    }
                }
            }
            _ => {}
        }
        arena
            .get(ast_id)
            .for_each_child(arena, &mut |child| self.collect_assigned_vars(child, out));
    }

    /// Resolves a chain of `FieldAccess` on a local value struct into `(root_local_id, field_path)`.
    pub(super) fn resolve_local_struct_field(
        &self,
        expr_id: AstId,
    ) -> Option<(LocalId, Vec<usize>)> {
        let AstNode::FieldAccess {
            object,
            ..
        } = *self.module.arena.get(expr_id)
        else {
            return None;
        };
        let Some(FieldTarget::StructField {
            struct_ty,
            field_idx,
        }) = self.checked.field_targets.get(&(self.mod_id, expr_id))
        else {
            return None;
        };
        if !matches!(struct_ty, Type::Struct(_)) {
            return None;
        }
        let idx = *field_idx as usize;
        match *self.module.arena.get(object) {
            AstNode::Ident(_) => {
                if let Some(IdentTarget::Local(lid)) =
                    self.checked.ident_resolutions.get(&(self.mod_id, object))
                {
                    self.env.contains_key(lid).then_some((*lid, vec![idx]))
                } else {
                    None
                }
            }
            AstNode::FieldAccess {
                ..
            } => {
                let (root, mut path) = self.resolve_local_struct_field(object)?;
                path.push(idx);
                Some((root, path))
            }
            _ => None,
        }
    }

    /// Resolves a chain of `FieldAccess` on a `RefStruct` into
    /// `(base_obj_ast, field_path)` where `field_path[0]` is the field on the
    /// ref struct and any trailing indices traverse nested value structs.
    pub(super) fn resolve_mem_field(&self, expr_id: AstId) -> Option<(AstId, Vec<usize>)> {
        let AstNode::FieldAccess {
            object,
            ..
        } = *self.module.arena.get(expr_id)
        else {
            return None;
        };
        let Some(FieldTarget::StructField {
            struct_ty,
            field_idx,
        }) = self.checked.field_targets.get(&(self.mod_id, expr_id))
        else {
            return None;
        };
        let idx = *field_idx as usize;
        if matches!(struct_ty, Type::RefStruct(_)) {
            return Some((object, vec![idx]));
        }
        if let Some((base, mut path)) = self.resolve_mem_field(object) {
            path.push(idx);
            return Some((base, path));
        }
        None
    }

    /// Emits `SemOp::FieldGet` along `path` starting from `base`.
    pub(super) fn emit_field_get_path(
        &mut self,
        mut base: ValId,
        mut cur_ty: SemType,
        path: &[usize],
    ) -> Result<ValId, String> {
        for &field_idx in path {
            let SemType::Struct(def) = cur_ty else {
                return Err(format!("FieldGet on non-struct `{cur_ty:?}`"));
            };
            let fty = self
                .checked
                .get_struct(def)
                .and_then(|s| s.fields.get(field_idx))
                .and_then(|f| lower_type(&f.ty))
                .ok_or_else(|| format!("unknown field {field_idx} on {def:?}"))?;
            base = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(fty.clone()),
                    SemOp::FieldGet {
                        base,
                        field_idx,
                    },
                )
                .1
                .unwrap();
            cur_ty = fty;
        }
        Ok(base)
    }

    /// Emits `SemOp::FieldGet` / `SemOp::FieldSet` to update a nested field path in a value struct.
    pub(super) fn emit_field_set_path(
        &mut self,
        base: ValId,
        cur_ty: SemType,
        path: &[usize],
        val: ValId,
    ) -> Result<ValId, String> {
        let (&first, rest) = path.split_first().ok_or_else(|| "empty field path".to_string())?;
        let new_child = if rest.is_empty() {
            val
        } else {
            let SemType::Struct(def) = cur_ty else {
                return Err(format!("FieldSet on non-struct `{cur_ty:?}`"));
            };
            let child_ty = self
                .checked
                .get_struct(def)
                .and_then(|s| s.fields.get(first))
                .and_then(|f| lower_type(&f.ty))
                .ok_or_else(|| format!("unknown field {first} on {def:?}"))?;
            let cur_child = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(child_ty.clone()),
                    SemOp::FieldGet {
                        base,
                        field_idx: first,
                    },
                )
                .1
                .unwrap();
            self.emit_field_set_path(cur_child, child_ty, rest, val)?
        };
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(cur_ty),
                SemOp::FieldSet {
                    base,
                    field_idx: first,
                    val: new_child,
                },
            )
            .1
            .unwrap())
    }

    pub(super) fn lower_scalar_cast(
        &mut self,
        val: ValId,
        src: &Type,
        dst: &Type,
    ) -> Result<Option<ValId>, String> {
        let Some(dst_sem) = lower_type(dst) else {
            return Ok(None);
        };
        // CastKind codes matching `OP_CAST` in `csrc/vm_ops.inc`:
        // 0=I64->F64, 1=U64->F64, 2=F64->I64, 3=F64->U64,
        // 4=TruncI32, 5=TruncU8, 6=F64->F32, 7=Int->Bool, 8=F64->Bool
        let emit = |this: &mut Self, v: ValId, ty: SemType, kind: SemCastKind| -> ValId {
            this.func
                .push_inst(
                    this.cur_bb,
                    Some(ty),
                    SemOp::Cast {
                        val: v,
                        kind,
                    },
                )
                .1
                .unwrap()
        };
        let is_signed_int = |t: &Type| matches!(t, Type::I64 | Type::I32);
        let is_unsigned_int = |t: &Type| matches!(t, Type::U64 | Type::U8 | Type::Bool);
        let is_any_int = |t: &Type| is_signed_int(t) || is_unsigned_int(t);
        let is_float = |t: &Type| matches!(t, Type::F64 | Type::F32);

        let res = match (src, dst) {
            (s, d) if s == d && !matches!(d, Type::U8 | Type::I32 | Type::F32) => val,
            (s, Type::F64) if is_signed_int(s) => {
                emit(self, val, SemType::F64, SemCastKind::I64ToF64)
            }
            (s, Type::F64) if is_unsigned_int(s) => {
                emit(self, val, SemType::F64, SemCastKind::U64ToF64)
            }
            (s, Type::F32) if is_signed_int(s) => {
                let f = emit(self, val, SemType::F64, SemCastKind::I64ToF64);
                emit(self, f, SemType::F64, SemCastKind::F64ToF32)
            }
            (s, Type::F32) if is_unsigned_int(s) => {
                let f = emit(self, val, SemType::F64, SemCastKind::U64ToF64);
                emit(self, f, SemType::F64, SemCastKind::F64ToF32)
            }
            (s, Type::F32) if is_float(s) => emit(self, val, SemType::F64, SemCastKind::F64ToF32),
            (Type::F32, Type::F64) => val,
            (s, Type::I64) if is_float(s) => emit(self, val, SemType::I64, SemCastKind::F64ToI64),
            (s, Type::U64) if is_float(s) => emit(self, val, SemType::U64, SemCastKind::F64ToU64),
            (s, Type::I32) if is_float(s) => {
                let i = emit(self, val, SemType::I64, SemCastKind::F64ToI64);
                emit(self, i, SemType::I64, SemCastKind::TruncI32)
            }
            (s, Type::U8) if is_float(s) => {
                let u = emit(self, val, SemType::U64, SemCastKind::F64ToU64);
                emit(self, u, SemType::U64, SemCastKind::TruncU8)
            }
            (s, Type::I32) if is_any_int(s) => emit(self, val, SemType::I64, SemCastKind::TruncI32),
            (s, Type::U8) if is_any_int(s) => emit(self, val, SemType::U64, SemCastKind::TruncU8),
            (s, Type::I64 | Type::U64) if is_any_int(s) => {
                if self.func.val_types[val.0 as usize] == dst_sem {
                    self.func.push_inst(self.cur_bb, Some(dst_sem), SemOp::Copy(val)).1.unwrap()
                } else {
                    emit(self, val, dst_sem, SemCastKind::IntBitcast)
                }
            }
            (s, Type::Bool) if is_any_int(s) => {
                emit(self, val, SemType::Bool, SemCastKind::IntToBool)
            }
            (s, Type::Bool) if is_float(s) => {
                emit(self, val, SemType::Bool, SemCastKind::F64ToBool)
            }
            _ => return Ok(None),
        };
        Ok(Some(res))
    }
}
