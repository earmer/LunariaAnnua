//! Function body checking (Pass 4) and statement checking.

use lunaria_syntax::{AssignOp, AstId, AstNode};

use super::{FnId, TypeChecker, types_compatible};
use crate::types::Type;

impl<'a> TypeChecker<'a> {
    /// Pass 4: Type-check all function bodies.
    pub(super) fn check_all_bodies(&mut self) {
        for idx in 0..self.program.functions.len() {
            let f = &self.program.functions[idx];
            let (mod_id, ast_id, ret_ty, fn_name, fn_span, is_host) =
                (f.module, f.ast_id, f.ret.clone(), f.name.clone(), f.span, f.is_host);
            self.current_module = mod_id;
            self.current_fn = Some(FnId(idx));
            self.current_ret = ret_ty.clone();
            self.loop_depth = 0;
            self.scopes.clear();

            let AstNode::FnDecl {
                params: param_range,
                body,
                ..
            } = *self.module(mod_id).arena.get(ast_id)
            else {
                continue;
            };
            let param_ids = self.module(mod_id).arena.slice(param_range).to_vec();

            let always_returns = self.with_scope(|this| {
                for (p, pid) in
                    this.program.functions[idx].params.clone().into_iter().zip(param_ids)
                {
                    let pspan = this.module(mod_id).arena.span(pid);
                    let lid = this.define_local(p.name, p.ty, false, false, pspan);
                    this.program.decl_locals.insert((mod_id, pid), lid);
                }
                if is_host {
                    true
                } else {
                    this.check_stmt(body)
                }
            });

            if !is_host
                && ret_ty != Type::Unit
                && !matches!(ret_ty, Type::Unknown | Type::Error)
                && !always_returns
            {
                self.err(
                    mod_id,
                    "E3018",
                    format!(
                        "function `{fn_name}` returns `{ret_ty}` but not all control-flow paths return a value"
                    ),
                    fn_span,
                );
            }
        }
        self.current_fn = None;
    }

