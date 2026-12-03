//! Call, method, builtin (`std.io`, `std.math`, `arena_alloc`, `len`, `push`, `map.get`, `str.slice`),
//! and host-call lowering.

use lunaria_syntax::{AstId, AstNode, AstRange};

use super::helpers::host_import_name;
use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::FnInfo;
use crate::ir::ValId;
use crate::ir::sem::{SemOp, SemType};
use crate::types::{Type, TypeDefId};

impl<'a> Lowerer<'a> {
    fn resolve_ordered_call_args(&self, finfo: &FnInfo, args: AstRange) -> Option<Vec<AstId>> {
        let mut ordered = vec![None; finfo.params.len()];
        for (i, &aid) in self.module.arena.slice(args).iter().enumerate() {
            let AstNode::CallArg {
                name,
                value,
            } = *self.module.arena.get(aid)
            else {
                return None;
            };
            let pos = if let Some(nsym) = name {
                let nstr = self.module.interner.resolve(nsym);
                finfo.params.iter().position(|p| p.name == nstr)?
            } else {
                i
            };
            if pos >= ordered.len() || ordered[pos].is_some() {
                return None;
            }
            ordered[pos] = Some(value);
        }
        ordered.into_iter().collect()
    }

    pub(super) fn lower_call_args(
        &mut self,
        finfo: &FnInfo,
        callee: AstId,
        ordered_args: &[AstId],
    ) -> Result<Option<Vec<ValId>>, String> {
        let mut arg_vals = Vec::new();
        if let Some(ref rty) = finfo.receiver_type
            && let AstNode::FieldAccess {
                object,
                ..
            } = *self.module.arena.get(callee)
        {
            let Some(rv) = self.lower_expr_as(object, rty)? else {
                return Ok(None);
            };
            if let Some(v) = rv.val {
                arg_vals.push(v);
            }
        }
        if ordered_args.len() != finfo.params.len() {
            return Ok(None);
        }
        for (param, &aval) in finfo.params.iter().zip(ordered_args.iter()) {
            let Some(av) = self.lower_expr_as(aval, &param.ty)? else {
                return Ok(None);
            };
            if let Some(v) = av.val {
                arg_vals.push(v);
            }
        }
        Ok(Some(arg_vals))
    }

