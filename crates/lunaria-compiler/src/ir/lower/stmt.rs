//! Statement and branching control-flow lowering (`block`, `var`, `return`, `if`).

use std::collections::BTreeMap;

use lunaria_syntax::{AstId, AstNode, Symbol};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::LocalId;
use crate::ir::BlockId;
use crate::ir::sem::{SemOp, SemTerminator, SemType};
use crate::types::Type;

impl<'a> Lowerer<'a> {
    pub(super) fn lower_stmt(&mut self, stmt_id: AstId) -> Result<bool, String> {
        self.set_span(self.module.arena.span(stmt_id));
        if self.terminated {
            return Ok(true);
        }
        match *self.module.arena.get(stmt_id) {
            AstNode::Block {
                stmts,
            } => {
                for &sid in self.module.arena.slice(stmts) {
                    if !self.lower_stmt(sid)? {
                        return Ok(false);
                    }
                    if self.terminated {
                        break;
                    }
                }
                Ok(true)
            }
            AstNode::VarDecl {
                init,
                ..
            } => self.lower_var_decl(stmt_id, init),
            AstNode::Assign {
                target,
                op,
                value,
            } => self.lower_assign(target, op, value),
            AstNode::Return {
                value,
            } => self.lower_return(value),
            AstNode::If {
                cond,
                capture,
                then_branch,
                else_branch,
            } => self.lower_if(stmt_id, cond, capture, then_branch, else_branch),
            AstNode::While {
                cond,
                body,
            } => self.lower_while(cond, body),
            AstNode::Break {
                value: None,
            } => self.lower_break(),
            AstNode::Continue => self.lower_continue(),
            AstNode::ExprStmt {
                expr,
            } => {
                if matches!(*self.module.arena.get(expr), AstNode::If { .. }) {
                    return self.lower_stmt(expr);
                }
                Ok(self.lower_expr(expr)?.is_some())
            }
            _ => Ok(false),
        }
    }

    fn lower_var_decl(&mut self, stmt_id: AstId, init: Option<AstId>) -> Result<bool, String> {
        let lid = *self
            .checked
            .decl_locals
            .get(&(self.mod_id, stmt_id))
            .ok_or_else(|| "missing LocalId for VarDecl".to_string())?;
        let ty = self.expr_type(stmt_id);
        let val = if let Some(iid) = init
            && !(matches!(self.module.arena.get(iid), AstNode::NilLit)
                && self.has_eager_default(&ty))
        {
            let Some(lv) = self.lower_expr_as(iid, &ty)? else {
                return Ok(false);
            };
            lv
        } else {
            match self.emit_default_val(&ty)? {
                Some(v) => LoweredVal::new(v, ty),
                None => LoweredVal::unit(),
            }
        };
        self.env.insert(lid, val);
        Ok(true)
    }

    fn lower_return(&mut self, value: Option<AstId>) -> Result<bool, String> {
        let ret_ty = self.fn_ret_ty.clone();
        let val = if let Some(vid) = value {
            let Some(lv) = self.lower_expr_as(vid, &ret_ty)? else {
                return Ok(false);
            };
            lv.val
        } else {
            None
        };
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Return {
                val,
            },
        );
        self.terminated = true;
        Ok(true)
    }

    fn lower_if(
        &mut self,
        if_id: AstId,
        cond: AstId,
        capture: Option<Symbol>,
        then_branch: AstId,
        else_branch: Option<AstId>,
    ) -> Result<bool, String> {
        let pre_env = self.env.clone();
        let (cond_val, cap_binding) = if capture.is_some() {
            let Some(opt_lv) = self.lower_expr(cond)? else {
                return Ok(false);
            };
            let Type::Optional(inner) = opt_lv.ty else {
                return Ok(false);
            };
            let Some(opt_val) = opt_lv.val else {
                return Ok(false);
            };
            let is_some = self
                .func
                .push_inst(self.cur_bb, Some(SemType::Bool), SemOp::OptIsSome(opt_val))
                .1
                .unwrap();
            let cap_lid = *self
                .checked
                .decl_locals
                .get(&(self.mod_id, if_id))
                .ok_or_else(|| "missing LocalId for if-capture".to_string())?;
            (is_some, Some((cap_lid, opt_val, *inner)))
        } else {
            let Some(cv) = self.lower_scalar(cond)? else {
                return Ok(false);
            };
            (cv, None)
        };
        let then_bb = self.func.new_block();
        let else_bb = self.func.new_block();
        let merge_bb = self.func.new_block();

        self.func.set_term(
            self.cur_bb,
            SemTerminator::Branch {
                cond: cond_val,
                then_bb,
                then_args: Vec::new(),
                else_bb,
                else_args: Vec::new(),
            },
        );

        // Lower then
        self.cur_bb = then_bb;
        self.terminated = false;
        if let Some((cname, opt_val, inner_ty)) = cap_binding {
            let Some(inner_sem) = lower_type(&inner_ty) else {
                return Ok(false);
            };
            let unwrapped = self
                .func
                .push_inst(self.cur_bb, Some(inner_sem), SemOp::OptUnwrap(opt_val))
                .1
                .unwrap();
            let cval = if inner_ty == Type::Unit {
                LoweredVal::unit()
            } else {
                LoweredVal::new(unwrapped, inner_ty)
            };
            self.env.insert(cname, cval);
        }
        if !self.lower_stmt(then_branch)? {
            return Ok(false);
        }
        let then_end = self.cur_bb;
        let then_term = self.terminated;
        let then_env = self.env.clone();

        // Lower else
        self.cur_bb = else_bb;
        self.env = pre_env.clone();
        self.terminated = false;
        if let Some(eb) = else_branch {
            if !self.lower_stmt(eb)? {
                return Ok(false);
            }
        }
        let else_end = self.cur_bb;
        let else_term = self.terminated;
        let else_env = self.env.clone();

        if then_term && else_term {
            self.terminated = true;
            return Ok(true);
        }

        self.merge_if_branches(
            pre_env, merge_bb, then_end, then_term, then_env, else_end, else_term, else_env,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_if_branches(
        &mut self,
        pre_env: BTreeMap<LocalId, LoweredVal>,
        merge_bb: BlockId,
        then_end: BlockId,
        then_term: bool,
        then_env: BTreeMap<LocalId, LoweredVal>,
        else_end: BlockId,
        else_term: bool,
        else_env: BTreeMap<LocalId, LoweredVal>,
    ) -> Result<bool, String> {
        let mutated_keys: Vec<LocalId> =
            pre_env.keys().filter(|k| then_env.get(*k) != else_env.get(*k)).copied().collect();

        let mut then_args = Vec::new();
        let mut else_args = Vec::new();
        let mut merged_env = pre_env;

        for k in mutated_keys {
            let tlv = &then_env[&k];
            let elv = &else_env[&k];
            if let (Some(tv), Some(ev)) = (tlv.val, elv.val) {
                let ty = self.func.val_types[tv.0 as usize].clone();
                let p = self.func.add_block_param(merge_bb, ty);
                then_args.push(tv);
                else_args.push(ev);
                merged_env.insert(k, LoweredVal::new(p, tlv.ty.clone()));
            }
        }

        if !then_term {
            self.func.set_term(
                then_end,
                SemTerminator::Jump {
                    target: merge_bb,
                    args: then_args,
                },
            );
        }
        if !else_term {
            self.func.set_term(
                else_end,
                SemTerminator::Jump {
                    target: merge_bb,
                    args: else_args,
                },
            );
        }

        self.cur_bb = merge_bb;
        self.env = merged_env;
        self.terminated = false;
        Ok(true)
    }
}
