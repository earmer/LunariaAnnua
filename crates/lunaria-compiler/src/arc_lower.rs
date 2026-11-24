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

    lowerer.push_scope();
    let fn_span = to_arc_span(f.span);
    lowerer.builder.emit_scope_enter(fn_span);

    if let Some(rid) = receiver
        && let AstNode::Param {
            name,
            ..
        } = *module.arena.get(rid)
        && let Some(rty) = &f.receiver_type
    {
        let rname = module.interner.resolve(name).to_string();
        let vid = lowerer.builder.add_param(&rname, rty.is_arc_managed(), false, false);
        lowerer.bind_var(rname, vid);
    }

    for p in &f.params {
        let vid = lowerer.builder.add_param(&p.name, p.ty.is_arc_managed(), false, false);
        lowerer.bind_var(p.name.clone(), vid);
    }

    lowerer.lower_stmt(body);
    lowerer.builder.emit_scope_exit(fn_span);
    lowerer.pop_scope();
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
    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn bind_var(&mut self, name: String, id: VarId) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, id);
        }
    }

    fn lookup_var(&self, name: &str) -> Option<VarId> {
        for scope in self.scopes.iter().rev() {
            if let Some(&id) = scope.get(name) {
                return Some(id);
            }
        }
        None
    }

    fn lower_stmt(&mut self, stmt_id: AstId) {
        let span = to_arc_span(self.module.arena.span(stmt_id));
        match *self.module.arena.get(stmt_id) {
            AstNode::Block {
                stmts,
            } => {
                self.push_scope();
                self.builder.emit_scope_enter(span);
                for &sid in self.module.arena.slice(stmts) {
                    self.lower_stmt(sid);
                }
                self.builder.emit_scope_exit(span);
                self.pop_scope();
            }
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
                if let AstNode::Ident(sym) = *self.module.arena.get(target) {
                    let name = self.module.interner.resolve(sym);
                    if let Some(vid) = self.lookup_var(name) {
                        self.builder.emit_def(vid, src_var, DefKind::Assign, span);
                        return;
                    }
                }
                self.lower_expr(target, UseKind::Read);
            }
            AstNode::Return {
                value,
            } => {
                let ret_var = value.and_then(|vid| match *self.module.arena.get(vid) {
                    AstNode::Ident(sym) => self.lookup_var(self.module.interner.resolve(sym)),
                    _ => {
                        self.lower_expr(vid, UseKind::Consume);
                        None
                    }
                });
                self.builder.emit_return(ret_var, span);
            }
            AstNode::While {
                cond,
                body,
            } => {
                let head = self.builder.create_label();
                let exit = self.builder.create_label();
                self.builder.bind_label(head);
                self.lower_expr(cond, UseKind::Read);
                self.builder.emit_fork(exit, span);
                self.lower_stmt(body);
                self.builder.emit_loop(head, span);
                self.builder.bind_label(exit);
            }
            AstNode::For {
                binding,
                iter,
                body,
                ..
            } => {
                self.lower_expr(iter, UseKind::Read);
                let head = self.builder.create_label();
                let exit = self.builder.create_label();
                self.builder.bind_label(head);
                self.builder.emit_fork(exit, span);
                self.push_scope();
                self.builder.emit_scope_enter(span);
                let bname = self.module.interner.resolve(binding).to_string();
                let bvar = self.builder.add_local(&bname, false, false);
                self.builder.emit_def(bvar, None, DefKind::Decl, span);
                self.bind_var(bname, bvar);
                self.lower_stmt(body);
                self.builder.emit_scope_exit(span);
                self.pop_scope();
                self.builder.emit_loop(head, span);
                self.builder.bind_label(exit);
            }
            AstNode::ExprStmt {
                expr,
            } => {
                self.lower_expr(expr, UseKind::Read);
            }
            _ => {
                self.lower_expr(stmt_id, UseKind::Read);
            }
        }
    }

    fn lower_expr_for_def(&mut self, expr_id: AstId) -> Option<VarId> {
        if let AstNode::Ident(sym) = *self.module.arena.get(expr_id) {
            return self.lookup_var(self.module.interner.resolve(sym));
        }
        self.lower_expr(expr_id, UseKind::Consume);
        None
    }

    fn lower_expr(&mut self, expr_id: AstId, use_kind: UseKind) {
        let span = to_arc_span(self.module.arena.span(expr_id));
        match *self.module.arena.get(expr_id) {
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                if let Some(vid) = self.lookup_var(name) {
                    self.builder.emit_use(vid, use_kind, span);
                }
            }
            AstNode::Unary {
                operand,
                ..
            } => self.lower_expr(operand, UseKind::Read),
            AstNode::Binary {
                lhs,
                rhs,
                ..
            } => {
                self.lower_expr(lhs, UseKind::Read);
                self.lower_expr(rhs, UseKind::Read);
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
            AstNode::FieldAccess {
                object,
                ..
            } => self.lower_expr(object, UseKind::Read),
            AstNode::Index {
                object,
                index,
            } => {
                self.lower_expr(object, UseKind::Read);
                self.lower_expr(index, UseKind::Read);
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
                let end_lbl = self.builder.create_label();
                self.builder.emit_fork(else_lbl, span);
                self.lower_stmt(then_branch);
                if let Some(eb) = else_branch {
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
            } => {
                self.lower_expr(expr, UseKind::Consume);
                let ok_lbl = self.builder.create_label();
                self.builder.emit_fork(ok_lbl, span);
                self.builder.emit_early_exit(span);
                self.builder.bind_label(ok_lbl);
            }
            AstNode::Catch {
                expr,
                handler,
                ..
            } => {
                self.lower_expr(expr, UseKind::Consume);
                let ok_lbl = self.builder.create_label();
                self.builder.emit_fork(ok_lbl, span);
                self.lower_stmt(handler);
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
