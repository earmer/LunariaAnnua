//! Statement and branching control-flow lowering (`block`, `var`, `return`, `if`, `match`).

use std::collections::{HashMap, HashSet};

use lunaria_syntax::{AstId, AstNode, AstRange, Symbol};

use super::types::lower_type;
use super::{EnvVal, Lowerer};
use crate::ir::{BlockId, CmpOp, InstOp, IrType, Terminator, ValId};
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
                let outer_keys: HashSet<String> = self.env.keys().cloned().collect();
                for &sid in self.module.arena.slice(stmts) {
                    if !self.lower_stmt(sid)? {
                        return Ok(false);
                    }
                    if self.terminated {
                        break;
                    }
                }
                self.env.retain(|k, _| outer_keys.contains(k));
                Ok(true)
            }
            AstNode::VarDecl {
                name,
                init,
                ..
            } => self.lower_var_decl(stmt_id, name, init),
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
            } => self.lower_if(cond, capture, then_branch, else_branch),
            AstNode::While {
                cond,
                body,
            } => self.lower_while(cond, body),
            AstNode::For {
                binding,
                index,
                iter,
                body,
            } => self.lower_for(binding, index, iter, body),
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

    fn lower_var_decl(
        &mut self,
        stmt_id: AstId,
        name: Symbol,
        init: Option<AstId>,
    ) -> Result<bool, String> {
        let vname = self.module.interner.resolve(name).to_string();
        let ty = self.expr_type(stmt_id);
        let Some(ir_ty) = lower_type(self.checked, &ty) else {
            return Ok(false);
        };
        if ir_ty.slots() > 1 || matches!(ty, Type::Struct(_)) {
            let vs = if let Some(iid) = init {
                if let Some(vs) = self.lower_struct_expr(iid)? {
                    vs
                } else if let Type::Optional(_) = &ty
                    && let Some(v) = self.lower_expr(iid)?
                {
                    let one = self.emit_const_i64(1);
                    vec![one, v]
                } else {
                    return Ok(false);
                }
            } else {
                self.emit_default_vals(&ty)?
            };
            self.env.insert(vname, EnvVal::Struct(vs));
            return Ok(true);
        }
        let val = if let Some(iid) = init
            && !(matches!(self.module.arena.get(iid), AstNode::NilLit)
                && self.has_eager_default(&ty))
        {
            let Some(v) = self.lower_expr(iid)? else {
                return Ok(false);
            };
            v
        } else {
            self.emit_default_vals(&ty)?[0]
        };
        self.env.insert(vname, EnvVal::Scalar(val));
        Ok(true)
    }

    fn lower_return(&mut self, value: Option<AstId>) -> Result<bool, String> {
        let vals = if let Some(vid) = value {
            if let Some(vs) = self.lower_struct_expr(vid)? {
                vs
            } else if let Some(v) = self.lower_expr(vid)? {
                vec![v]
            } else {
                return Ok(false);
            }
        } else {
            vec![self.emit_const_i64(0)]
        };
        self.func.set_term(
            self.cur_bb,
            Terminator::Return {
                vals,
            },
        );
        self.terminated = true;
        Ok(true)
    }

    fn lower_if(
        &mut self,
        cond: AstId,
        capture: Option<Symbol>,
        then_branch: AstId,
        else_branch: Option<AstId>,
    ) -> Result<bool, String> {
        let pre_env = self.env.clone();
        let (cond_val, cap_binding) = if let Some(cap_sym) = capture {
            let Type::Optional(inner) = self.expr_type(cond) else {
                return Err("if capture requires an optional value".into());
            };
            let Some(vs) = self.lower_struct_expr(cond)? else {
                return Ok(false);
            };
            let cap_name = self.module.interner.resolve(cap_sym).to_string();
            let cap_val = if self.type_slots(&inner) <= 1 && vs.len() == 2 {
                EnvVal::Scalar(vs[1])
            } else {
                EnvVal::Struct(vs[1..].to_vec())
            };
            (vs[0], Some((cap_name, cap_val)))
        } else {
            let Some(cv) = self.lower_expr(cond)? else {
                return Ok(false);
            };
            (cv, None)
        };
        let then_bb = self.func.new_block();
        let else_bb = self.func.new_block();
        let merge_bb = self.func.new_block();

        self.func.set_term(
            self.cur_bb,
            Terminator::Branch {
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
        if let Some((cname, cval)) = cap_binding {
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
        pre_env: HashMap<String, EnvVal>,
        merge_bb: BlockId,
        then_end: BlockId,
        then_term: bool,
        then_env: HashMap<String, EnvVal>,
        else_end: BlockId,
        else_term: bool,
        else_env: HashMap<String, EnvVal>,
    ) -> Result<bool, String> {
        let mut mutated_keys: Vec<String> =
            pre_env.keys().filter(|k| then_env.get(*k) != else_env.get(*k)).cloned().collect();
        mutated_keys.sort();

        let mut then_args = Vec::new();
        let mut else_args = Vec::new();
        let mut merged_env = pre_env;

        for k in mutated_keys {
            match (&then_env[&k], &else_env[&k]) {
                (EnvVal::Scalar(tv), EnvVal::Scalar(ev)) => {
                    let ty = self.func.val_types[tv.0 as usize];
                    let p = self.func.add_block_param(merge_bb, ty);
                    then_args.push(*tv);
                    else_args.push(*ev);
                    merged_env.insert(k, EnvVal::Scalar(p));
                }
                (EnvVal::Struct(tvs), EnvVal::Struct(evs)) if tvs.len() == evs.len() => {
                    let mut ps = Vec::with_capacity(tvs.len());
                    for (&tv, &ev) in tvs.iter().zip(evs.iter()) {
                        let ty = self.func.val_types[tv.0 as usize];
                        ps.push(self.func.add_block_param(merge_bb, ty));
                        then_args.push(tv);
                        else_args.push(ev);
                    }
                    merged_env.insert(k, EnvVal::Struct(ps));
                }
                _ => return Ok(false),
            }
        }

        if !then_term {
            self.func.set_term(
                then_end,
                Terminator::Jump {
                    target: merge_bb,
                    args: then_args,
                },
            );
        }
        if !else_term {
            self.func.set_term(
                else_end,
                Terminator::Jump {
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
        let Some(scr_val) = self.lower_expr(scrutinee)? else {
            return Ok(false);
        };
        let pre_env = self.env.clone();
        let merge_bb = self.func.new_block();
        let mut arm_ends: Vec<(BlockId, HashMap<String, EnvVal>)> = Vec::new();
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
            let tag_opt = self.resolve_match_pattern_tag(pattern, &scr_ty)?;
            let arm_bb = self.func.new_block();
            let next_bb = self.func.new_block();
            if let Some(tag) = tag_opt {
                self.cur_bb = cur_test_bb;
                let tv = self.emit_const_i64(tag);
                let eq = self
                    .func
                    .push_inst(
                        cur_test_bb,
                        Some(IrType::Bool),
                        InstOp::Cmp {
                            op: CmpOp::Eq,
                            lhs: scr_val,
                            rhs: tv,
                        },
                    )
                    .1
                    .unwrap();
                self.func.set_term(
                    cur_test_bb,
                    Terminator::Branch {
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
                    Terminator::Jump {
                        target: arm_bb,
                        args: Vec::new(),
                    },
                );
            }
            self.cur_bb = arm_bb;
            self.env = pre_env.clone();
            self.terminated = false;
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
        match *self.module.arena.get(pattern) {
            AstNode::IntLit(v) => Ok(Some(v)),
            AstNode::EnumShorthand {
                name,
            } => {
                let Type::Enum(eid) = *scr_ty else {
                    return Err("unsupported match pattern".into());
                };
                let vname = self.module.interner.resolve(name);
                Ok(self
                    .checked
                    .get_enum(eid)
                    .and_then(|e| e.variants.iter().find(|v| v.name == vname))
                    .map(|v| i64::from(v.tag)))
            }
            AstNode::Ident(sym) if self.module.interner.resolve(sym) == "_" => Ok(None),
            ref p => Err(format!("unsupported match pattern {p:?}")),
        }
    }

    fn merge_match_arms(
        &mut self,
        pre_env: HashMap<String, EnvVal>,
        merge_bb: BlockId,
        arm_ends: Vec<(BlockId, HashMap<String, EnvVal>)>,
    ) -> Result<bool, String> {
        let mut mutated_keys: Vec<String> = pre_env
            .keys()
            .filter(|k| arm_ends.iter().any(|(_, e)| e.get(*k) != pre_env.get(*k)))
            .cloned()
            .collect();
        mutated_keys.sort();

        let mut merged_env = pre_env;
        let mut end_args: Vec<Vec<ValId>> = vec![Vec::new(); arm_ends.len()];
        for k in mutated_keys {
            match &arm_ends[0].1[&k] {
                EnvVal::Scalar(v0) => {
                    let ty = self.func.val_types[v0.0 as usize];
                    let p = self.func.add_block_param(merge_bb, ty);
                    for (i, (_, e)) in arm_ends.iter().enumerate() {
                        let Some(v) = e[&k].as_scalar() else {
                            return Ok(false);
                        };
                        end_args[i].push(v);
                    }
                    merged_env.insert(k, EnvVal::Scalar(p));
                }
                EnvVal::Struct(vs0) => {
                    let mut ps = Vec::with_capacity(vs0.len());
                    for &v0 in vs0 {
                        let ty = self.func.val_types[v0.0 as usize];
                        ps.push(self.func.add_block_param(merge_bb, ty));
                    }
                    for (i, (_, e)) in arm_ends.iter().enumerate() {
                        let EnvVal::Struct(ref vs) = e[&k] else {
                            return Ok(false);
                        };
                        end_args[i].extend_from_slice(vs);
                    }
                    merged_env.insert(k, EnvVal::Struct(ps));
                }
            }
        }
        for ((bb, _), args) in arm_ends.into_iter().zip(end_args) {
            self.func.set_term(
                bb,
                Terminator::Jump {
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
