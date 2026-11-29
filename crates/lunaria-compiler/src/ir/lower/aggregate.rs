//! Multi-slot / aggregate expression lowering (structs, strings, format strings,
//! slices, optionals, and allocated ref/arena structs).

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp, FormatAlign, FormatKind, FormatSpec};

use super::types::lower_type;
use super::{EnvVal, Lowerer};
use crate::ir::{DEF_PARAM, InstOp, IrType, ValId};
use crate::types::{Type, TypeDefId};

fn pack_format_spec(spec: FormatSpec) -> u32 {
    let vm_spec = lunaria_vm::FmtSpec {
        width: spec.width.unwrap_or(0).min(255) as u8,
        precision: spec.precision.map_or(lunaria_vm::FMT_NO_PRECISION, |p| p.min(254) as u8),
        fill: spec.fill.map_or(b' ', |c| {
            if c.is_ascii() {
                c as u8
            } else {
                b' '
            }
        }),
        align: match spec.align {
            None => lunaria_vm::FMT_ALIGN_DEFAULT,
            Some(FormatAlign::Left) => lunaria_vm::FMT_ALIGN_LEFT,
            Some(FormatAlign::Right) => lunaria_vm::FMT_ALIGN_RIGHT,
            Some(FormatAlign::Center) => lunaria_vm::FMT_ALIGN_CENTER,
        },
        base: match spec.kind {
            None => lunaria_vm::FMT_BASE_DEC,
            Some(FormatKind::HexLower) => lunaria_vm::FMT_BASE_HEX_LOWER,
            Some(FormatKind::HexUpper) => lunaria_vm::FMT_BASE_HEX_UPPER,
            Some(FormatKind::Binary) => lunaria_vm::FMT_BASE_BIN,
            Some(FormatKind::Octal) => lunaria_vm::FMT_BASE_OCT,
        },
        zero_pad: spec.zero_pad,
        alternate: spec.alternate,
    };
    vm_spec.pack()
}

impl<'a> Lowerer<'a> {
    pub(super) fn lower_any_vals(
        &mut self,
        expr_id: AstId,
        ty: &Type,
    ) -> Result<Option<Vec<ValId>>, String> {
        if self.type_slots(ty) > 1 || matches!(ty, Type::Struct(_)) {
            self.lower_struct_expr(expr_id)
        } else {
            Ok(self.lower_expr(expr_id)?.map(|v| vec![v]))
        }
    }

