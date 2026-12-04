//! Statement and branching control-flow lowering (`block`, `var`, `return`, `if`, `match`).

use std::collections::BTreeMap;

use lunaria_syntax::{AstId, AstNode, AstRange, Symbol, UnaryOp};

use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::{FieldAccessKind, LocalId};
use crate::ir::sem::{SemOp, SemTerminator, SemType};
use crate::ir::{BlockId, CmpOp, ValId};
use crate::types::{ModuleId, Type};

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
            AstNode::For {
                binding,
                index,
                iter,
                body,
            } => self.lower_for(stmt_id, binding, index, iter, body),
            AstNode::Break {
                value: None,
            } => self.lower_break(),
            AstNode::Continue => self.lower_continue(),
            AstNode::Match {
                scrutinee,
                arms,
            } => self.lower_match(scrutinee, arms),
            AstNode::ExprStmt {
                expr,
            } => {
                if matches!(
                    *self.module.arena.get(expr),
                    AstNode::If { .. } | AstNode::Match { .. }
                ) {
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

    fn lower_match(&mut self, scrutinee: AstId, arms: AstRange) -> Result<bool, String> {
        let scr_ty = self.expr_type(scrutinee);
        if !scr_ty.is_int() && !matches!(scr_ty, Type::Enum(_)) {
            return Err(format!("unsupported match scrutinee `{scr_ty}`"));
        }
        let Some(scr_val) = self.lower_scalar(scrutinee)? else {
            return Ok(false);
        };
        let is_u64 = self.func.val_types[scr_val.0 as usize] == SemType::U64;
        let pre_env = self.env.clone();
        let merge_bb = self.func.new_block();
        let mut arm_ends: Vec<(BlockId, BTreeMap<LocalId, LoweredVal>)> = Vec::new();
        let mut cur_test_bb = self.cur_bb;

        for &aid in self.module.arena.slice(arms) {
            let AstNode::MatchArm {
                pattern,
                body,
                guard: None,
            } = *self.module.arena.get(aid)
            else {
                return Err("unsupported match arm".into());
            };
            let pat_local = self.checked.decl_locals.get(&(self.mod_id, pattern)).copied();
            let tag_opt = if pat_local.is_some() {
                None
            } else {
                self.resolve_match_pattern_tag(pattern, &scr_ty)?
            };
            let arm_bb = self.func.new_block();
            let next_bb = self.func.new_block();
            if let Some(tag) = tag_opt {
                self.cur_bb = cur_test_bb;
                let tv = if is_u64 {
                    self.emit_const_u64(tag as u64)
                } else {
                    self.emit_const_i64(tag)
                };
                let eq = self
                    .func
                    .push_inst(
                        cur_test_bb,
                        Some(SemType::Bool),
                        SemOp::Cmp {
                            op: CmpOp::Eq,
                            lhs: scr_val,
                            rhs: tv,
                        },
                    )
                    .1
                    .unwrap();
                self.func.set_term(
                    cur_test_bb,
                    SemTerminator::Branch {
                        cond: eq,
                        then_bb: arm_bb,
                        then_args: Vec::new(),
                        else_bb: next_bb,
                        else_args: Vec::new(),
                    },
                );
            } else {
                self.func.set_term(
                    cur_test_bb,
                    SemTerminator::Jump {
                        target: arm_bb,
                        args: Vec::new(),
                    },
                );
            }
            self.cur_bb = arm_bb;
            self.env = pre_env.clone();
            self.terminated = false;
            if let Some(lid) = pat_local {
                self.env.insert(lid, LoweredVal::new(scr_val, scr_ty.clone()));
            }
            if !self.lower_stmt(body)? {
                return Ok(false);
            }
            if !self.terminated {
                arm_ends.push((self.cur_bb, self.env.clone()));
            }
            cur_test_bb = next_bb;
        }
        arm_ends.push((cur_test_bb, pre_env.clone()));

        self.merge_match_arms(pre_env, merge_bb, arm_ends)
    }

    fn resolve_match_pattern_tag(
        &self,
        pattern: AstId,
        scr_ty: &Type,
    ) -> Result<Option<i64>, String> {
        self.resolve_const_pattern_in_mod(self.mod_id, pattern, scr_ty, 0)
    }

    fn resolve_const_pattern_in_mod(
        &self,
        mod_id: ModuleId,
        pattern: AstId,
        scr_ty: &Type,
        depth: usize,
    ) -> Result<Option<i64>, String> {
        if depth > 16 {
            return Err("unsupported match pattern recursion".into());
        }
        let m = self.graph.get(mod_id);
        match *m.arena.get(pattern) {
            AstNode::IntLit(v) => Ok(Some(v)),
            AstNode::BoolLit(b) => Ok(Some(i64::from(b))),
            AstNode::Unary {
                op: UnaryOp::Neg,
                operand,
            } => {
                let inner =
                    self.resolve_const_pattern_in_mod(mod_id, operand, scr_ty, depth + 1)?;
                Ok(inner.map(i64::wrapping_neg))
            }
            AstNode::EnumShorthand {
                name,
            } => {
                let Type::Enum(eid) = *scr_ty else {
                    return Err("unsupported match pattern".into());
                };
                let vname = m.interner.resolve(name);
                Ok(self
                    .checked
                    .get_enum(eid)
                    .and_then(|e| e.variants.iter().find(|v| v.name == vname))
                    .map(|v| i64::from(v.tag)))
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                match self.checked.field_access_kind(mod_id, pattern) {
                    Some(FieldAccessKind::EnumVariant {
                        tag,
                    }) => return Ok(Some(i64::from(*tag))),
                    Some(FieldAccessKind::ModuleConst {
                        module: target_mod,
                        name,
                    }) => {
                        let Some(cinfo) =
                            self.checked.module_consts.get(&(*target_mod, name.clone()))
                        else {
                            return Err(format!("unknown constant `{name}` in match pattern"));
                        };
                        return self.resolve_const_pattern_in_mod(
                            *target_mod,
                            cinfo.init,
                            &cinfo.ty,
                            depth + 1,
                        );
                    }
                    _ => {}
                }
                if let AstNode::Ident(obj_sym) = *m.arena.get(object)
                    && let Type::Enum(eid) = *scr_ty
                {
                    let ename = m.interner.resolve(obj_sym);
                    let vname = m.interner.resolve(field);
                    if let Some(einfo) = self.checked.get_enum(eid)
                        && einfo.name == ename
                        && let Some(v) = einfo.variants.iter().find(|v| v.name == vname)
                    {
                        return Ok(Some(i64::from(v.tag)));
                    }
                }
                Err("unsupported match pattern".into())
            }
            AstNode::Ident(sym) => {
                let name = m.interner.resolve(sym);
                if depth == 0 && name == "_" {
                    return Ok(None);
                }
                if let Some(cinfo) = self.checked.module_consts.get(&(mod_id, name.to_string())) {
                    return self.resolve_const_pattern_in_mod(
                        mod_id,
                        cinfo.init,
                        &cinfo.ty,
                        depth + 1,
                    );
                }
                Err(format!("unsupported match pattern `{name}`"))
            }
            ref p => Err(format!("unsupported match pattern {p:?}")),
        }
    }

    fn merge_match_arms(
        &mut self,
        pre_env: BTreeMap<LocalId, LoweredVal>,
        merge_bb: BlockId,
        arm_ends: Vec<(BlockId, BTreeMap<LocalId, LoweredVal>)>,
    ) -> Result<bool, String> {
        let mutated_keys: Vec<LocalId> = pre_env
            .keys()
            .filter(|k| arm_ends.iter().any(|(_, e)| e.get(*k) != pre_env.get(*k)))
            .copied()
            .collect();

        let mut merged_env = pre_env;
        let mut end_args: Vec<Vec<ValId>> = vec![Vec::new(); arm_ends.len()];
        for k in mutated_keys {
            let lv0 = &arm_ends[0].1[&k];
            if let Some(v0) = lv0.val {
                let ty = self.func.val_types[v0.0 as usize].clone();
                let p = self.func.add_block_param(merge_bb, ty);
                for (i, (_, e)) in arm_ends.iter().enumerate() {
                    let Some(v) = e[&k].val else {
                        return Ok(false);
                    };
                    end_args[i].push(v);
                }
                merged_env.insert(k, LoweredVal::new(p, lv0.ty.clone()));
            }
        }
        for ((bb, _), args) in arm_ends.into_iter().zip(end_args) {
            self.func.set_term(
                bb,
                SemTerminator::Jump {
                    target: merge_bb,
                    args,
                },
            );
        }
        self.cur_bb = merge_bb;
        self.env = merged_env;
        self.terminated = false;
        Ok(true)
    }
}
