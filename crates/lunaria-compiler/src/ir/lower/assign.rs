//! Assignment statement lowering (locals, struct/mem/elem fields, arrays, slices, maps).

use lunaria_syntax::{AssignOp, AstId, AstNode};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::ir::sem::SemOp;
use crate::types::Type;

struct ElemFieldTarget {
    arr_ast: AstId,
    idx_ast: AstId,
    field_path: Vec<usize>,
}

impl<'a> Lowerer<'a> {
    pub(super) fn lower_assign(
        &mut self,
        target: AstId,
        op: AssignOp,
        value: AstId,
    ) -> Result<bool, String> {
        match *self.module.arena.get(target) {
            AstNode::Ident(sym) => self.lower_assign_ident(target, sym, op, value),
            AstNode::FieldAccess {
                object,
                field,
            } => self.lower_assign_field(target, object, field, op, value),
            AstNode::Index {
                object,
                index,
            } if op == AssignOp::Assign => self.lower_assign_index(object, index, value),
            AstNode::Index {
                object,
                index,
            } => self.lower_assign_index_compound(target, object, index, op, value),
            _ => Err(format!("unsupported assignment target {:?}", self.module.arena.get(target))),
        }
    }

    fn lower_assign_ident(
        &mut self,
        target: AstId,
        sym: lunaria_syntax::Symbol,
        op: AssignOp,
        value: AstId,
    ) -> Result<bool, String> {
        let name = self.module.interner.resolve(sym).to_string();
        let ty = self.expr_type(target);
        if op == AssignOp::Assign {
            let Some(rhs) = self.lower_expr_as(value, &ty)? else {
                return Ok(false);
            };
            self.env.insert(name, rhs);
            return Ok(true);
        }
        let Some(lhs) = self.env.get(&name).and_then(LoweredVal::single) else {
            return Ok(false);
        };
        let Some(rhs) = self.lower_scalar(value)? else {
            return Ok(false);
        };
        let Some(sem_ty) = lower_type(&ty) else {
            return Ok(false);
        };
        let new_val = self.emit_assign_binop(op, lhs, rhs, &sem_ty);
        self.env.insert(name, LoweredVal::new(new_val, ty));
        Ok(true)
    }

    fn lower_assign_field(
        &mut self,
        target: AstId,
        _object: AstId,
        _field: lunaria_syntax::Symbol,
        op: AssignOp,
        value: AstId,
    ) -> Result<bool, String> {
        if let Some((base_ast, field_path, is_arena)) = self.resolve_mem_field(target) {
            return self.lower_assign_mem_field(target, base_ast, &field_path, is_arena, op, value);
        }
        if let Some(elem_field) = self.resolve_elem_field(target) {
            return self.lower_assign_elem_field(target, elem_field, op, value);
        }
        let Some((oname, field_path)) = self.resolve_local_struct_field(target) else {
            return Ok(false);
        };
        let Some(lv) = self.env.get(&oname).cloned() else {
            return Ok(false);
        };
        let Some(base) = lv.val else {
            return Ok(false);
        };
        let Some(base_sem_ty) = lower_type(&lv.ty) else {
            return Ok(false);
        };
        let ty = self.expr_type(target);
        let new_val = if op == AssignOp::Assign {
            let Some(rhs) = self.lower_expr_as(value, &ty)?.and_then(|v| v.val) else {
                return Ok(false);
            };
            rhs
        } else {
            let Some(rhs_raw) = self.lower_scalar(value)? else {
                return Ok(false);
            };
            let Some(sem_ty) = lower_type(&ty) else {
                return Ok(false);
            };
            let lhs = self.emit_field_get_path(base, base_sem_ty.clone(), &field_path)?;
            self.emit_assign_binop(op, lhs, rhs_raw, &sem_ty)
        };
        let updated = self.emit_field_set_path(base, base_sem_ty, &field_path, new_val)?;
        self.env.insert(oname, LoweredVal::new(updated, lv.ty));
        Ok(true)
    }

