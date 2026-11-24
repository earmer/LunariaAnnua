//! Expression and call-site type checking.

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp, Span, UnaryOp};

use super::{FnId, TypeChecker};
use crate::types::Type;

impl<'a> TypeChecker<'a> {
    pub(super) fn check_expr(&mut self, expr_id: AstId, expected: Option<&Type>) -> Type {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let node = m.arena.get(expr_id).clone();
        let span = m.arena.span(expr_id);

        let ty = match node {
            AstNode::IntLit(_) => {
                if let Some(exp) = expected
                    && exp.is_int()
                {
                    exp.clone()
                } else {
                    Type::I64
                }
            }
            AstNode::FloatLit(_) => {
                if let Some(exp) = expected
                    && exp.is_float()
                {
                    exp.clone()
                } else {
                    Type::F64
                }
            }
            AstNode::StrLit(_) => Type::Str,
            AstNode::BoolLit(_) => Type::Bool,
            AstNode::NilLit => expected.cloned().unwrap_or(Type::Unknown),
            AstNode::Ident(sym) => {
                let name = m.interner.resolve(sym).to_string();
                if let Some(vty) = self.lookup_var(&name) {
                    vty
                } else if let Some(&target_mod) = m.imports.get(&name) {
                    Type::Module(target_mod)
                } else if let Some(&fid) = self.program.module_fns.get(&(mod_id, name.clone())) {
                    self.fn_signature_type(fid)
                } else if let Some(ty) = self.program.module_types.get(&(mod_id, name)) {
                    ty.clone()
                } else {
                    Type::Unknown
                }
            }
            AstNode::EnumShorthand {
                ..
            } => expected.cloned().unwrap_or(Type::Unknown),
            AstNode::Unary {
                op,
                operand,
            } => {
                let oty = self.check_expr(operand, expected);
                match op {
                    UnaryOp::Not => Type::Bool,
                    UnaryOp::Neg | UnaryOp::BitNot => oty,
                }
            }
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => {
                let lty = self.check_expr(lhs, None);
                let rty = self.check_expr(rhs, Some(&lty));
                match op {
                    BinOp::Eq
                    | BinOp::Ne
                    | BinOp::Lt
                    | BinOp::Le
                    | BinOp::Gt
                    | BinOp::Ge
                    | BinOp::And
                    | BinOp::Or => Type::Bool,
                    BinOp::Range | BinOp::RangeInclusive => Type::Slice(Box::new(Type::I64)),
                    BinOp::Coalesce => match lty {
                        Type::Optional(inner) => *inner,
                        _ => rty,
                    },
                    _ => {
                        if lty.is_float() || rty.is_float() {
                            if lty == Type::F32 || rty == Type::F32 {
                                Type::F32
                            } else {
                                Type::F64
                            }
                        } else {
                            lty
                        }
                    }
                }
            }
            AstNode::StructLit {
                ty,
                fields,
            } => {
                let sty = ty.map_or(Type::Unknown, |tid| self.check_expr(tid, None));
                if matches!(sty, Type::RefStruct(_)) {
                    self.mark_current_alloc();
                }
                let field_ids: Vec<AstId> = m.arena.slice(fields).to_vec();
                for fid in field_ids {
                    if let AstNode::StructLitField {
                        name: fname,
                        value,
                    } = *m.arena.get(fid)
                    {
                        let f_expected =
                            self.lookup_struct_field_type(&sty, m.interner.resolve(fname));
                        let _ = self.check_expr(value, f_expected.as_ref());
                    }
                }
                sty
            }
            AstNode::ArrayLit {
                elems,
            } => {
                let elem_ids: Vec<AstId> = m.arena.slice(elems).to_vec();
                let mut elem_ty = Type::Unknown;
                for eid in elem_ids {
                    elem_ty = self.check_expr(eid, None);
                }
                match expected {
                    Some(Type::Slice(e)) => Type::Slice(e.clone()),
                    Some(Type::DynArray(e)) => {
                        self.mark_current_alloc();
                        Type::DynArray(e.clone())
                    }
                    _ => {
                        self.mark_current_alloc();
                        Type::DynArray(Box::new(elem_ty))
                    }
                }
            }
            AstNode::MapLit {
                entries,
            } => {
                self.mark_current_alloc();
                let entry_ids: Vec<AstId> = m.arena.slice(entries).to_vec();
                let mut kt = Type::Unknown;
                let mut vt = Type::Unknown;
                for eid in entry_ids {
                    if let AstNode::MapEntry {
                        key,
                        value,
                    } = *m.arena.get(eid)
                    {
                        kt = self.check_expr(key, None);
                        vt = self.check_expr(value, None);
                    }
                }
                Type::Map(Box::new(kt), Box::new(vt))
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let obj_ty = self.check_expr(object, None);
                let field_name = m.interner.resolve(field).to_string();
                match obj_ty {
                    Type::Module(target_mod) => {
                        if let Some(&fid) =
                            self.program.module_fns.get(&(target_mod, field_name.clone()))
                        {
                            let is_pub = self.program.functions[fid.0].is_pub;
                            let fn_ty = self.fn_signature_type(fid);
                            self.check_fn_visibility(mod_id, target_mod, is_pub, &field_name, span);
                            fn_ty
                        } else if let Some(ty) =
                            self.program.module_types.get(&(target_mod, field_name))
                        {
                            ty.clone()
                        } else {
                            Type::Unknown
                        }
                    }
                    other => {
                        self.lookup_struct_field_type(&other, &field_name).unwrap_or(Type::Unknown)
                    }
                }
            }
            AstNode::Index {
                object,
                index,
            } => {
                let obj_ty = self.check_expr(object, None);
                let _ = self.check_expr(index, None);
                let is_slice_range = matches!(
                    self.module(mod_id).arena.get(index),
                    AstNode::FullRange
                        | AstNode::Binary {
                            op: BinOp::Range | BinOp::RangeInclusive,
                            ..
                        }
                );
                if is_slice_range {
                    match obj_ty {
                        Type::Slice(e) | Type::DynArray(e) => Type::Slice(e),
                        other => other,
                    }
                } else {
                    match obj_ty {
                        Type::Slice(e) | Type::DynArray(e) => *e,
                        Type::Map(_, v) => *v,
                        _ => Type::Unknown,
                    }
                }
            }
            AstNode::Cast {
                expr,
                ty,
            } => {
                let _ = self.check_expr(expr, None);
                self.resolve_type(mod_id, ty)
            }
            AstNode::Call {
                callee,
                args,
                trailing_block,
            } => self.check_call(expr_id, callee, args, trailing_block, span),
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                let ty = self.check_expr(expr, expected);
                self.check_stmt(block);
                ty
            }
            AstNode::If {
                cond,
                capture,
                then_branch,
                else_branch,
            } => {
                let cty = self.check_expr(cond, None);
                self.push_scope();
                if let Some(cap_sym) = capture {
                    let inner = match cty {
                        Type::Optional(t) | Type::Weak(t) => *t,
                        other => other,
                    };
                    self.define_var(m.interner.resolve(cap_sym).to_string(), inner);
                }
                self.check_stmt(then_branch);
                self.pop_scope();
                if let Some(eb) = else_branch {
                    self.check_stmt(eb);
                }
                Type::Unit
            }
            AstNode::Match {
                scrutinee,
                arms,
            } => {
                let sty = self.check_expr(scrutinee, None);
                let arm_ids: Vec<AstId> = m.arena.slice(arms).to_vec();
                for aid in arm_ids {
                    if let AstNode::MatchArm {
                        pattern,
                        guard,
                        body,
                    } = *m.arena.get(aid)
                    {
                        self.push_scope();
                        self.bind_pattern(pattern, &sty);
                        if let Some(g) = guard {
                            let _ = self.check_expr(g, Some(&Type::Bool));
                        }
                        self.check_stmt(body);
                        self.pop_scope();
                    }
                }
                Type::Unit
            }
            AstNode::Closure {
                params,
                ret_type,
                body,
            } => {
                self.push_scope();
                let mut ptys = Vec::new();
                for &pid in m.arena.slice(params) {
                    if let AstNode::Param {
                        name,
                        ty,
                        ..
                    } = *m.arena.get(pid)
                    {
                        let pty = ty.map_or(Type::I64, |tid| self.resolve_type(mod_id, tid));
                        self.define_var(m.interner.resolve(name).to_string(), pty.clone());
                        ptys.push(pty);
                    }
                }
                let rty = ret_type.map_or(Type::Unknown, |tid| self.resolve_type(mod_id, tid));
                let prev_ret = std::mem::replace(&mut self.current_ret, rty.clone());
                self.check_stmt(body);
                self.current_ret = prev_ret;
                self.pop_scope();
                Type::Fn {
                    params: ptys,
                    ret: Box::new(rty),
                }
            }
            AstNode::Try {
                expr,
            } => {
                let ety = self.check_expr(expr, None);
                match ety {
                    Type::Result(inner) => *inner,
                    other => other,
                }
            }
            AstNode::Catch {
                expr,
                binding,
                handler,
            } => {
                let ety = self.check_expr(expr, expected);
                self.push_scope();
                if let Some(bsym) = binding {
                    self.define_var(
                        m.interner.resolve(bsym).to_string(),
                        Type::BuiltinNamed("Error".to_string()),
                    );
                }
                self.check_stmt(handler);
                self.pop_scope();
                match ety {
                    Type::Result(inner) => *inner,
                    other => other,
                }
            }
            _ => Type::Unknown,
        };

