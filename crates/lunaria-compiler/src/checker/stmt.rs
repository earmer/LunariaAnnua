//! Function body checking (Pass 4), statement checking, and pattern binding.

use lunaria_syntax::{AstId, AstNode};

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
                body,
                ..
            } = *self.module(mod_id).arena.get(ast_id)
            else {
                continue;
            };

            self.with_scope(|this| {
                if let Some(rid) = receiver
                    && let AstNode::Param {
                        name,
                        ..
                    } = *this.module(mod_id).arena.get(rid)
                    && let Some(rty) = this.program.functions[idx].receiver_type.clone()
                {
                    let rname = this.sym(mod_id, name);
                    this.define_var(rname, rty);
                }
                for p in this.program.functions[idx].params.clone() {
                    this.define_var(p.name, p.ty);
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
                is_const,
                name,
                ty,
                init,
                ..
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
                self.define_binding(var_name, final_ty, is_const);
            }
            AstNode::Assign {
                target,
                value,
                ..
            } => {
                if let Some(sym) = m.arena.root_ident(target) {
                    let name = self.sym(mod_id, sym);
                    if self.is_const_var(mod_id, &name) {
                        self.err(
                            mod_id,
                            "E3005",
                            format!("cannot reassign `const` `{name}`"),
                            span,
                        );
                    }
                }
                let tty = self.check_expr(target, None);
                if matches!(*self.module(mod_id).arena.get(target), AstNode::FieldAccess { .. })
                    && !self.is_assignable_target(target)
                {
                    self.err(
                        mod_id,
                        "E3005",
                        "cannot assign to field of temporary value struct",
                        span,
                    );
                }
                let _ = self.check_expr(value, Some(&tty));
                if let AstNode::Index {
                    object,
                    ..
                } = *m.arena.get(target)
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
                }
            }
            AstNode::While {
                cond,
                body,
            } => {
                let _ = self.check_expr(cond, Some(&Type::Bool));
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
                        this.define_var(name, index_ty);
                    }
                    let bname = this.sym(mod_id, binding);
                    this.define_var(bname, elem_ty);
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
        match *m.arena.get(pat_id) {
            AstNode::Call {
                callee,
                args,
                ..
            } => {
                let vname = match *m.arena.get(callee) {
                    AstNode::EnumShorthand {
                        name,
                    }
                    | AstNode::Ident(name) => Some(self.sym(mod_id, name)),
                    _ => None,
                };
                let payload_tys = match (vname, scrutinee_ty) {
                    (Some(vn), Type::Enum(eid)) => self
                        .program
                        .get_enum(*eid)
                        .and_then(|e| e.variants.iter().find(|v| v.name == vn))
                        .map(|v| v.payload.clone())
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                for (i, &aid) in m.arena.slice(args).iter().enumerate() {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                        && let AstNode::Ident(bsym) = *m.arena.get(value)
                    {
                        let pty = payload_tys.get(i).cloned().unwrap_or(Type::Unknown);
                        self.define_var(self.sym(mod_id, bsym), pty);
                    }
                }
            }
            AstNode::Ident(sym) => self.define_var(self.sym(mod_id, sym), scrutinee_ty.clone()),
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
