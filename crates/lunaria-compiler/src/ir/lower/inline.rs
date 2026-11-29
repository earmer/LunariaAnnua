//! Leaf-function call inlining during AST -> SSA IR lowering.

use std::collections::HashMap;

use lunaria_syntax::{AstId, AstNode, AstRange};

use super::{EnvVal, Lowerer};
use crate::ir::ValId;
use crate::types::Type;

impl<'a> Lowerer<'a> {
    pub(super) fn try_inline_leaf_call_scalar(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<ValId>, String> {
        Ok(self.try_inline_leaf_call_env(call_id, callee, args)?.and_then(|ev| ev.as_scalar()))
    }

    pub(super) fn try_inline_leaf_call_struct(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        Ok(match self.try_inline_leaf_call_env(call_id, callee, args)? {
            Some(EnvVal::Struct(vs)) => Some(vs),
            _ => None,
        })
    }

    fn try_inline_leaf_call_env(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<EnvVal>, String> {
        let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, call_id)) else {
            return Ok(None);
        };
        let f = self.checked.functions[target_fn.0].clone();
        if f.module != self.mod_id {
            return Ok(None);
        }
        let AstNode::FnDecl {
            receiver,
            body,
            ..
        } = *self.module.arena.get(f.ast_id)
        else {
            return Ok(None);
        };
        let AstNode::Block {
            stmts,
        } = *self.module.arena.get(body)
        else {
            return Ok(None);
        };
        let stmt_slice = self.module.arena.slice(stmts);
        if stmt_slice.is_empty() || stmt_slice.len() > 4 {
            return Ok(None);
        }
        let AstNode::Return {
            value: Some(ret_expr),
        } = *self.module.arena.get(*stmt_slice.last().unwrap())
        else {
            return Ok(None);
        };
        for &sid in &stmt_slice[..stmt_slice.len() - 1] {
            if !matches!(
                *self.module.arena.get(sid),
                AstNode::VarDecl {
                    init: Some(_),
                    ..
                }
            ) {
                return Ok(None);
            }
        }

        let Some(call_env) = self.build_inline_call_env(&f, receiver, callee, args)? else {
            return Ok(None);
        };

        let saved_env = std::mem::replace(&mut self.env, call_env);
        for &sid in &stmt_slice[..stmt_slice.len() - 1] {
            if !self.lower_stmt(sid)? {
                self.env = saved_env;
                return Ok(None);
            }
        }
        let res = if matches!(f.ret, Type::Struct(_)) {
            self.lower_struct_expr(ret_expr)?.map(EnvVal::Struct)
        } else {
            self.lower_expr(ret_expr)?.map(EnvVal::Scalar)
        };
        self.env = saved_env;
        Ok(res)
    }

    fn build_inline_call_env(
        &mut self,
        f: &crate::checker::FnInfo,
        receiver: Option<AstId>,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<HashMap<String, EnvVal>>, String> {
        let mut call_env: HashMap<String, EnvVal> = HashMap::new();
        if let Some(rid) = receiver
            && let AstNode::Param {
                name,
                ..
            } = *self.module.arena.get(rid)
            && let Some(ref rty) = f.receiver_type
            && let AstNode::FieldAccess {
                object,
                ..
            } = *self.module.arena.get(callee)
        {
            let Some(ev) = self.lower_inline_arg(object, rty)? else {
                return Ok(None);
            };
            call_env.insert(self.module.interner.resolve(name).to_string(), ev);
        }

        let arg_slice = self.module.arena.slice(args);
        if arg_slice.len() != f.params.len() {
            return Ok(None);
        }
        for (param, &aid) in f.params.iter().zip(arg_slice.iter()) {
            let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(aid)
            else {
                return Ok(None);
            };
            let Some(ev) = self.lower_inline_arg(value, &param.ty)? else {
                return Ok(None);
            };
            call_env.insert(param.name.clone(), ev);
        }
        Ok(Some(call_env))
    }

    fn lower_inline_arg(&mut self, expr: AstId, ty: &Type) -> Result<Option<EnvVal>, String> {
        if matches!(ty, Type::Struct(_)) {
            Ok(self.lower_struct_expr(expr)?.map(EnvVal::Struct))
        } else {
            Ok(self.lower_expr(expr)?.map(EnvVal::Scalar))
        }
    }
}
