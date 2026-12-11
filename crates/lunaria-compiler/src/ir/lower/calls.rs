//! Call, builtin (`len`, `push`, `map.get`, `str.slice`), and host-call lowering.

use lunaria_syntax::{AstId, AstNode, AstRange};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::{BuiltinCall, FnInfo, ResolvedCall};
use crate::ir::ValId;
use crate::ir::sem::{SemOp, SemType};
use crate::types::Type;

impl<'a> Lowerer<'a> {
    fn positional_call_args(&self, args: AstRange) -> Option<Vec<AstId>> {
        self.module
            .arena
            .slice(args)
            .iter()
            .map(|&aid| match *self.module.arena.get(aid) {
                AstNode::CallArg {
                    value,
                    ..
                } => Some(value),
                _ => None,
            })
            .collect()
    }

    pub(super) fn lower_call_args(
        &mut self,
        finfo: &FnInfo,
        ordered_args: &[AstId],
    ) -> Result<Option<Vec<ValId>>, String> {
        let mut arg_vals = Vec::new();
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
            ResolvedCall::HostFn {
                fn_id,
                host_name,
            } => {
                let finfo = self.checked.functions[fn_id.0].clone();
                let Some(ordered_args) = self.positional_call_args(args) else {
                    return Ok(None);
                };
                self.lower_host_call(&finfo, host_name, &ordered_args)
            }
            ResolvedCall::UserFn {
                fn_id,
            } => {
                let finfo = self.checked.functions[fn_id.0].clone();
                let Some(ordered_args) = self.positional_call_args(args) else {
                    return Ok(None);
                };
                let Some(ret_ty) = lower_type(&finfo.ret) else {
                    return Ok(None);
                };
                let Some(arg_vals) = self.lower_call_args(&finfo, &ordered_args)? else {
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
        ordered_args: &[AstId],
    ) -> Result<Option<LoweredVal>, String> {
        let Some(arg_vals) = self.lower_call_args(finfo, ordered_args)? else {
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
            Type::DynArray(_) => SemOp::ArrLen {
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
}
