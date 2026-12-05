//! Loop statement lowering (`while`, `break`, `continue`) with explicit preheaders.

use std::collections::{BTreeMap, BTreeSet};

use lunaria_syntax::AstId;

use super::helpers::collect_env_vars;
use super::{LoopInfo, LoweredVal, Lowerer};
use crate::checker::LocalId;
use crate::ir::BlockId;
use crate::ir::sem::SemTerminator;

impl<'a> Lowerer<'a> {
    fn bind_loop_header_and_exit_params(
        &mut self,
        header_bb: BlockId,
        exit_bb: BlockId,
        loop_vars: &[LocalId],
        header_env: &mut BTreeMap<LocalId, LoweredVal>,
    ) -> Vec<LoweredVal> {
        let mut exit_env_vals = Vec::with_capacity(loop_vars.len());
        for k in loop_vars {
            let lv = &self.env[k];
            if let Some(v) = lv.val {
                let ty = self.func.val_types[v.0 as usize].clone();
                let hp = self.func.add_block_param(header_bb, ty.clone());
                let ep = self.func.add_block_param(exit_bb, ty);
                header_env.insert(*k, LoweredVal::new(hp, lv.ty.clone()));
                exit_env_vals.push(LoweredVal::new(ep, lv.ty.clone()));
            } else {
                exit_env_vals.push(LoweredVal::unit());
            }
        }
        exit_env_vals
    }

    pub(super) fn lower_while(&mut self, cond: AstId, body: AstId) -> Result<bool, String> {
        // Find all outer variables mutated inside the loop body.
        let mut mutated = BTreeSet::new();
        self.collect_assigned_vars(body, &mut mutated);
        let loop_vars: Vec<LocalId> =
            mutated.into_iter().filter(|k| self.env.contains_key(k)).collect();

        // Dedicated preheader block (enables LICM/BCE hoisting).
        let preheader_bb = self.func.new_block();
        let header_bb = self.func.new_block();
        let body_bb = self.func.new_block();
        let exit_bb = self.func.new_block();

        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: preheader_bb,
                args: Vec::new(),
            },
        );

        let init_args = collect_env_vars(&self.env, &loop_vars);
        self.func.set_term(
            preheader_bb,
            SemTerminator::Jump {
                target: header_bb,
                args: init_args,
            },
        );

        let mut header_env = self.env.clone();
        let exit_env_vals =
            self.bind_loop_header_and_exit_params(header_bb, exit_bb, &loop_vars, &mut header_env);

        self.cur_bb = header_bb;
        self.env = header_env;
        self.terminated = false;
        let Some(cond_val) = self.lower_scalar(cond)? else {
            return Ok(false);
        };
        let exit_args = collect_env_vars(&self.env, &loop_vars);
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Branch {
                cond: cond_val,
                then_bb: body_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: exit_args,
            },
        );

        self.loops.push(LoopInfo {
            header_bb,
            exit_bb,
            loop_vars: loop_vars.clone(),
        });
        self.cur_bb = body_bb;
        self.terminated = false;
        if !self.lower_stmt(body)? {
            return Ok(false);
        }
        self.loops.pop();

        if !self.terminated {
            let back_args = collect_env_vars(&self.env, &loop_vars);
            self.func.set_term(
                self.cur_bb,
                SemTerminator::Jump {
                    target: header_bb,
                    args: back_args,
                },
            );
        }

        self.cur_bb = exit_bb;
        self.terminated = false;
        for (k, ev) in loop_vars.into_iter().zip(exit_env_vals) {
            self.env.insert(k, ev);
        }
        Ok(true)
    }

    pub(super) fn lower_break(&mut self) -> Result<bool, String> {
        let Some(lp) = self.loops.last() else {
            return Ok(false);
        };
        let args = collect_env_vars(&self.env, &lp.loop_vars);
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: lp.exit_bb,
                args,
            },
        );
        self.terminated = true;
        Ok(true)
    }

    pub(super) fn lower_continue(&mut self) -> Result<bool, String> {
        let Some(lp) = self.loops.last() else {
            return Ok(false);
        };
        let args = collect_env_vars(&self.env, &lp.loop_vars);
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: lp.header_bb,
                args,
            },
        );
        self.terminated = true;
        Ok(true)
    }
}
