//! Lowers checked Lunaria function ASTs into `lunaria_arc` linear CFG IR and runs the ARC pass.

use std::collections::HashMap;

use lunaria_arc::{
    ArcPlan, CfgBuilder, CfgFunction, DefKind, Span as ArcSpan, UseKind, VarId, run_arc_pass,
};
use lunaria_syntax::{AstId, AstNode, Span};

use crate::checker::{CheckedProgram, FnId};
use crate::resolver::{LoadedModule, ModuleGraph};
use crate::types::{ModuleId, Type};

/// Result of running the ARC pass on a single function.
#[derive(Debug)]
pub struct FunctionArcResult {
    pub fn_id: FnId,
    pub cfg: CfgFunction,
    pub plan: ArcPlan,
}

/// Lowers every function in `checked` to `lunaria_arc::CfgFunction` and runs `run_arc_pass`.
pub fn run_arc_for_program(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
) -> Vec<FunctionArcResult> {
    let mut results = Vec::with_capacity(checked.functions.len());
    for f in &checked.functions {
        let m = graph.get(f.module);
        let cfg = lower_function_to_cfg(m, checked, f.id);
        let plan = run_arc_pass(&cfg);
        results.push(FunctionArcResult {
            fn_id: f.id,
            cfg,
            plan,
        });
    }
    results
}

fn to_arc_span(s: Span) -> ArcSpan {
    ArcSpan::new(s.start, s.end)
}

fn lower_function_to_cfg(
    module: &LoadedModule,
    checked: &CheckedProgram,
    fn_id: FnId,
) -> CfgFunction {
    let f = &checked.functions[fn_id.0];
    let mut lowerer = ArcLowerer {
        module,
        mod_id: f.module,
        checked,
        builder: CfgBuilder::new(&f.name),
        scopes: Vec::new(),
    };

    let AstNode::FnDecl {
        receiver,
        body,
        ..
    } = *module.arena.get(f.ast_id)
    else {
        return lowerer.builder.build();
    };

    lowerer.in_scope(to_arc_span(f.span), |this| {
        if let Some(rid) = receiver
            && let AstNode::Param {
                name,
                ..
            } = *module.arena.get(rid)
            && let Some(rty) = &f.receiver_type
        {
            let rname = module.interner.resolve(name).to_string();
            let vid = this.builder.add_param(&rname, rty.is_arc_managed(), false, false);
            this.bind_var(rname, vid);
        }

        for p in &f.params {
            let vid = this.builder.add_param(&p.name, p.ty.is_arc_managed(), false, false);
            this.bind_var(p.name.clone(), vid);
        }

        this.lower_stmt(body);
    });
    lowerer.builder.build()
}

struct ArcLowerer<'a> {
    module: &'a LoadedModule,
    mod_id: ModuleId,
    checked: &'a CheckedProgram,
    builder: CfgBuilder,
    scopes: Vec<HashMap<String, VarId>>,
}

impl<'a> ArcLowerer<'a> {
    fn in_scope(&mut self, span: ArcSpan, f: impl FnOnce(&mut Self)) {
        self.scopes.push(HashMap::new());
        self.builder.emit_scope_enter(span);
        f(self);
        self.builder.emit_scope_exit(span);
        self.scopes.pop();
    }

