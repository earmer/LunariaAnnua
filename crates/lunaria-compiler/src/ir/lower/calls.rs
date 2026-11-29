//! Call, method, builtin (`std.io`, `std.math`, `arena_alloc`, `len`, `push`, `map.get`, `str.slice`),
//! and host-call lowering.

use lunaria_syntax::{AstId, AstNode, AstRange};

use super::Lowerer;
use super::helpers::host_import_name;
use super::types::lower_type;
use crate::checker::FnInfo;
use crate::ir::{DEF_PARAM, InstOp, IrType, ValId};
use crate::types::{Type, TypeDefId};

impl<'a> Lowerer<'a> {
    pub(super) fn lower_call_args(
        &mut self,
        finfo: &FnInfo,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        let mut arg_vals = Vec::new();
        if let Some(ref rty) = finfo.receiver_type
            && let AstNode::FieldAccess {
                object,
                ..
            } = *self.module.arena.get(callee)
        {
            if matches!(rty, Type::Struct(_)) {
                let Some(vs) = self.lower_struct_expr(object)? else {
                    return Ok(None);
                };
                arg_vals.extend(vs);
            } else {
                let Some(v) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                arg_vals.push(v);
            }
        }
        let mut ordered = vec![None; finfo.params.len()];
        for (i, &aid) in self.module.arena.slice(args).iter().enumerate() {
            let AstNode::CallArg {
                name,
                value,
            } = *self.module.arena.get(aid)
            else {
                return Ok(None);
            };
            let pos = name
                .and_then(|nsym| {
                    let nstr = self.module.interner.resolve(nsym);
                    finfo.params.iter().position(|p| p.name == nstr)
                })
                .or(Some(i));
            if let Some(idx) = pos.filter(|&idx| idx < ordered.len()) {
                ordered[idx] = Some(value);
            }
        }
        for (param, arg_opt) in finfo.params.iter().zip(ordered) {
            let Some(aval) = arg_opt else {
                return Ok(None);
            };
            if self.type_slots(&param.ty) > 1 {
                let Some(vs) = self.lower_struct_expr(aval)? else {
                    return Ok(None);
                };
                arg_vals.extend(vs);
            } else {
                let Some(v) = self.lower_expr(aval)? else {
                    return Ok(None);
                };
                arg_vals.push(v);
            }
        }
        Ok(Some(arg_vals))
    }

    pub(super) fn lower_scalar_call(
        &mut self,
        expr_id: AstId,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<ValId>, String> {
        if let Some(res) = self.try_lower_builtin_method_call(callee, args)? {
            return Ok(res);
        }

        if let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, expr_id)) {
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
            if let Some(host_name) = host_import_name(self.graph, self.checked, target_fn) {
                return self.lower_host_scalar_call(&finfo, host_name, callee, args);
            }
        }

