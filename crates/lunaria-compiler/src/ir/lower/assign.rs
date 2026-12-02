//! Assignment statement lowering (locals, struct/mem/elem fields, arrays, slices, maps).

use lunaria_syntax::{AssignOp, AstId, AstNode};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::ir::{DEF_PARAM, InstOp, IrType, ValId};
use crate::types::Type;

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
        let Some(ir_ty) = lower_type(self.checked, &ty) else {
            return Ok(false);
        };
        let new_val = self.emit_assign_binop(op, lhs, rhs, &ty, ir_ty);
        self.env.insert(name, LoweredVal::scalar(new_val, ty));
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
        if let Some((base_ast, off, is_arena)) = self.resolve_mem_field(target) {
            return self.lower_assign_mem_field(target, base_ast, off, is_arena, op, value);
        }
        if let Some(elem_field) = self.resolve_elem_field(target) {
            return self.lower_assign_elem_field(target, elem_field, op, value);
        }
        let Some((oname, off)) = self.resolve_local_struct_field(target) else {
            return Ok(false);
        };
        let Some(mut lv) = self.env.get(&oname).cloned() else {
            return Ok(false);
        };
        let ty = self.expr_type(target);
        if op == AssignOp::Assign {
            let Some(rhs) = self.lower_expr_as(value, &ty)? else {
                return Ok(false);
            };
            let start = off as usize;
            if start + rhs.slots.len() > lv.slots.len() {
                return Ok(false);
            }
            for (i, v) in rhs.slots.into_iter().enumerate() {
                lv.slots[start + i] = v;
            }
            self.env.insert(oname, lv);
            return Ok(true);
        }
        if (off as usize) >= lv.slots.len() {
            return Ok(false);
        }
        let Some(rhs_raw) = self.lower_scalar(value)? else {
            return Ok(false);
        };
        let Some(ir_ty) = lower_type(self.checked, &ty) else {
            return Ok(false);
        };
        let rhs = self.emit_assign_binop(op, lv.slots[off as usize], rhs_raw, &ty, ir_ty);
        lv.slots[off as usize] = rhs;
        self.env.insert(oname, lv);
        Ok(true)
    }

    fn lower_assign_mem_field(
        &mut self,
        target: AstId,
        base_ast: AstId,
        off: u8,
        is_arena: bool,
        op: AssignOp,
        value: AstId,
    ) -> Result<bool, String> {
        let Some(obj) = self.lower_scalar(base_ast)? else {
            return Ok(false);
        };
        let ty = self.expr_type(target);
        if op == AssignOp::Assign {
            let Some(rhs) = self.lower_expr_as(value, &ty)? else {
                return Ok(false);
            };
            if !is_arena {
                self.emit_str_retains(&ty, &rhs.slots);
            }
            for (i, v) in rhs.slots.into_iter().enumerate() {
                self.emit_mem_store(obj, off + i as u8, is_arena, v);
            }
            return Ok(true);
        }
        let Some(rhs_raw) = self.lower_scalar(value)? else {
            return Ok(false);
        };
        let Some(ir_ty) = lower_type(self.checked, &ty) else {
            return Ok(false);
        };
        let lhs = self.emit_mem_load(obj, off, is_arena, ir_ty);
        let rhs = self.emit_assign_binop(op, lhs, rhs_raw, &ty, ir_ty);
        self.emit_mem_store(obj, off, is_arena, rhs);
        Ok(true)
    }

    fn resolve_elem_field(&self, expr_id: AstId) -> Option<(AstId, AstId, AstId, u8)> {
        let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(expr_id)
        else {
            return None;
        };
        let fname = self.module.interner.resolve(field);
        let obj_ty = self.expr_type(object);
        let (off, _) = self.field_offset(&obj_ty, fname)?;
        if let AstNode::Index {
            object: arr_ast,
            index: idx_ast,
        } = *self.module.arena.get(object)
        {
            return Some((object, arr_ast, idx_ast, off));
        }
        let (elem_ast, arr_ast, idx_ast, base_off) = self.resolve_elem_field(object)?;
        Some((elem_ast, arr_ast, idx_ast, base_off + off))
    }

    fn lower_assign_elem_field(
        &mut self,
        target: AstId,
        (elem_ast, arr_ast, idx_ast, off): (AstId, AstId, AstId, u8),
        op: AssignOp,
        value: AstId,
    ) -> Result<bool, String> {
        let fty = self.expr_type(target);
        let arr_ty = self.expr_type(arr_ast);
        if !matches!(arr_ty, Type::DynArray(_) | Type::Slice(_) | Type::Map(..)) {
            return Ok(false);
        }
        let Some(container) = self.lower_expr(arr_ast)? else {
            return Ok(false);
        };
        let (arr, slice_meta) = match *container.slots.as_slice() {
            [arr, meta] if matches!(arr_ty, Type::Slice(_)) => (arr, Some(meta)),
            [arr] if !matches!(arr_ty, Type::Slice(_)) => (arr, None),
            _ => return Ok(false),
        };
        let key = match &arr_ty {
            Type::Map(key_ty, _) => self.lower_expr_as(idx_ast, key_ty)?,
            _ => self.lower_expr(idx_ast)?.filter(|val| val.single().is_some()),
        };
        let Some(key) = key else {
            return Ok(false);
        };
        let key = key.slots;

        let (mut vals, compound_ty) = if op == AssignOp::Assign {
            let Some(rhs) = self.lower_expr_as(value, &fty)? else {
                return Ok(false);
            };
            (rhs.slots, None)
        } else {
            let Some(rhs) = self.lower_scalar(value)? else {
                return Ok(false);
            };
            let Some(ir_ty) = lower_type(self.checked, &fty) else {
                return Ok(false);
            };
            (vec![rhs], Some(ir_ty))
        };

        match arr_ty {
            Type::DynArray(_) => {
                let slots = self.type_slots(&self.expr_type(elem_ast)).max(1);
                let ptr = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(IrType::Ptr),
                        InstOp::ElemAddr {
                            arr,
                            idx: key[0],
                            stride_slots: slots,
                        },
                    )
                    .1
                    .unwrap();
                if let Some(ir_ty) = compound_ty {
                    let lhs = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(ir_ty),
                            InstOp::LoadOff {
                                ptr,
                                slot_off: off,
                            },
                        )
                        .1
                        .unwrap();
                    vals[0] = self.emit_assign_binop(op, lhs, vals[0], &fty, ir_ty);
                }
                for (i, val) in vals.into_iter().enumerate() {
                    self.func.push_inst(
                        self.cur_bb,
                        None,
                        InstOp::StoreOff {
                            ptr,
                            slot_off: off + i as u8,
                            val,
                        },
                    );
                }
            }
            Type::Slice(_) => {
                let idx = key[0];
                if let Some(ir_ty) = compound_ty {
                    let lhs = self
                        .emit_array_load(self.cur_bb, arr, slice_meta, idx, off, &[ir_ty])
                        .unwrap()[0];
                    vals[0] = self.emit_assign_binop(op, lhs, vals[0], &fty, ir_ty);
                }
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    InstOp::ArrayStore {
                        arr,
                        slice_meta,
                        idx,
                        offset: off,
                        vals,
                    },
                );
            }
            Type::Map(key_ty, val_ty) => {
                if usize::from(off) + vals.len() > usize::from(self.type_slots(&val_ty).max(1)) {
                    return Ok(false);
                }
                self.emit_map_assignment(
                    arr,
                    (&key_ty, key),
                    &val_ty,
                    Some((off, &fty)),
                    vals,
                    compound_ty.map(|ty| (op, ty)),
                );
            }
            _ => unreachable!(),
        }
        Ok(true)
    }

    fn emit_map_assignment(
        &mut self,
        map: ValId,
        key: (&Type, Vec<ValId>),
        val_ty: &Type,
        field: Option<(u8, &Type)>,
        rhs: Vec<ValId>,
        compound: Option<(AssignOp, IrType)>,
    ) {
        let ty = field.map_or(val_ty, |(_, ty)| ty);
        self.emit_map_write_at(map, key, val_ty, field, |lowerer, at| {
            let Some((op, ir_ty)) = compound else {
                return rhs.clone();
            };
            let lhs = if let Some((idx, off)) = at {
                lowerer.emit_array_load(lowerer.cur_bb, map, None, idx, off, &[ir_ty]).unwrap()[0]
            } else {
                lowerer.func.push_inst(lowerer.cur_bb, Some(ir_ty), InstOp::ConstI64(0)).1.unwrap()
            };
            vec![lowerer.emit_assign_binop(op, lhs, rhs[0], ty, ir_ty)]
        });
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
        if let Type::Slice(elem) = self.expr_type(object) {
            return self.lower_assign_slice_index(object, index, value, &elem);
        }
        let Type::DynArray(elem) = self.expr_type(object) else {
            return Ok(false);
        };
        let Some(arr) = self.lower_scalar(object)? else {
            return Ok(false);
        };
        let Some(idx) = self.lower_scalar(index)? else {
            return Ok(false);
        };
        let slots = self.type_slots(&elem).max(1);
        if slots == 1 {
            let actual = self.expr_type(value);
            self.check_elem_type(&actual, &elem)?;
            let Some(rhs) = self.lower_scalar(value)? else {
                return Ok(false);
            };
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::ArrSet1 {
                    arr,
                    idx,
                    val: rhs,
                },
            );
            return Ok(true);
        }
        self.lower_assign_dyn_array_struct(arr, idx, slots, &elem, value)
    }

    fn lower_assign_dyn_array_struct(
        &mut self,
        arr: crate::ir::ValId,
        idx: crate::ir::ValId,
        slots: u8,
        elem: &Type,
        value: AstId,
    ) -> Result<bool, String> {
        // Direct element-to-element struct copy (`a[i] = a[parent]`) -> ElemAddr + CopySlots.
        if let AstNode::Index {
            object: src_obj_ast,
            index: src_idx_ast,
        } = *self.module.arena.get(value)
        {
            let Some(src_arr) = self.lower_scalar(src_obj_ast)? else {
                return Ok(false);
            };
            let Some(src_idx) = self.lower_scalar(src_idx_ast)? else {
                return Ok(false);
            };
            let dst_ptr = self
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
            let src_ptr = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::Ptr),
                    InstOp::ElemAddr {
                        arr: src_arr,
                        idx: src_idx,
                        stride_slots: slots,
                    },
                )
                .1
                .unwrap();
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::CopySlots {
                    dst_ptr,
                    src_ptr,
                    n_slots: slots,
                },
            );
            return Ok(true);
        }
        // Store multi-slot value (`a[i] = item`) -> ElemAddr + StoreOffs.
        let Some(rhs) = self.lower_expr_as(value, elem)? else {
            return Ok(false);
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
        for (off, v) in rhs.slots.into_iter().enumerate() {
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::StoreOff {
                    ptr,
                    slot_off: off as u8,
                    val: v,
                },
            );
        }
        Ok(true)
    }

    fn lower_assign_slice_index(
        &mut self,
        object: AstId,
        index: AstId,
        value: AstId,
        elem: &Type,
    ) -> Result<bool, String> {
        if !self.expr_type(index).is_int() {
            return Err("array indices and slice endpoints must be integers".into());
        }
        let Some(sv) = self.lower_expr(object)? else {
            return Ok(false);
        };
        let Some(idx) = self.lower_scalar(index)? else {
            return Ok(false);
        };
        let Some(rhs) = self.lower_expr_as(value, elem)? else {
            return Ok(false);
        };
        self.func.push_inst(
            self.cur_bb,
            None,
            InstOp::ArrayStore {
                arr: sv.slots[0],
                slice_meta: Some(sv.slots[1]),
                idx,
                offset: 0,
                vals: rhs.slots,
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
        let Some(ir_ty) = lower_type(self.checked, &ty) else {
            return Ok(false);
        };
        match self.expr_type(object) {
            Type::DynArray(_) => {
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
                        Some(ir_ty),
                        InstOp::ArrGet1 {
                            arr,
                            idx,
                        },
                    )
                    .1
                    .unwrap();
                let rhs = self.emit_assign_binop(op, lhs, rhs_raw, &ty, ir_ty);
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    InstOp::ArrSet1 {
                        arr,
                        idx,
                        val: rhs,
                    },
                );
                Ok(true)
            }
            Type::Slice(_) => {
                let Some(sv) = self.lower_expr(object)? else {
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
                        Some(ir_ty),
                        InstOp::ArrayLoad {
                            arr: sv.slots[0],
                            slice_meta: Some(sv.slots[1]),
                            idx,
                            offset: 0,
                            extra_dsts: Vec::new(),
                        },
                    )
                    .1
                    .unwrap();
                let rhs = self.emit_assign_binop(op, lhs, rhs_raw, &ty, ir_ty);
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    InstOp::ArrayStore {
                        arr: sv.slots[0],
                        slice_meta: Some(sv.slots[1]),
                        idx,
                        offset: 0,
                        vals: vec![rhs],
                    },
                );
                Ok(true)
            }
            Type::Map(key_ty, val_ty) => {
                let Some(map) = self.lower_scalar(object)? else {
                    return Ok(false);
                };
                let Some(kval) = self.lower_expr_as(index, &key_ty)? else {
                    return Ok(false);
                };
                let Some(rhs_raw) = self.lower_scalar(value)? else {
                    return Ok(false);
                };
                if key_ty.is_int()
                    && (val_ty.is_int() || val_ty.is_float() || *val_ty == Type::Bool)
                {
                    let key = kval.slots[0];
                    let found_val = self.func.new_val(IrType::Bool, DEF_PARAM);
                    let (iid, res) = self.func.push_inst(
                        self.cur_bb,
                        Some(ir_ty),
                        InstOp::MapGet {
                            map,
                            key,
                            found_val,
                        },
                    );
                    self.func.val_defs[found_val.0 as usize] = iid;
                    let lhs = res.unwrap();
                    let rhs = self.emit_assign_binop(op, lhs, rhs_raw, &ty, ir_ty);
                    self.func.push_inst(
                        self.cur_bb,
                        None,
                        InstOp::MapInsert {
                            map,
                            key,
                            val: rhs,
                        },
                    );
                    return Ok(true);
                }
                self.emit_map_assignment(
                    map,
                    (&key_ty, kval.slots),
                    &val_ty,
                    None,
                    vec![rhs_raw],
                    Some((op, ir_ty)),
                );
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