    fn lower_assign_mem_field(
        &mut self,
        target: AstId,
        base_ast: AstId,
        field_path: &[usize],
        is_arena: bool,
        op: AssignOp,
        value: AstId,
    ) -> Result<bool, String> {
        let Some(obj) = self.lower_scalar(base_ast)? else {
            return Ok(false);
        };
        let ty = self.expr_type(target);
        let Some(sem_ty) = lower_type(&ty) else {
            return Ok(false);
        };
        let (&first_idx, rest) = field_path.split_first().ok_or("empty mem field path")?;
        let base_ty = self.expr_type(base_ast);
        let first_field_sem_ty = match base_ty {
            Type::RefStruct(id) | Type::ArenaStruct(id) => self
                .checked
                .get_struct(id)
                .and_then(|s| s.fields.get(first_idx))
                .and_then(|f| lower_type(&f.ty))
                .ok_or_else(|| format!("unknown field {first_idx} on {id:?}"))?,
            _ => return Ok(false),
        };

        let val_to_store = if rest.is_empty() {
            if op == AssignOp::Assign {
                let Some(rhs) = self.lower_expr_as(value, &ty)?.and_then(|v| v.val) else {
                    return Ok(false);
                };
                rhs
            } else {
                let Some(rhs_raw) = self.lower_scalar(value)? else {
                    return Ok(false);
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
                let lhs = self.func.push_inst(self.cur_bb, Some(sem_ty.clone()), get_op).1.unwrap();
                self.emit_assign_binop(op, lhs, rhs_raw, &sem_ty)
            }
        } else {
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
            let cur_struct = self
                .func
                .push_inst(self.cur_bb, Some(first_field_sem_ty.clone()), get_op)
                .1
                .unwrap();
            let new_field_val = if op == AssignOp::Assign {
                let Some(rhs) = self.lower_expr_as(value, &ty)?.and_then(|v| v.val) else {
                    return Ok(false);
                };
                rhs
            } else {
                let Some(rhs_raw) = self.lower_scalar(value)? else {
                    return Ok(false);
                };
                let lhs = self.emit_field_get_path(cur_struct, first_field_sem_ty.clone(), rest)?;
                self.emit_assign_binop(op, lhs, rhs_raw, &sem_ty)
            };
            self.emit_field_set_path(cur_struct, first_field_sem_ty, rest, new_field_val)?
        };

        let set_op = if is_arena {
            SemOp::ArenaFieldSet {
                ptr: obj,
                field_idx: first_idx,
                val: val_to_store,
            }
        } else {
            SemOp::RefFieldSet {
                obj,
                field_idx: first_idx,
                val: val_to_store,
            }
        };
        self.func.push_inst(self.cur_bb, None, set_op);
        Ok(true)
    }

    fn resolve_elem_field(&self, expr_id: AstId) -> Option<ElemFieldTarget> {
        let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(expr_id)
        else {
            return None;
        };
        let fname = self.module.interner.resolve(field);
        let obj_ty = self.expr_type(object);
        let (_, idx) = self.field_index(&obj_ty, fname)?;
        if let AstNode::Index {
            object: arr_ast,
            index: idx_ast,
        } = *self.module.arena.get(object)
        {
            return Some(ElemFieldTarget {
                arr_ast,
                idx_ast,
                field_path: vec![idx],
            });
        }
        let mut inner = self.resolve_elem_field(object)?;
        inner.field_path.push(idx);
        Some(inner)
    }

    fn lower_assign_elem_field(
        &mut self,
        target: AstId,
        elem_field: ElemFieldTarget,
        op: AssignOp,
        value: AstId,
    ) -> Result<bool, String> {
        let ElemFieldTarget {
            arr_ast,
            idx_ast,
            field_path,
        } = elem_field;
        let fty = self.expr_type(target);
        let Some(f_sem_ty) = lower_type(&fty) else {
            return Ok(false);
        };
        let arr_ty = self.expr_type(arr_ast);
        if !matches!(arr_ty, Type::DynArray(_) | Type::Slice(_) | Type::Map(..)) {
            return Ok(false);
        }
        let Some(container) = self.lower_scalar(arr_ast)? else {
            return Ok(false);
        };
        let key = match &arr_ty {
            Type::Map(key_ty, _) => self.lower_expr_as(idx_ast, key_ty)?.and_then(|v| v.val),
            _ => self.lower_scalar(idx_ast)?,
        };
        let Some(key) = key else {
            return Ok(false);
        };

        match arr_ty {
            Type::DynArray(_) | Type::Slice(_) => {
                let val_to_store = if op == AssignOp::Assign {
                    let Some(rhs) = self.lower_expr_as(value, &fty)?.and_then(|v| v.val) else {
                        return Ok(false);
                    };
                    rhs
                } else {
                    let Some(rhs_raw) = self.lower_scalar(value)? else {
                        return Ok(false);
                    };
                    let lhs = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(f_sem_ty.clone()),
                            SemOp::ArrFieldGet {
                                arr: container,
                                idx: key,
                                field_path: field_path.clone(),
                            },
                        )
                        .1
                        .unwrap();
                    self.emit_assign_binop(op, lhs, rhs_raw, &f_sem_ty)
                };
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    SemOp::ArrFieldSet {
                        arr: container,
                        idx: key,
                        field_path,
                        val: val_to_store,
                    },
                );
            }
            Type::Map(_, val_ty) => {
                let Some(val_sem_ty) = lower_type(&val_ty) else {
                    return Ok(false);
                };
                let cur = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(val_sem_ty.clone()),
                        SemOp::MapIndex {
                            map: container,
                            key,
                        },
                    )
                    .1
                    .unwrap();
                let new_field_val = if op == AssignOp::Assign {
                    let Some(rhs) = self.lower_expr_as(value, &fty)?.and_then(|v| v.val) else {
                        return Ok(false);
                    };
                    rhs
                } else {
                    let Some(rhs_raw) = self.lower_scalar(value)? else {
                        return Ok(false);
                    };
                    let lhs = self.emit_field_get_path(cur, val_sem_ty.clone(), &field_path)?;
                    self.emit_assign_binop(op, lhs, rhs_raw, &f_sem_ty)
                };
                let updated =
                    self.emit_field_set_path(cur, val_sem_ty, &field_path, new_field_val)?;
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    SemOp::MapSet {
                        map: container,
                        key,
                        val: updated,
                    },
                );
            }
            _ => unreachable!(),
        }
        Ok(true)
    }

    fn lower_assign_index(
        &mut self,
        object: AstId,
        index: AstId,
        value: AstId,
    ) -> Result<bool, String> {
        if let Type::Map(key_ty, val_ty) = self.expr_type(object) {
            return self.lower_assign_map_index(object, index, value, &key_ty, &val_ty);
        }
        let (elem, is_slice) = match self.expr_type(object) {
            Type::DynArray(elem) => (*elem, false),
            Type::Slice(elem) => (*elem, true),
            _ => return Ok(false),
        };
        if is_slice && !self.expr_type(index).is_int() {
            return Err("array indices and slice endpoints must be integers".into());
        }
        let Some(arr) = self.lower_scalar(object)? else {
            return Ok(false);
        };
        let Some(idx) = self.lower_scalar(index)? else {
            return Ok(false);
        };
        if !is_slice {
            let actual = self.expr_type(value);
            self.check_elem_type(&actual, &elem)?;
        }
        let Some(rhs) = self.lower_expr_as(value, &elem)?.and_then(|v| v.val) else {
            return Ok(false);
        };
        self.func.push_inst(
            self.cur_bb,
            None,
            SemOp::ArrSet {
                arr,
                idx,
                val: rhs,
            },
        );
        Ok(true)
    }

    fn lower_assign_index_compound(
        &mut self,
        target: AstId,
        object: AstId,
        index: AstId,
        op: AssignOp,
        value: AstId,
    ) -> Result<bool, String> {
        let ty = self.expr_type(target);
        let Some(sem_ty) = lower_type(&ty) else {
            return Ok(false);
        };
        match self.expr_type(object) {
            Type::DynArray(_) | Type::Slice(_) => {
                let Some(arr) = self.lower_scalar(object)? else {
                    return Ok(false);
                };
                let Some(idx) = self.lower_scalar(index)? else {
                    return Ok(false);
                };
                let Some(rhs_raw) = self.lower_scalar(value)? else {
                    return Ok(false);
                };
                let lhs = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(sem_ty.clone()),
                        SemOp::ArrGet {
                            arr,
                            idx,
                        },
                    )
                    .1
                    .unwrap();
                let rhs = self.emit_assign_binop(op, lhs, rhs_raw, &sem_ty);
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    SemOp::ArrSet {
                        arr,
                        idx,
                        val: rhs,
                    },
                );
                Ok(true)
            }
            Type::Map(key_ty, _) => {
                let Some(map) = self.lower_scalar(object)? else {
                    return Ok(false);
                };
                let Some(key) = self.lower_expr_as(index, &key_ty)?.and_then(|v| v.val) else {
                    return Ok(false);
                };
                let Some(rhs_raw) = self.lower_scalar(value)? else {
                    return Ok(false);
                };
                let lhs = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(sem_ty.clone()),
                        SemOp::MapIndex {
                            map,
                            key,
                        },
                    )
                    .1
                    .unwrap();
                let rhs = self.emit_assign_binop(op, lhs, rhs_raw, &sem_ty);
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    SemOp::MapSet {
                        map,
                        key,
                        val: rhs,
                    },
                );
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
