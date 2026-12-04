//! Function body checking (Pass 4), statement checking, and pattern binding.

use lunaria_syntax::{AssignOp, AstId, AstNode, UnaryOp};

use super::{FnId, TypeChecker, types_compatible};
use crate::types::Type;

impl<'a> TypeChecker<'a> {
    /// Pass 4: Type-check all function bodies and collect direct allocations and call-graph edges.
    pub(super) fn check_all_bodies(&mut self) {
        for idx in 0..self.program.functions.len() {
            let f = &self.program.functions[idx];
            let (mod_id, ast_id, ret_ty) = (f.module, f.ast_id, f.ret.clone());
            self.current_module = mod_id;
            self.current_fn = Some(FnId(idx));
            self.current_ret = ret_ty;
            self.scopes.clear();

            let AstNode::FnDecl {
                receiver,
                params: param_range,
                body,
                ..
            } = *self.module(mod_id).arena.get(ast_id)
            else {
                continue;
            };
            let param_ids = self.module(mod_id).arena.slice(param_range).to_vec();

            self.with_scope(|this| {
                if let Some(rid) = receiver
                    && let AstNode::Param {
                        name,
                        ..
                    } = *this.module(mod_id).arena.get(rid)
                    && let Some(rty) = this.program.functions[idx].receiver_type.clone()
                {
                    let rname = this.sym(mod_id, name);
                    let rspan = this.module(mod_id).arena.span(rid);
                    let lid = this.define_local(rname, rty, false, false, rspan);
                    this.program.decl_locals.insert((mod_id, rid), lid);
                }
                for (p, pid) in
                    this.program.functions[idx].params.clone().into_iter().zip(param_ids)
                {
                    let pspan = this.module(mod_id).arena.span(pid);
                    let lid = this.define_local(p.name, p.ty, false, false, pspan);
                    this.program.decl_locals.insert((mod_id, pid), lid);
                }
                this.check_stmt(body);
            });
        }
        self.current_fn = None;
    }

    pub(super) fn check_stmt(&mut self, stmt_id: AstId) {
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
                    for sid in list {
                        this.check_stmt(sid);
                    }
                });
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
                if init.is_none() && matches!(final_ty, Type::DynArray(_) | Type::Map(_, _)) {
                    self.mark_current_alloc();
                }
                self.program.expr_types.insert((mod_id, stmt_id), final_ty.clone());
                let lid =
                    self.define_local(var_name, final_ty, is_mut && !is_const, is_const, span);
                self.program.decl_locals.insert((mod_id, stmt_id), lid);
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
                if let AstNode::Index {
                    object,
                    ..
                } = *self.module(mod_id).arena.get(target)
                    && self
                        .program
                        .expr_type(mod_id, object)
                        .is_some_and(|ty| matches!(ty, Type::Map(_, _)))
                {
                    self.mark_current_alloc();
                }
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
                self.check_stmt(body);
            }
            AstNode::For {
                index,
                binding,
                iter,
                body,
            } => {
                let (index_ty, elem_ty) = match self.check_expr(iter, None) {
                    Type::Slice(e) | Type::DynArray(e) => (Type::I64, *e),
                    Type::Map(k, v) => {
                        if index.is_some() {
                            (*k, *v)
                        } else {
                            (Type::I64, *k)
                        }
                    }
                    _ => (Type::I64, Type::I64),
                };
                self.with_scope(|this| {
                    if let Some(idx_sym) = index {
                        let name = this.sym(mod_id, idx_sym);
                        let lid = this.define_local(name, index_ty, false, false, span);
                        this.program.for_key_locals.insert((mod_id, stmt_id), lid);
                    }
                    let bname = this.sym(mod_id, binding);
                    let lid = this.define_local(bname, elem_ty, false, false, span);
                    this.program.decl_locals.insert((mod_id, stmt_id), lid);
                    this.check_stmt(body);
                });
            }
            AstNode::ExprStmt {
                expr,
            } => {
                let _ = self.check_expr(expr, None);
            }
            AstNode::Break {
                value: Some(_),
            } => {
                self.err(mod_id, "E3900", "unsupported syntax: `break` with value", span);
            }
            AstNode::Break {
                value: None,
            }
            | AstNode::Continue
            | AstNode::Error => {}
            _ => {
                let _ = self.check_expr(stmt_id, None);
            }
        }
    }

    pub(super) fn bind_pattern(&mut self, pat_id: AstId, scrutinee_ty: &Type) {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let pspan = m.arena.span(pat_id);
        let pnode = m.arena.get(pat_id).clone();
        match pnode {
            AstNode::Ident(sym) => {
                let name = self.sym(mod_id, sym);
                if name == "_" {
                    return;
                }
                if let Some(c) = self.program.module_consts.get(&(mod_id, name.clone())).cloned() {
                    if !types_compatible(scrutinee_ty, &c.ty) {
                        self.err(
                            mod_id,
                            "E3002",
                            format!(
                                "match pattern type mismatch: expected `{scrutinee_ty}`, found `{}`",
                                c.ty
                            ),
                            pspan,
                        );
                    }
                    self.program.ident_resolutions.insert(
                        (mod_id, pat_id),
                        super::IdentTarget::ModuleConst {
                            module: mod_id,
                            name,
                        },
                    );
                } else {
                    let lid = self.define_local(name, scrutinee_ty.clone(), false, false, pspan);
                    self.program.decl_locals.insert((mod_id, pat_id), lid);
                }
            }
            AstNode::IntLit(_)
            | AstNode::Unary {
                op: UnaryOp::Neg,
                ..
            } => {
                if !matches!(scrutinee_ty, Type::Unknown | Type::Error) && !scrutinee_ty.is_int() {
                    self.err(
                        mod_id,
                        "E3002",
                        format!(
                            "integer match pattern incompatible with scrutinee type `{scrutinee_ty}`"
                        ),
                        pspan,
                    );
                }
            }
            AstNode::BoolLit(_) => {
                if !types_compatible(scrutinee_ty, &Type::Bool) {
                    self.err(
                        mod_id,
                        "E3002",
                        format!(
                            "bool match pattern incompatible with scrutinee type `{scrutinee_ty}`"
                        ),
                        pspan,
                    );
                }
            }
            AstNode::StrLit(_) => {
                if !types_compatible(scrutinee_ty, &Type::Str) {
                    self.err(
                        mod_id,
                        "E3002",
                        format!(
                            "string match pattern incompatible with scrutinee type `{scrutinee_ty}`"
                        ),
                        pspan,
                    );
                }
            }
            AstNode::EnumShorthand {
                ..
            }
            | AstNode::FieldAccess {
                ..
            } => {
                let pty = self.check_expr(pat_id, Some(scrutinee_ty));
                if !types_compatible(scrutinee_ty, &pty) {
                    self.err(
                        mod_id,
                        "E3002",
                        format!(
                            "match pattern type mismatch: expected `{scrutinee_ty}`, found `{pty}`"
                        ),
                        pspan,
                    );
                }
            }
            _ => {}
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
                Some(Type::DynArray(_) | Type::Slice(_) | Type::Map(_, _) | Type::Unknown) | None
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