        if let Some(v) = self.try_inline_leaf_call_scalar(expr_id, callee, args)? {
            return Ok(Some(v));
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
        let Some(ret_ty) = lower_type(self.checked, &finfo.ret) else {
            return Ok(None);
        };
        if ret_ty.slots() > 1 {
            return Ok(None);
        }
        let Some(arg_vals) = self.lower_call_args(&finfo, callee, args)? else {
            return Ok(None);
        };
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(ret_ty),
                InstOp::Call {
                    callee: finfo.id,
                    args: arg_vals,
                    extra_rets: Vec::new(),
                },
            )
            .1)
    }

    fn try_lower_builtin_method_call(
        &mut self,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<Option<ValId>>, String> {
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
            let Some(arr) = self.lower_expr(object)? else {
                return Ok(Some(None));
            };
            let Some(vals) = self.lower_any_vals(value, &elem)? else {
                return Ok(Some(None));
            };
            self.emit_str_retains(&elem, &vals);
            self.func.push_inst(
                self.cur_bb,
                None,
                InstOp::ArrayPush {
                    arr,
                    vals,
                },
            );
            return Ok(Some(Some(self.emit_const_i64(0))));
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

    fn lower_host_scalar_call(
        &mut self,
        finfo: &FnInfo,
        host_name: String,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<ValId>, String> {
        let Some(ret_ty) = lower_type(self.checked, &finfo.ret) else {
            return Ok(None);
        };
        let Some(arg_vals) = self.lower_call_args(finfo, callee, args)? else {
            return Ok(None);
        };
        let res_ty = if matches!(finfo.ret, Type::Unit) {
            None
        } else {
            Some(ret_ty)
        };
        let (_, val) = self.func.push_inst(
            self.cur_bb,
            res_ty,
            InstOp::CallHost {
                name: host_name,
                args: arg_vals,
                extra_ret: None,
            },
        );
        Ok(Some(val.unwrap_or_else(|| self.emit_const_i64(0))))
    }

    fn lower_arena_alloc_call(
        &mut self,
        id: TypeDefId,
        value: AstId,
    ) -> Result<Option<ValId>, String> {
        if let AstNode::StructLit {
            fields,
            ..
        } = *self.module.arena.get(value)
        {
            return self.lower_allocated_struct(id, true, fields);
        }
        let Some(src_ptr) = self.lower_expr(value)? else {
            return Ok(None);
        };
        let Some(s) = self.checked.get_struct(id) else {
            return Ok(None);
        };
        let total_slots: u8 = s
            .fields
            .iter()
            .fold(0u8, |acc, f| acc.saturating_add(self.type_slots(&f.ty).max(1)))
            .max(1);
        let dst_ptr = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::ArenaPtr),
                InstOp::ArenaAlloc {
                    size_bytes: u16::from(total_slots) * 8,
                    align_shift: 3,
                },
            )
            .1
            .unwrap();
        for off in 0..total_slots {
            let v = self.emit_mem_load(src_ptr, off, true, IrType::I64);
            self.emit_mem_store(dst_ptr, off, true, v);
        }
        Ok(Some(dst_ptr))
    }

    fn try_lower_len_call(
        &mut self,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<Option<ValId>>, String> {
        // `len(a)`
        if let AstNode::Ident(sym) = *self.module.arena.get(callee)
            && self.module.interner.resolve(sym) == "len"
            && let [arg] = self.module.arena.slice(args)
            && let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(*arg)
            && matches!(self.expr_type(value), Type::DynArray(_) | Type::Map(_, _))
        {
            let Some(arr) = self.lower_expr(value)? else {
                return Ok(Some(None));
            };
            return Ok(Some(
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
            ));
        }
        // `s.len()` or `a.len()`
        if let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(callee)
            && self.module.interner.resolve(field) == "len"
            && args.is_empty()
        {
            let obj_ty = self.expr_type(object);
            if obj_ty == Type::Str {
                let Some(vs) = self.lower_struct_expr(object)? else {
                    return Ok(Some(None));
                };
                return Ok(Some(
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::StrLen {
                                src: [vs[0], vs[1]],
                            },
                        )
                        .1,
                ));
            }
            if matches!(obj_ty, Type::DynArray(_) | Type::Map(_, _)) {
                let Some(arr) = self.lower_expr(object)? else {
                    return Ok(Some(None));
                };
                return Ok(Some(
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
                ));
            }
        }
        Ok(None)
    }

    fn lower_builtin_io_call(
        &mut self,
        fn_name: &str,
        args: AstRange,
    ) -> Result<Option<ValId>, String> {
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
            let Some(vals) = self.lower_any_vals(value, &arg_ty)? else {
                return Ok(None);
            };
            (format!("std.io.__{fn_name}_{suffix}"), vals)
        } else {
            return Err(format!("wrong argument count for `std.io.{fn_name}`"));
        };
        self.func.push_inst(
            self.cur_bb,
            None,
            InstOp::CallHost {
                name: host_name,
                args: arg_vals,
                extra_ret: None,
            },
        );
        Ok(Some(self.emit_const_i64(0)))
    }

    fn lower_builtin_math_call(
        &mut self,
        expr_id: AstId,
        fn_name: &str,
        args: AstRange,
    ) -> Result<Option<ValId>, String> {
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
                let Some(v) = self.lower_expr(value)? else {
                    return Ok(None);
                };
                arg_vals.push(v);
            }
        }
        let ret_ir = if call_ty == Type::I64 {
            IrType::I64
        } else {
            IrType::F64
        };
        let (_, val) = self.func.push_inst(
            self.cur_bb,
            Some(ret_ir),
            InstOp::CallHost {
                name: host_name,
                args: arg_vals,
                extra_ret: None,
            },
        );
        Ok(val)
    }

    pub(super) fn lower_struct_call(
        &mut self,
        expr_id: AstId,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        // `m.get(k)` -> Optional<V> (`[tag, val_slots...]`)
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

        if let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, expr_id))
            && let Some(host_name) = host_import_name(self.graph, self.checked, target_fn)
        {
            let finfo = self.checked.functions[target_fn.0].clone();
            if !matches!(finfo.ret, Type::Str) {
                return Ok(None);
            }
            let Some(arg_vals) = self.lower_call_args(&finfo, callee, args)? else {
                return Ok(None);
            };
            let extra_ret = self.func.new_val(IrType::I64, DEF_PARAM);
            let (iid, Some(first_val)) = self.func.push_inst(
                self.cur_bb,
                Some(IrType::I64),
                InstOp::CallHost {
                    name: host_name,
                    args: arg_vals,
                    extra_ret: Some(extra_ret),
                },
            ) else {
                return Ok(None);
            };
            self.func.val_defs[extra_ret.0 as usize] = iid;
            return Ok(Some(vec![first_val, extra_ret]));
        }

        if let Some(vs) = self.try_inline_leaf_call_struct(expr_id, callee, args)? {
            return Ok(Some(vs));
        }

        let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, expr_id)) else {
            return Ok(None);
        };
        let finfo = self.checked.functions[target_fn.0].clone();
        let ret_slots = self.type_slots(&finfo.ret);
        if ret_slots <= 1 {
            return Ok(None);
        }
        let Some(arg_vals) = self.lower_call_args(&finfo, callee, args)? else {
            return Ok(None);
        };
        let mut extra_rets = Vec::with_capacity((ret_slots - 1) as usize);
        for _ in 1..ret_slots {
            extra_rets.push(self.func.new_val(IrType::I64, DEF_PARAM));
        }
        let (iid, Some(first_val)) = self.func.push_inst(
            self.cur_bb,
            Some(IrType::I64),
            InstOp::Call {
                callee: finfo.id,
                args: arg_vals,
                extra_rets: extra_rets.clone(),
            },
        ) else {
            return Ok(None);
        };
        for &er in &extra_rets {
            self.func.val_defs[er.0 as usize] = iid;
        }
        let mut out = Vec::with_capacity(ret_slots as usize);
        out.push(first_val);
        out.extend(extra_rets);
        Ok(Some(out))
    }
}