    pub(super) fn check_stmt(&mut self, stmt_id: AstId) -> bool {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let node = m.arena.get(stmt_id).clone();
        let span = m.arena.span(stmt_id);

        match node {
            AstNode::Block {
                stmts,
            } => {
                let list: Vec<AstId> = m.arena.slice(stmts).to_vec();
                self.with_scope(|this| {
                    let mut returns = false;
                    for sid in list {
                        if this.check_stmt(sid) {
                            returns = true;
                        }
                    }
                    returns
                })
            }
            AstNode::VarDecl {
                is_mut,
                is_const,
                name,
                ty,
                init,
            } => {
                let var_name = self.sym(mod_id, name);
                let ann_ty = ty.map(|tid| self.resolve_type(mod_id, tid));
                let init_ty = init.map(|iid| self.check_expr(iid, ann_ty.as_ref()));
                let final_ty = match (ann_ty, init_ty) {
                    (Some(a), Some(i)) => {
                        if !types_compatible(&a, &i) {
                            self.err(
                                mod_id,
                                "E3002",
                                format!(
                                    "type mismatch for `{var_name}`: expected `{a}`, found `{i}`"
                                ),
                                span,
                            );
                        }
                        a
                    }
                    (Some(t), None) | (None, Some(t)) => t,
                    (None, None) => Type::Unknown,
                };
                self.program.expr_types.insert((mod_id, stmt_id), final_ty.clone());
                let lid =
                    self.define_local(var_name, final_ty, is_mut && !is_const, is_const, span);
                self.program.decl_locals.insert((mod_id, stmt_id), lid);
                false
            }
            AstNode::Assign {
                target,
                op,
                value,
            } => {
                let tty = self.check_expr(target, None);
                let target_node = self.module(mod_id).arena.get(target).clone();
                match target_node {
                    AstNode::Ident(sym) => {
                        let name = self.sym(mod_id, sym);
                        if let Some((_, _, is_mut, is_const)) = self.lookup_local(&name) {
                            if !is_mut {
                                let msg = if is_const {
                                    format!("cannot reassign `const` `{name}`")
                                } else {
                                    format!("cannot reassign immutable binding `{name}`")
                                };
                                self.err(mod_id, "E3005", msg, span);
                            }
                        } else if self.program.module_consts.contains_key(&(mod_id, name.clone())) {
                            self.err(
                                mod_id,
                                "E3005",
                                format!("cannot reassign `const` `{name}`"),
                                span,
                            );
                        }
                    }
                    AstNode::FieldAccess {
                        ..
                    } => {
                        if !self.is_assignable_target(target) {
                            self.err(
                                mod_id,
                                "E3005",
                                "cannot assign to field of temporary value struct",
                                span,
                            );
                        } else if let Some(sym) = self.module(mod_id).arena.root_ident(target) {
                            let name = self.sym(mod_id, sym);
                            if let Some((_, root_ty, is_mut, _)) = self.lookup_local(&name)
                                && matches!(root_ty, Type::Struct(_))
                                && !is_mut
                            {
                                self.err(
                                    mod_id,
                                    "E3005",
                                    format!(
                                        "cannot mutate field of immutable value struct `{name}`"
                                    ),
                                    span,
                                );
                            }
                        }
                    }
                    _ => {}
                }
                let vty = self.check_expr(value, Some(&tty));
                if op != AssignOp::Assign
                    && !matches!(tty, Type::Unknown | Type::Error)
                    && !tty.is_numeric()
                {
                    self.err(
                        mod_id,
                        "E3013",
                        format!(
                            "compound assignment `{op:?}` requires numeric type, found `{tty}`"
                        ),
                        span,
                    );
                } else if !types_compatible(&tty, &vty) {
                    self.err(
                        mod_id,
                        "E3002",
                        format!("type mismatch in assignment: expected `{tty}`, found `{vty}`"),
                        span,
                    );
                }
                false
            }
            AstNode::If {
                cond,
                capture,
                then_branch,
                else_branch,
            } => {
                let cty = self.check_expr(cond, (capture.is_none()).then_some(&Type::Bool));
                if capture.is_none() && !types_compatible(&Type::Bool, &cty) {
                    self.err(
                        mod_id,
                        "E3002",
                        format!("`if` condition must be `bool`, found `{cty}`"),
                        span,
                    );
                }
                let then_returns = self.with_scope(|this| {
                    if let Some(cap_sym) = capture {
                        let inner = match cty {
                            Type::Optional(t) => *t,
                            other => other,
                        };
                        let cname = this.sym(mod_id, cap_sym);
                        let lid = this.define_local(cname, inner, false, false, span);
                        this.program.decl_locals.insert((mod_id, stmt_id), lid);
                    }
                    this.check_stmt(then_branch)
                });
                let else_returns = else_branch.is_some_and(|eb| self.check_stmt(eb));
                self.program.expr_types.insert((mod_id, stmt_id), Type::Unit);
                then_returns && else_returns
            }
            AstNode::Return {
                value,
            } => {
                let expected = self.current_ret.clone();
                if let Some(vid) = value {
                    let vty = self.check_expr(vid, Some(&expected));
                    if !types_compatible(&expected, &vty) {
                        self.err(
                            mod_id,
                            "E3003",
                            format!("return type mismatch: expected `{expected}`, found `{vty}`"),
                            span,
                        );
                    }
                } else if expected != Type::Unit && !matches!(expected, Type::Unknown | Type::Error)
                {
                    self.err(
                        mod_id,
                        "E3003",
                        format!("missing return value: expected `{expected}`"),
                        span,
                    );
                }
                true
            }
            AstNode::While {
                cond,
                body,
            } => {
                let cty = self.check_expr(cond, Some(&Type::Bool));
                if !types_compatible(&Type::Bool, &cty) {
                    self.err(
                        mod_id,
                        "E3002",
                        format!("`while` condition must be `bool`, found `{cty}`"),
                        span,
                    );
                }
                self.loop_depth += 1;
                let _ = self.check_stmt(body);
                self.loop_depth -= 1;
                false
            }
            AstNode::For {
                ..
            } => {
                self.err(mod_id, "E3900", "unsupported syntax: `for` loops (use `while`)", span);
                false
            }
            AstNode::ExprStmt {
                expr,
            } => {
                if matches!(self.module(mod_id).arena.get(expr), AstNode::If { .. }) {
                    self.check_stmt(expr)
                } else {
                    let _ = self.check_expr(expr, None);
                    false
                }
            }
            AstNode::Break {
                value: Some(_),
            } => {
                self.err(mod_id, "E3900", "unsupported syntax: `break` with value", span);
                false
            }
            AstNode::Break {
                value: None,
            } => {
                if self.loop_depth == 0 {
                    self.err(mod_id, "E3017", "`break` outside of loop", span);
                }
                false
            }
            AstNode::Continue => {
                if self.loop_depth == 0 {
                    self.err(mod_id, "E3017", "`continue` outside of loop", span);
                }
                false
            }
            AstNode::Error => false,
            _ => {
                let _ = self.check_expr(stmt_id, None);
                false
            }
        }
    }

    fn is_assignable_target(&self, target: AstId) -> bool {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        match *m.arena.get(target) {
            AstNode::Ident(_) => true,
            AstNode::Index {
                object,
                ..
            } => matches!(
                self.program.expr_type(mod_id, object),
                Some(Type::DynArray(_) | Type::Map(_, _) | Type::Unknown) | None
            ),
            AstNode::FieldAccess {
                object,
                ..
            } => match self.program.expr_type(mod_id, object) {
                Some(Type::RefStruct(_) | Type::Unknown) | None => true,
                Some(Type::Struct(_)) => self.is_assignable_target(object),
                _ => false,
            },
            _ => false,
        }
    }
}
