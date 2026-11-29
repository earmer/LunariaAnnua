//! Leaf-function call inlining during AST -> SSA IR lowering.

use std::collections::HashMap;

use lunaria_syntax::{AstId, AstNode, AstRange};

use super::{LoweredVal, Lowerer};

impl<'a> Lowerer<'a> {
    pub(super) fn try_inline_leaf_call(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<LoweredVal>, String> {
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
        let res = self.lower_expr_as(ret_expr, &f.ret)?;
        self.env = saved_env;
        Ok(res)
    }

    fn build_inline_call_env(
        &mut self,
        f: &crate::checker::FnInfo,
        receiver: Option<AstId>,
        callee: AstId,
        args: AstRange,
    ) -> Result<Option<HashMap<String, LoweredVal>>, String> {
        let mut call_env: HashMap<String, LoweredVal> = HashMap::new();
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
            let Some(lv) = self.lower_expr_as(object, rty)? else {
                return Ok(None);
            };
            call_env.insert(self.module.interner.resolve(name).to_string(), lv);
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
            let Some(lv) = self.lower_expr_as(value, &param.ty)? else {
                return Ok(None);
            };
            call_env.insert(param.name.clone(), lv);
        }
        Ok(Some(call_env))
    }
}