        self.program.expr_types.insert((mod_id, expr_id), ty.clone());
        ty
    }

    fn check_call(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: AstRange,
        trailing_block: Option<AstId>,
        span: Span,
    ) -> Type {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let arg_ids: Vec<AstId> = m.arena.slice(args).to_vec();

        if let Some(ty) = self.check_builtin_call(callee, &arg_ids, span) {
            return ty;
        }

        // Resolve direct function, module-qualified function, or receiver method call.
        let resolved_fn = self.resolve_callee(callee);
        let ret_ty = if let Some(fid) = resolved_fn {
            self.program.call_targets.insert((mod_id, call_id), fid);
            self.record_call_edge(fid);
            let f = self.program.functions[fid.0].clone();
            self.check_fn_visibility(mod_id, f.module, f.is_pub, &f.name, span);
            for (i, &aid) in arg_ids.iter().enumerate() {
                if let AstNode::CallArg {
                    name,
                    value,
                } = *m.arena.get(aid)
                {
                    let expected = if let Some(nsym) = name {
                        let nstr = m.interner.resolve(nsym);
                        f.params.iter().find(|p| p.name == nstr).map(|p| &p.ty)
                    } else {
                        f.params.get(i).map(|p| &p.ty)
                    };
                    let _ = self.check_expr(value, expected);
                }
            }
            f.ret
        } else {
            let cty = self.check_expr(callee, None);
            for &aid in &arg_ids {
                if let AstNode::CallArg {
                    value,
                    ..
                } = *m.arena.get(aid)
                {
                    let _ = self.check_expr(value, None);
                }
            }
            match cty {
                Type::Fn {
                    ret,
                    ..
                } => *ret,
                other => other,
            }
        };

        if let Some(tb) = trailing_block {
            self.check_stmt(tb);
        }
        ret_ty
    }

    fn check_builtin_call(&mut self, callee: AstId, arg_ids: &[AstId], span: Span) -> Option<Type> {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let AstNode::Ident(sym) = *m.arena.get(callee) else {
            return None;
        };
        let name = m.interner.resolve(sym);
        match name {
            "arena_alloc" => {
                for &aid in arg_ids {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                    {
                        let vty = self.check_expr(value, None);
                        if !vty.is_arena_pod() {
                            self.err(
                                mod_id,
                                "E3103",
                                format!(
                                    "cannot allocate non-POD ARC-managed type `{vty}` in FrameArena"
                                ),
                                span,
                            );
                        }
                        return Some(vty);
                    }
                }
                Some(Type::Unit)
            }
            "weak" => {
                if let Some(&aid) = arg_ids.first()
                    && let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                {
                    let vty = self.check_expr(value, None);
                    return Some(Type::Weak(Box::new(vty)));
                }
                Some(Type::Weak(Box::new(Type::Unknown)))
            }
            "err" => {
                for &aid in arg_ids {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                    {
                        let _ = self.check_expr(value, Some(&Type::Str));
                    }
                }
                Some(self.current_ret.clone())
            }
            _ => {
                if name.starts_with("host_") {
                    self.mark_current_host_io();
                }
                None
            }
        }
    }

    fn resolve_callee(&mut self, callee: AstId) -> Option<FnId> {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        match *m.arena.get(callee) {
            AstNode::Ident(sym) => {
                let name = m.interner.resolve(sym).to_string();
                self.program.module_fns.get(&(mod_id, name)).copied()
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let obj_ty = self.check_expr(object, None);
                let field_name = m.interner.resolve(field).to_string();
                match obj_ty {
                    Type::Module(target_mod) => {
                        self.program.module_fns.get(&(target_mod, field_name)).copied()
                    }
                    other => self.program.methods.get(&(other, field_name)).copied(),
                }
            }
            _ => None,
        }
    }
}
