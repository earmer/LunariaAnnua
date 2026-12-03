//! Aggregate expression lowering (value structs, allocated ref/arena structs,
//! strings, format strings, and `str.slice`).

use lunaria_syntax::{AstId, AstNode, AstRange, FormatAlign, FormatKind, FormatSpec};

use super::{LoweredVal, Lowerer};
use crate::ir::ValId;
use crate::ir::sem::{SemOp, SemType};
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
    pub(super) fn lower_fmt_string(
        &mut self,
        parts: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let part_ids: Vec<AstId> = self.module.arena.slice(parts).to_vec();
        if part_ids.is_empty() {
            let v = self.emit_load_str(String::new());
            return Ok(Some(LoweredVal::new(v, Type::Str)));
        }
        if part_ids.len() == 1
            && let AstNode::StrLit(sym) = *self.module.arena.get(part_ids[0])
        {
            let text = self.module.interner.resolve(sym).to_string();
            let v = self.emit_load_str(text);
            return Ok(Some(LoweredVal::new(v, Type::Str)));
        }
        let buf = self.func.push_inst(self.cur_bb, Some(SemType::FmtBuf), SemOp::FmtNew).1.unwrap();
        let default_spec = lunaria_vm::FmtSpec::default().pack();
        for pid in part_ids {
            match *self.module.arena.get(pid) {
                AstNode::StrLit(sym) => {
                    let text = self.module.interner.resolve(sym).to_string();
                    let s = self.emit_load_str(text);
                    self.func.push_inst(
                        self.cur_bb,
                        None,
                        SemOp::FmtPush {
                            buf,
                            val: s,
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
                    let Some(val) = self.lower_scalar(expr)? else {
                        return Ok(None);
                    };
                    let kind = match ety {
                        Type::Str => lunaria_vm::FMT_KIND_STR,
                        Type::U64 | Type::U8 => lunaria_vm::FMT_KIND_U64,
                        Type::F64 | Type::F32 => lunaria_vm::FMT_KIND_F64,
                        Type::Bool => lunaria_vm::FMT_KIND_BOOL,
                        _ => lunaria_vm::FMT_KIND_I64,
                    };
                    self.func.push_inst(
                        self.cur_bb,
                        None,
                        SemOp::FmtPush {
                            buf,
                            val,
                            kind,
                            spec_packed,
                        },
                    );
                }
                _ => {}
            }
        }
        let res = self
            .func
            .push_inst(
                self.cur_bb,
                Some(SemType::Str),
                SemOp::FmtFinish {
                    buf,
                },
            )
            .1
            .unwrap();
        Ok(Some(LoweredVal::new(res, Type::Str)))
    }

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
        let id = match ty {
            Type::Struct(id) | Type::ArenaStruct(id) => id,
            _ => return Ok(None),
        };
        let Some(field_vals) = self.collect_struct_lit_fields(id, fields)? else {
            return Ok(None);
        };
        let (sem_ty, op) = if matches!(ty, Type::ArenaStruct(_)) {
            (
                SemType::ArenaStruct(id),
                SemOp::ArenaMake {
                    def: id,
                    fields: field_vals,
                },
            )
        } else {
            (
                SemType::Struct(id),
                SemOp::StructMake {
                    def: id,
                    fields: field_vals,
                },
            )
        };
        let val = self.func.push_inst(self.cur_bb, Some(sem_ty), op).1.unwrap();
        Ok(Some(LoweredVal::new(val, ty)))
    }

    pub(super) fn lower_allocated_struct(
        &mut self,
        id: TypeDefId,
        is_arena: bool,
        fields: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let Some(field_vals) = self.collect_struct_lit_fields(id, fields)? else {
            return Ok(None);
        };
        let (ty, sem_ty, op) = if is_arena {
            (
                Type::ArenaStruct(id),
                SemType::ArenaStruct(id),
                SemOp::ArenaMake {
                    def: id,
                    fields: field_vals,
                },
            )
        } else {
            (
                Type::RefStruct(id),
                SemType::RefStruct(id),
                SemOp::RefMake {
                    def: id,
                    fields: field_vals,
                },
            )
        };
        let obj = self.func.push_inst(self.cur_bb, Some(sem_ty), op).1.unwrap();
        Ok(Some(LoweredVal::new(obj, ty)))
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