    pub(super) fn lower_call(
        &mut self,
        expr_id: AstId,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        // `s.slice(start, end)` -> str
        if let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(callee)
            && self.module.interner.resolve(field) == "slice"
            && self.expr_type(object) == Type::Str
        {
            return self.lower_str_slice_call(object, args);
        }

        // `m.get(k)` -> Optional<V>
        if let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(callee)
            && self.module.interner.resolve(field) == "get"
            && let Type::Map(key_ty, val_ty) = self.expr_type(object)
            && let [arg] = self.module.arena.slice(args)
            && let AstNode::CallArg {
                value: key_ast,
                ..
            } = *self.module.arena.get(*arg)
        {
            return self.lower_map_get_call(object, key_ast, &key_ty, &val_ty);
        }

        if let Some(res) = self.try_lower_builtin_method_call(callee, args)? {
            return Ok(res);
        }

        let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, expr_id)) else {
            let target = match self.module.arena.get(callee) {
                AstNode::Ident(name)
                | AstNode::FieldAccess {
                    field: name,
                    ..
                } => self.module.interner.resolve(*name),
                _ => "<expression>",
            };
            return Err(format!("unsupported call to `{target}`"));
        };
        let finfo = self.checked.functions[target_fn.0].clone();
        let target_mod = self.graph.get(finfo.module);
        if target_mod.is_builtin
            && target_mod.name == "std.io"
            && matches!(finfo.name.as_str(), "print" | "println")
        {
            return self.lower_builtin_io_call(&finfo.name, args);
        }
        if target_mod.is_builtin
            && target_mod.name == "std.math"
            && matches!(finfo.name.as_str(), "abs" | "min" | "max" | "clamp")
        {
            return self.lower_builtin_math_call(expr_id, &finfo.name, args);
        }

        let Some(ordered_args) = self.resolve_ordered_call_args(&finfo, args) else {
            return Ok(None);
        };

        if let Some(host_name) = host_import_name(self.graph, self.checked, target_fn) {
            return self.lower_host_call(&finfo, host_name, callee, &ordered_args);
        }

        if self.optimize
            && let Some(lv) = self.try_inline_leaf_call(&finfo, callee, &ordered_args)?
        {
            return Ok(Some(lv));
        }

        let Some(ret_ty) = lower_type(&finfo.ret) else {
            return Ok(None);
        };
        let Some(arg_vals) = self.lower_call_args(&finfo, callee, &ordered_args)? else {
            return Ok(None);
        };
        let res_ty = (ret_ty != SemType::Unit).then_some(ret_ty);
        let (_, val) = self.func.push_inst(
            self.cur_bb,
            res_ty,
            SemOp::Call {
                callee: finfo.id,
                args: arg_vals,
            },
        );
        Ok(Some(match val {
            Some(v) => LoweredVal::new(v, finfo.ret),
            None => LoweredVal::unit(),
        }))
    }

    fn try_lower_builtin_method_call(
        &mut self,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<Option<LoweredVal>>, String> {
        if let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(callee)
            && self.module.interner.resolve(field) == "push"
            && let Type::DynArray(elem) = self.expr_type(object)
            && let [arg] = self.module.arena.slice(args)
            && let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(*arg)
        {
            let Some(arr) = self.lower_scalar(object)? else {
                return Ok(Some(None));
            };
            let Some(val) = self.lower_expr_as(value, &elem)?.and_then(|v| v.val) else {
                return Ok(Some(None));
            };
            self.func.push_inst(
                self.cur_bb,
                None,
                SemOp::ArrPush {
                    arr,
                    val,
                },
            );
            return Ok(Some(Some(LoweredVal::unit())));
        }

        if let AstNode::Ident(sym) = *self.module.arena.get(callee)
            && self.module.interner.resolve(sym) == "arena_alloc"
            && let [arg] = self.module.arena.slice(args)
            && let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(*arg)
            && let Type::ArenaStruct(id) = self.expr_type(value)
        {
            return Ok(Some(self.lower_arena_alloc_call(id, value)?));
        }

        self.try_lower_len_call(callee, args)
    }

    fn lower_host_call(
        &mut self,
        finfo: &FnInfo,
        host_name: String,
        callee: AstId,
        ordered_args: &[AstId],
    ) -> Result<Option<LoweredVal>, String> {
        let Some(arg_vals) = self.lower_call_args(finfo, callee, ordered_args)? else {
            return Ok(None);
        };
        let Some(ret_ty) = lower_type(&finfo.ret) else {
            return Ok(None);
        };
        let res_ty = (ret_ty != SemType::Unit).then_some(ret_ty);
        let (_, val) = self.func.push_inst(
            self.cur_bb,
            res_ty,
            SemOp::CallHost {
                name: host_name,
                args: arg_vals,
            },
        );
        Ok(Some(match val {
            Some(v) => LoweredVal::new(v, finfo.ret.clone()),
            None => LoweredVal::unit(),
        }))
    }

    fn lower_arena_alloc_call(
        &mut self,
        id: TypeDefId,
        value: AstId,
    ) -> Result<Option<LoweredVal>, String> {
        if let AstNode::StructLit {
            fields,
            ..
        } = *self.module.arena.get(value)
        {
            return self.lower_allocated_struct(id, true, fields);
        }
        let Some(src_ptr) = self.lower_scalar(value)? else {
            return Ok(None);
        };
        let Some(s) = self.checked.get_struct(id) else {
            return Ok(None);
        };
        let field_tys: Vec<SemType> =
            s.fields.iter().map(|f| lower_type(&f.ty).unwrap_or(SemType::I64)).collect();
        let mut fields = Vec::with_capacity(field_tys.len());
        for (field_idx, fty) in field_tys.into_iter().enumerate() {
            let fv = self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(fty),
                    SemOp::ArenaFieldGet {
                        ptr: src_ptr,
                        field_idx,
                    },
                )
                .1
                .unwrap();
            fields.push(fv);
        }
        let dst_ptr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(SemType::ArenaStruct(id)),
                SemOp::ArenaMake {
                    def: id,
                    fields,
                },
            )
            .1
            .unwrap();
        Ok(Some(LoweredVal::new(dst_ptr, Type::ArenaStruct(id))))
    }

    fn try_lower_len_call(
        &mut self,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<Option<LoweredVal>>, String> {
        // `len(a)`
        if let AstNode::Ident(sym) = *self.module.arena.get(callee)
            && self.module.interner.resolve(sym) == "len"
            && let [arg] = self.module.arena.slice(args)
            && let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(*arg)
        {
            let vty = self.expr_type(value);
            if matches!(vty, Type::DynArray(_) | Type::Slice(_) | Type::Map(_, _)) {
                let Some(container) = self.lower_scalar(value)? else {
                    return Ok(Some(None));
                };
                let op = if matches!(vty, Type::Map(_, _)) {
                    SemOp::MapLen {
                        map: container,
                    }
                } else {
                    SemOp::ArrLen {
                        arr: container,
                    }
                };
                return Ok(Some(
                    self.func
                        .push_inst(self.cur_bb, Some(SemType::I64), op)
                        .1
                        .map(|v| LoweredVal::new(v, Type::I64)),
                ));
            }
        }
        // `s.len()` or `a.len()` or `m.len()`
        if let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(callee)
            && self.module.interner.resolve(field) == "len"
            && args.is_empty()
        {
            let obj_ty = self.expr_type(object);
            if obj_ty == Type::Str {
                let Some(s) = self.lower_scalar(object)? else {
                    return Ok(Some(None));
                };
                return Ok(Some(
                    self.func
                        .push_inst(self.cur_bb, Some(SemType::I64), SemOp::StrLen(s))
                        .1
                        .map(|v| LoweredVal::new(v, Type::I64)),
                ));
            }
            if matches!(obj_ty, Type::DynArray(_) | Type::Slice(_) | Type::Map(_, _)) {
                let Some(container) = self.lower_scalar(object)? else {
                    return Ok(Some(None));
                };
                let op = if matches!(obj_ty, Type::Map(_, _)) {
                    SemOp::MapLen {
                        map: container,
                    }
                } else {
                    SemOp::ArrLen {
                        arr: container,
                    }
                };
                return Ok(Some(
                    self.func
                        .push_inst(self.cur_bb, Some(SemType::I64), op)
                        .1
                        .map(|v| LoweredVal::new(v, Type::I64)),
                ));
            }
        }
        Ok(None)
    }

    fn lower_builtin_io_call(
        &mut self,
        fn_name: &str,
        args: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let arg_slice: Vec<AstId> = self.module.arena.slice(args).to_vec();
        let (host_name, arg_vals) = if fn_name == "println" && arg_slice.is_empty() {
            ("std.io.__println_empty".to_owned(), Vec::new())
        } else if let [arg] = arg_slice.as_slice()
            && let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(*arg)
        {
            let arg_ty = self.expr_type(value);
            let suffix = match arg_ty {
                Type::I64 | Type::I32 => "i64",
                Type::U64 | Type::U8 => "u64",
                Type::F64 | Type::F32 => "f64",
                Type::Bool => "bool",
                Type::Str => "str",
                _ => {
                    return Err(format!(
                        "unsupported argument type `{arg_ty}` for `std.io.{fn_name}`"
                    ));
                }
            };
            let Some(val) = self.lower_scalar(value)? else {
                return Ok(None);
            };
            (format!("std.io.__{fn_name}_{suffix}"), vec![val])
        } else {
            return Err(format!("wrong argument count for `std.io.{fn_name}`"));
        };
        self.func.push_inst(
            self.cur_bb,
            None,
            SemOp::CallHost {
                name: host_name,
                args: arg_vals,
            },
        );
        Ok(Some(LoweredVal::unit()))
    }

    fn lower_builtin_math_call(
        &mut self,
        expr_id: AstId,
        fn_name: &str,
        args: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let call_ty = self.expr_type(expr_id);
        let host_name = match (fn_name, &call_ty) {
            ("abs", Type::I64) => "std.math.__abs_i64".to_string(),
            ("min", Type::I64) => "std.math.__min_i64".to_string(),
            ("max", Type::I64) => "std.math.__max_i64".to_string(),
            ("clamp", Type::I64) => "std.math.__clamp_i64".to_string(),
            ("clamp", Type::F64) => "std.math.__clamp_f64".to_string(),
            (n, Type::F64) => format!("std.math.{n}"),
            _ => {
                return Err(format!("unsupported type `{call_ty}` for `std.math.{fn_name}`"));
            }
        };
        let mut arg_vals = Vec::new();
        for &aid in self.module.arena.slice(args) {
            if let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(aid)
            {
                let Some(v) = self.lower_scalar(value)? else {
                    return Ok(None);
                };
                arg_vals.push(v);
            }
        }
        let ret_sem = if call_ty == Type::I64 {
            SemType::I64
        } else {
            SemType::F64
        };
        let (_, val) = self.func.push_inst(
            self.cur_bb,
            Some(ret_sem),
            SemOp::CallHost {
                name: host_name,
                args: arg_vals,
            },
        );
        Ok(val.map(|v| LoweredVal::new(v, call_ty)))
    }
}
