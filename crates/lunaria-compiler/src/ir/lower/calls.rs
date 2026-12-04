//! Call, method, builtin (`std.io`, `std.math`, `arena_alloc`, `len`, `push`, `map.get`, `str.slice`),
//! and host-call lowering.

use lunaria_syntax::{AstId, AstNode, AstRange};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::{BuiltinCall, FnInfo, ResolvedCall};
use crate::ir::ValId;
use crate::ir::sem::{SemOp, SemType};
use crate::types::Type;

impl<'a> Lowerer<'a> {
    fn reorder_call_args(&self, arg_order: &[usize], args: AstRange) -> Option<Vec<AstId>> {
        let slice = self.module.arena.slice(args);
        let mut ordered = Vec::with_capacity(arg_order.len());
        for &idx in arg_order {
            let &aid = slice.get(idx)?;
            let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(aid)
            else {
                return None;
            };
            ordered.push(value);
        }
        Some(ordered)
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
        let Some(resolved) = self.checked.resolved_calls.get(&(self.mod_id, expr_id)).cloned()
        else {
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

        match resolved {
            ResolvedCall::Builtin(BuiltinCall::StrSlice) => {
                let AstNode::FieldAccess {
                    object,
                    ..
                } = *self.module.arena.get(callee)
                else {
                    return Ok(None);
                };
                self.lower_str_slice_call(object, args)
            }
            ResolvedCall::Builtin(BuiltinCall::MapGet) => {
                let AstNode::FieldAccess {
                    object,
                    ..
                } = *self.module.arena.get(callee)
                else {
                    return Ok(None);
                };
                let Type::Map(key_ty, val_ty) = self.expr_type(object) else {
                    return Ok(None);
                };
                let [arg] = self.module.arena.slice(args) else {
                    return Ok(None);
                };
                let AstNode::CallArg {
                    value: key_ast,
                    ..
                } = *self.module.arena.get(*arg)
                else {
                    return Ok(None);
                };
                self.lower_map_get_call(object, key_ast, &key_ty, &val_ty)
            }
            ResolvedCall::Builtin(BuiltinCall::ArrayPush) => {
                let AstNode::FieldAccess {
                    object,
                    ..
                } = *self.module.arena.get(callee)
                else {
                    return Ok(None);
                };
                let Type::DynArray(elem) = self.expr_type(object) else {
                    return Ok(None);
                };
                let [arg] = self.module.arena.slice(args) else {
                    return Ok(None);
                };
                let AstNode::CallArg {
                    value,
                    ..
                } = *self.module.arena.get(*arg)
                else {
                    return Ok(None);
                };
                let Some(arr) = self.lower_scalar(object)? else {
                    return Ok(None);
                };
                let Some(val) = self.lower_expr_as(value, &elem)?.and_then(|v| v.val) else {
                    return Ok(None);
                };
                self.func.push_inst(
                    self.cur_bb,
                    None,
                    SemOp::ArrPush {
                        arr,
                        val,
                    },
                );
                Ok(Some(LoweredVal::unit()))
            }
            ResolvedCall::Builtin(BuiltinCall::Len) => self.lower_len_call(callee, args),
            ResolvedCall::Builtin(BuiltinCall::IoPrint) => {
                self.lower_builtin_io_call("print", args)
            }
            ResolvedCall::Builtin(BuiltinCall::IoPrintln) => {
                self.lower_builtin_io_call("println", args)
            }
            ResolvedCall::Builtin(BuiltinCall::MathAbs) => {
                self.lower_builtin_math_call(expr_id, "abs", args)
            }
            ResolvedCall::Builtin(BuiltinCall::MathMin) => {
                self.lower_builtin_math_call(expr_id, "min", args)
            }
            ResolvedCall::Builtin(BuiltinCall::MathMax) => {
                self.lower_builtin_math_call(expr_id, "max", args)
            }
            ResolvedCall::Builtin(BuiltinCall::MathClamp) => {
                self.lower_builtin_math_call(expr_id, "clamp", args)
            }
            ResolvedCall::HostFn {
                fn_id,
                host_name,
                arg_order,
            } => {
                let finfo = self.checked.functions[fn_id.0].clone();
                let Some(ordered_args) = self.reorder_call_args(&arg_order, args) else {
                    return Ok(None);
                };
                self.lower_host_call(&finfo, host_name, callee, &ordered_args)
            }
            ResolvedCall::UserFn {
                fn_id,
                arg_order,
            } => {
                let finfo = self.checked.functions[fn_id.0].clone();
                let Some(ordered_args) = self.reorder_call_args(&arg_order, args) else {
                    return Ok(None);
                };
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
        }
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

    fn lower_len_call(
        &mut self,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
        let target_ast = if let AstNode::FieldAccess {
            object,
            ..
        } = *self.module.arena.get(callee)
        {
            object
        } else if let [arg] = self.module.arena.slice(args)
            && let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(*arg)
        {
            value
        } else {
            return Ok(None);
        };
        let target_ty = self.expr_type(target_ast);
        let Some(target_val) = self.lower_scalar(target_ast)? else {
            return Ok(None);
        };
        let op = match target_ty {
            Type::Str => SemOp::StrLen(target_val),
            Type::Map(_, _) => SemOp::MapLen {
                map: target_val,
            },
            Type::DynArray(_) | Type::Slice(_) => SemOp::ArrLen {
                arr: target_val,
            },
            _ => return Ok(None),
        };
        Ok(self
            .func
            .push_inst(self.cur_bb, Some(SemType::I64), op)
            .1
            .map(|v| LoweredVal::new(v, Type::I64)))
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