    fn bind_var(&mut self, name: String, id: VarId) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, id);
        }
    }

    fn lookup_var(&self, name: &str) -> Option<VarId> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }

    fn lookup_ident(&self, id: AstId) -> Option<VarId> {
        match *self.module.arena.get(id) {
            AstNode::Ident(sym) => self.lookup_var(self.module.interner.resolve(sym)),
            _ => None,
        }
    }

    fn lower_loop(&mut self, span: ArcSpan, cond: Option<AstId>, body: impl FnOnce(&mut Self)) {
        let head = self.builder.create_label();
        let exit = self.builder.create_label();
        self.builder.bind_label(head);
        if let Some(c) = cond {
            self.lower_expr(c, UseKind::Read);
        }
        self.builder.emit_fork(exit, span);
        body(self);
        self.builder.emit_loop(head, span);
        self.builder.bind_label(exit);
    }

    fn lower_stmt(&mut self, stmt_id: AstId) {
        let span = to_arc_span(self.module.arena.span(stmt_id));
        match *self.module.arena.get(stmt_id) {
            AstNode::Block {
                stmts,
            } => self.in_scope(span, |this| {
                for &sid in this.module.arena.slice(stmts) {
                    this.lower_stmt(sid);
                }
            }),
            AstNode::VarDecl {
                is_mut,
                name,
                init,
                ..
            } => {
                let var_name = self.module.interner.resolve(name).to_string();
                let is_managed =
                    self.checked.expr_type(self.mod_id, stmt_id).is_some_and(Type::is_arc_managed);
                let src_var = init.and_then(|iid| self.lower_expr_for_def(iid));
                let vid = self.builder.add_local(&var_name, is_managed, is_mut);
                self.builder.emit_def(vid, src_var, DefKind::Decl, span);
                self.bind_var(var_name, vid);
            }
            AstNode::Assign {
                target,
                value,
                ..
            } => {
                let src_var = self.lower_expr_for_def(value);
                if let Some(vid) = self.lookup_ident(target) {
                    self.builder.emit_def(vid, src_var, DefKind::Assign, span);
                } else {
                    self.lower_expr(target, UseKind::Read);
                }
            }
            AstNode::Return {
                value,
            } => {
                let ret_var = value.and_then(|vid| {
                    self.lookup_ident(vid).or_else(|| {
                        self.lower_expr(vid, UseKind::Consume);
                        None
                    })
                });
                self.builder.emit_return(ret_var, span);
            }
            AstNode::While {
                cond,
                body,
            } => self.lower_loop(span, Some(cond), |this| this.lower_stmt(body)),
            AstNode::For {
                binding,
                iter,
                body,
                ..
            } => {
                self.lower_expr(iter, UseKind::Read);
                self.lower_loop(span, None, |this| {
                    this.in_scope(span, |this| {
                        let bname = this.module.interner.resolve(binding).to_string();
                        let bvar = this.builder.add_local(&bname, false, false);
                        this.builder.emit_def(bvar, None, DefKind::Decl, span);
                        this.bind_var(bname, bvar);
                        this.lower_stmt(body);
                    });
                });
            }
            AstNode::ExprStmt {
                expr,
            } => self.lower_expr(expr, UseKind::Read),
            _ => self.lower_expr(stmt_id, UseKind::Read),
        }
    }

    fn lower_expr_for_def(&mut self, expr_id: AstId) -> Option<VarId> {
        self.lookup_ident(expr_id).or_else(|| {
            self.lower_expr(expr_id, UseKind::Consume);
            None
        })
    }

    fn lower_expr(&mut self, expr_id: AstId, use_kind: UseKind) {
        let span = to_arc_span(self.module.arena.span(expr_id));
        match *self.module.arena.get(expr_id) {
            AstNode::Ident(sym) => {
                if let Some(vid) = self.lookup_var(self.module.interner.resolve(sym)) {
                    self.builder.emit_use(vid, use_kind, span);
                }
            }
            AstNode::Unary {
                operand: inner,
                ..
            }
            | AstNode::FieldAccess {
                object: inner,
                ..
            } => self.lower_expr(inner, UseKind::Read),
            AstNode::Binary {
                lhs: a,
                rhs: b,
                ..
            }
            | AstNode::Index {
                object: a,
                index: b,
            } => {
                self.lower_expr(a, UseKind::Read);
                self.lower_expr(b, UseKind::Read);
            }
            AstNode::Call {
                callee,
                args,
                trailing_block,
            } => {
                self.lower_expr(callee, UseKind::Read);
                for &aid in self.module.arena.slice(args) {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *self.module.arena.get(aid)
                    {
                        self.lower_expr(value, UseKind::Consume);
                    }
                }
                if let Some(tb) = trailing_block {
                    self.lower_stmt(tb);
                }
            }
            AstNode::StructLit {
                fields,
                ..
            } => {
                for &fid in self.module.arena.slice(fields) {
                    if let AstNode::StructLitField {
                        value,
                        ..
                    } = *self.module.arena.get(fid)
                    {
                        self.lower_expr(value, UseKind::Consume);
                    }
                }
            }
            AstNode::ArrayLit {
                elems,
            } => {
                for &eid in self.module.arena.slice(elems) {
                    self.lower_expr(eid, UseKind::Consume);
                }
            }
            AstNode::MapLit {
                entries,
            } => {
                for &eid in self.module.arena.slice(entries) {
                    if let AstNode::MapEntry {
                        key,
                        value,
                    } = *self.module.arena.get(eid)
                    {
                        self.lower_expr(key, UseKind::Consume);
                        self.lower_expr(value, UseKind::Consume);
                    }
                }
            }
            AstNode::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                self.lower_expr(cond, UseKind::Read);
                let else_lbl = self.builder.create_label();
                self.builder.emit_fork(else_lbl, span);
                self.lower_stmt(then_branch);
                if let Some(eb) = else_branch {
                    let end_lbl = self.builder.create_label();
                    self.builder.emit_goto(end_lbl, span);
                    self.builder.bind_label(else_lbl);
                    self.lower_stmt(eb);
                    self.builder.bind_label(end_lbl);
                } else {
                    self.builder.bind_label(else_lbl);
                }
            }
            AstNode::Try {
                expr,
            }
            | AstNode::Catch {
                expr,
                ..
            } => {
                let handler = match *self.module.arena.get(expr_id) {
                    AstNode::Catch {
                        handler,
                        ..
                    } => Some(handler),
                    _ => None,
                };
                self.lower_expr(expr, UseKind::Consume);
                let ok_lbl = self.builder.create_label();
                self.builder.emit_fork(ok_lbl, span);
                match handler {
                    Some(h) => self.lower_stmt(h),
                    None => {
                        self.builder.emit_early_exit(span);
                    }
                }
                self.builder.bind_label(ok_lbl);
            }
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                self.lower_expr(expr, UseKind::Read);
                self.lower_stmt(block);
            }
            _ => {}
        }
    }
}
