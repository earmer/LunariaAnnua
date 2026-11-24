//! Function body checking (Pass 4), statement checking, and pattern binding.

use lunaria_syntax::{AstId, AstNode};

use super::{FnId, TypeChecker, types_compatible};
use crate::types::Type;

impl<'a> TypeChecker<'a> {
    /// Pass 4: Type-check all function bodies and collect direct allocations and call-graph edges.
    pub(super) fn check_all_bodies(&mut self) {
        let fn_count = self.program.functions.len();
        for idx in 0..fn_count {
            let fn_id = FnId(idx);
            let mod_id = self.program.functions[idx].module;
            let ast_id = self.program.functions[idx].ast_id;
            let ret_ty = self.program.functions[idx].ret.clone();

            self.current_module = mod_id;
            self.current_fn = Some(fn_id);
            self.current_ret = ret_ty;
            self.scopes.clear();
            self.push_scope();

            let m = self.module(mod_id);
            let AstNode::FnDecl {
                receiver,
                body,
                ..
            } = *m.arena.get(ast_id)
            else {
                continue;
            };

            if let Some(rid) = receiver
                && let AstNode::Param {
                    name,
                    ..
                } = *m.arena.get(rid)
                && let Some(rty) = self.program.functions[idx].receiver_type.clone()
            {
                let rname = m.interner.resolve(name).to_string();
                self.define_var(rname, rty);
            }

            let param_infos = self.program.functions[idx].params.clone();
            for p in param_infos {
                self.define_var(p.name, p.ty);
            }

            self.check_stmt(body);
            self.pop_scope();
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
                self.push_scope();
                let list: Vec<AstId> = m.arena.slice(stmts).to_vec();
                for sid in list {
                    self.check_stmt(sid);
                }
                self.pop_scope();
            }
            AstNode::VarDecl {
                name,
                ty,
                init,
                ..
            } => {
                let var_name = m.interner.resolve(name).to_string();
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
                    (Some(a), None) => a,
                    (None, Some(i)) => i,
                    (None, None) => Type::Unknown,
                };
                self.program.expr_types.insert((mod_id, stmt_id), final_ty.clone());
                self.define_var(var_name, final_ty);
            }
            AstNode::Assign {
                target,
                value,
                ..
            } => {
                let tty = self.check_expr(target, None);
                let _vty = self.check_expr(value, Some(&tty));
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
                let iter_ty = self.check_expr(iter, None);
                let elem_ty = match iter_ty {
                    Type::Slice(e) | Type::DynArray(e) => *e,
                    _ => Type::I64,
                };
                self.push_scope();
                if let Some(idx_sym) = index {
                    self.define_var(m.interner.resolve(idx_sym).to_string(), Type::I64);
                }
                self.define_var(m.interner.resolve(binding).to_string(), elem_ty);
                self.check_stmt(body);
                self.pop_scope();
            }
            AstNode::ExprStmt {
                expr,
            } => {
                let _ = self.check_expr(expr, None);
            }
            AstNode::Break {
                value,
            } => {
                if let Some(v) = value {
                    let _ = self.check_expr(v, None);
                }
            }
            AstNode::Continue | AstNode::Error => {}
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
                let variant_name = match *m.arena.get(callee) {
                    AstNode::EnumShorthand {
                        name,
                    }
                    | AstNode::Ident(name) => Some(m.interner.resolve(name).to_string()),
                    _ => None,
                };
                let payload_tys =
                    if let (Some(vname), Type::Enum(eid)) = (variant_name, scrutinee_ty) {
                        self.program
                            .get_enum(*eid)
                            .and_then(|e| e.variants.iter().find(|v| v.name == vname))
                            .map(|v| v.payload.clone())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                for (i, &aid) in m.arena.slice(args).iter().enumerate() {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                        && let AstNode::Ident(bsym) = *m.arena.get(value)
                    {
                        let pty = payload_tys.get(i).cloned().unwrap_or(Type::Unknown);
                        self.define_var(m.interner.resolve(bsym).to_string(), pty);
                    }
                }
            }
            AstNode::Ident(sym) => {
                self.define_var(m.interner.resolve(sym).to_string(), scrutinee_ty.clone());
            }
            _ => {}
        }
    }
}