    pub(super) fn lower_struct_expr(
        &mut self,
        expr_id: AstId,
    ) -> Result<Option<Vec<ValId>>, String> {
        self.set_span(self.module.arena.span(expr_id));
        match *self.module.arena.get(expr_id) {
            AstNode::NilLit => {
                let ty = self.expr_type(expr_id);
                if let Type::Optional(inner) = ty {
                    let w = self.type_slots(&inner).max(1) as usize + 1;
                    let vals = (0..w).map(|_| self.emit_const_i64(0)).collect();
                    return Ok(Some(vals));
                }
                Ok(None)
            }
            AstNode::StrLit(sym) => {
                let text = self.module.interner.resolve(sym).to_string();
                Ok(self.emit_load_str(text).map(|s| s.to_vec()))
            }
            AstNode::FormatStr {
                parts,
            } => self.lower_fmt_string(parts),
            AstNode::Binary {
                op: BinOp::Add,
                lhs,
                rhs,
            } if self.expr_type(lhs) == Type::Str => self.lower_str_concat(lhs, rhs),
            AstNode::Call {
                callee,
                args,
                ..
            } if matches!(
                self.module.arena.get(callee),
                AstNode::FieldAccess { object, field }
                    if self.module.interner.resolve(*field) == "slice"
                        && self.expr_type(*object) == Type::Str
            ) =>
            {
                let AstNode::FieldAccess {
                    object,
                    ..
                } = *self.module.arena.get(callee)
                else {
                    unreachable!()
                };
                self.lower_str_slice_call(object, args)
            }
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                match self.env.get(name) {
                    Some(EnvVal::Struct(vs)) => Ok(Some(vs.clone())),
                    _ => Ok(None),
                }
            }
            AstNode::FieldAccess {
                ..
            } => self.lower_struct_field_access(expr_id),
            AstNode::StructLit {
                fields,
                ..
            } => self.lower_struct_lit(expr_id, fields),
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            } => self.lower_struct_call(expr_id, callee, args),
            AstNode::ArrayLit {
                elems,
            } => self.lower_slice_lit(expr_id, elems),
            AstNode::Index {
                object,
                index,
            } => self.lower_struct_index(object, index),
            _ => Ok(None),
        }
    }

    fn lower_fmt_string(&mut self, parts: AstRange) -> Result<Option<Vec<ValId>>, String> {
        let part_ids: Vec<AstId> = self.module.arena.slice(parts).to_vec();
        if part_ids.is_empty() {
            return Ok(self.emit_load_str(String::new()).map(|s| s.to_vec()));
        }
        if part_ids.len() == 1
            && let AstNode::StrLit(sym) = *self.module.arena.get(part_ids[0])
        {
            let text = self.module.interner.resolve(sym).to_string();
            return Ok(self.emit_load_str(text).map(|s| s.to_vec()));
        }
        let Some(buf) = self.func.push_inst(self.cur_bb, Some(IrType::Ptr), InstOp::FmtNew).1
        else {
            return Ok(None);
        };
        let default_spec = lunaria_vm::FmtSpec::default().pack();
        for pid in part_ids {
            match *self.module.arena.get(pid) {
                AstNode::StrLit(sym) => {
                    let text = self.module.interner.resolve(sym).to_string();
                    let Some([ptr, len_val]) = self.emit_load_str(text) else {
                        return Ok(None);
                    };
                    self.func.push_inst(
                        self.cur_bb,
                        None,
                        InstOp::FmtPush {
                            buf,
                            val: ptr,
                            val_hi: Some(len_val),
                            kind: lunaria_vm::FMT_KIND_STR,
                            spec_packed: default_spec,
                        },
                    );
                }
                AstNode::FormatPart {
                    expr,
                    spec,
                } => {
                    let ety = self.expr_type(expr);
                    let spec_packed = pack_format_spec(spec);
                    if ety == Type::Str {
                        let Some(sv) = self.lower_struct_expr(expr)? else {
                            return Ok(None);
                        };
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::FmtPush {
                                buf,
                                val: sv[0],
                                val_hi: Some(sv[1]),
                                kind: lunaria_vm::FMT_KIND_STR,
                                spec_packed,
                            },
                        );
                    } else {
                        let Some(val) = self.lower_expr(expr)? else {
                            return Ok(None);
                        };
                        let kind = match ety {
                            Type::U64 | Type::U8 => lunaria_vm::FMT_KIND_U64,
                            Type::F64 | Type::F32 => lunaria_vm::FMT_KIND_F64,
                            Type::Bool => lunaria_vm::FMT_KIND_BOOL,
                            _ => lunaria_vm::FMT_KIND_I64,
                        };
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::FmtPush {
                                buf,
                                val,
                                val_hi: None,
                                kind,
                                spec_packed,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        let hi_val = self.func.new_val(IrType::I64, DEF_PARAM);
        let (iid, Some(lo_val)) = self.func.push_inst(
            self.cur_bb,
            Some(IrType::I64),
            InstOp::FmtFinish {
                buf,
                hi_val,
            },
        ) else {
            return Ok(None);
        };
        self.func.val_defs[hi_val.0 as usize] = iid;
        Ok(Some(vec![lo_val, hi_val]))
    }

    fn lower_str_concat(&mut self, lhs: AstId, rhs: AstId) -> Result<Option<Vec<ValId>>, String> {
        let (Some(lv), Some(rv)) = (self.lower_struct_expr(lhs)?, self.lower_struct_expr(rhs)?)
        else {
            return Ok(None);
        };
        let hi_val = self.func.new_val(IrType::I64, DEF_PARAM);
        let (iid, Some(lo_val)) = self.func.push_inst(
            self.cur_bb,
            Some(IrType::I64),
            InstOp::StrConcat {
                lhs: [lv[0], lv[1]],
                rhs: [rv[0], rv[1]],
                hi_val,
            },
        ) else {
            return Ok(None);
        };
        self.func.val_defs[hi_val.0 as usize] = iid;
        Ok(Some(vec![lo_val, hi_val]))
    }

    fn lower_struct_field_access(&mut self, expr_id: AstId) -> Result<Option<Vec<ValId>>, String> {
        if let Some((oname, off)) = self.resolve_local_struct_field(expr_id)
            && let Some(EnvVal::Struct(vs)) = self.env.get(&oname)
        {
            let w = self.type_slots(&self.expr_type(expr_id)).max(1) as usize;
            if (off as usize) + w <= vs.len() {
                return Ok(Some(vs[off as usize..off as usize + w].to_vec()));
            }
        }
        if let Some((base_ast, off, is_arena)) = self.resolve_mem_field(expr_id)
            && let Some(obj) = self.lower_expr(base_ast)?
        {
            let w = self.type_slots(&self.expr_type(expr_id)).max(1);
            let out =
                (0..w).map(|i| self.emit_mem_load(obj, off + i, is_arena, IrType::I64)).collect();
            return Ok(Some(out));
        }
        Ok(None)
    }

    fn lower_struct_lit(
        &mut self,
        expr_id: AstId,
        fields: AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        let id = match self.expr_type(expr_id) {
            Type::Struct(id) | Type::ArenaStruct(id) => id,
            _ => return Ok(None),
        };
        let Some(s) = self.checked.get_struct(id) else {
            return Ok(None);
        };
        let field_defs: Vec<(String, Type, usize)> = {
            let mut off = 0usize;
            s.fields
                .iter()
                .map(|f| {
                    let cur = off;
                    off += self.type_slots(&f.ty).max(1) as usize;
                    (f.name.clone(), f.ty.clone(), cur)
                })
                .collect()
        };
        let total_slots = self.type_slots(&Type::Struct(id)) as usize;
        let mut vals: Vec<Option<ValId>> = vec![None; total_slots];
        for &fid in self.module.arena.slice(fields) {
            let AstNode::StructLitField {
                name,
                value,
            } = *self.module.arena.get(fid)
            else {
                return Ok(None);
            };
            let fname = self.module.interner.resolve(name);
            let Some((_, fty, off)) = field_defs.iter().find(|(n, _, _)| n == fname) else {
                return Ok(None);
            };
            let Some(fvals) = self.lower_any_vals(value, fty)? else {
                return Ok(None);
            };
            for (i, v) in fvals.into_iter().enumerate() {
                vals[*off + i] = Some(v);
            }
        }
        for (_, fty, off) in &field_defs {
            if vals[*off].is_none() {
                for (i, v) in self.emit_default_vals(fty)?.into_iter().enumerate() {
                    vals[*off + i] = Some(v);
                }
            }
        }
        Ok(Some(vals.into_iter().map(|v| v.unwrap()).collect()))
    }

    pub(super) fn lower_allocated_struct(
        &mut self,
        id: TypeDefId,
        is_arena: bool,
        fields: AstRange,
    ) -> Result<Option<ValId>, String> {
        let Some(s) = self.checked.get_struct(id) else {
            return Ok(None);
        };
        let mut slot_offsets = Vec::with_capacity(s.fields.len());
        let mut total_slots = 0u8;
        for f in &s.fields {
            let w = lower_type(self.checked, &f.ty).map(|t| t.slots().max(1)).unwrap_or(1);
            slot_offsets.push((f.name.clone(), total_slots, f.ty.clone(), w));
            total_slots = total_slots.saturating_add(w);
        }
        let size_bytes = u16::from(total_slots.max(1)) * 8;
        let obj = if is_arena {
            self.func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::ArenaPtr),
                    InstOp::ArenaAlloc {
                        size_bytes,
                        align_shift: 3,
                    },
                )
                .1
                .unwrap()
        } else {
            let (arc_mask, str_mask) = self.struct_drop_masks(id)?;
            self.func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::ArcHandle),
                    InstOp::ArcAlloc {
                        size_bytes,
                        arc_mask,
                        str_mask,
                    },
                )
                .1
                .unwrap()
        };
        let mut inited = vec![false; total_slots as usize];
        for &fid in self.module.arena.slice(fields) {
            let AstNode::StructLitField {
                name,
                value,
            } = *self.module.arena.get(fid)
            else {
                return Ok(None);
            };
            let fname = self.module.interner.resolve(name);
            let Some((_, off, fty, _)) = slot_offsets.iter().find(|(n, _, _, _)| n == fname) else {
                return Ok(None);
            };
            let Some(vals) = self.lower_any_vals(value, fty)? else {
                return Ok(None);
            };
            if !is_arena {
                self.emit_str_retains(fty, &vals);
            }
            for (i, v) in vals.into_iter().enumerate() {
                let slot_off = *off + i as u8;
                inited[slot_off as usize] = true;
                self.emit_mem_store(obj, slot_off, is_arena, v);
            }
        }
        for (_, off, fty, w) in &slot_offsets {
            if !inited[*off as usize] {
                if !is_arena && self.has_eager_default(fty) {
                    let vals = self.emit_default_vals(fty)?;
                    for (i, v) in vals.into_iter().enumerate() {
                        self.emit_mem_store(obj, *off + i as u8, false, v);
                    }
                } else if is_arena {
                    let z = self.emit_const_i64(0);
                    for i in 0..*w {
                        self.emit_mem_store(obj, *off + i, true, z);
                    }
                }
            }
        }
        Ok(Some(obj))
    }

    pub(super) fn lower_str_slice_call(
        &mut self,
        object: AstId,
        args: AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        let arg_ids: Vec<AstId> = self.module.arena.slice(args).to_vec();
        if arg_ids.len() != 2 {
            return Ok(None);
        }
        let Some(sv) = self.lower_struct_expr(object)? else {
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
        let (Some(start), Some(end)) = (self.lower_expr(start_ast)?, self.lower_expr(end_ast)?)
        else {
            return Ok(None);
        };
        let hi_val = self.func.new_val(IrType::I64, DEF_PARAM);
        let (iid, Some(lo_val)) = self.func.push_inst(
            self.cur_bb,
            Some(IrType::I64),
            InstOp::StrSlice {
                src: [sv[0], sv[1]],
                start,
                end,
                hi_val,
            },
        ) else {
            return Ok(None);
        };
        self.func.val_defs[hi_val.0 as usize] = iid;
        Ok(Some(vec![lo_val, hi_val]))
    }
}
