//! Expression and call-site type checking.

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp, Span, UnaryOp};

use super::{
    BuiltinCall, FieldTarget, FnId, IdentTarget, ResolvedCall, TypeChecker, types_compatible,
};
use crate::types::Type;

impl<'a> TypeChecker<'a> {
    pub(super) fn check_expr(&mut self, expr_id: AstId, expected: Option<&Type>) -> Type {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let node = m.arena.get(expr_id).clone();
        let span = m.arena.span(expr_id);

        self.depth += 1;
        if self.depth > super::MAX_RECURSION_DEPTH {
            self.err(mod_id, "E3010", "maximum nesting depth (512) exceeded", span);
            self.depth -= 1;
            return Type::Unknown;
        }

        let ty = match node {
            AstNode::IntLit(_) => expected.filter(|e| e.is_int()).cloned().unwrap_or(Type::I64),
            AstNode::FloatLit(_) => expected.filter(|e| e.is_float()).cloned().unwrap_or(Type::F64),
            AstNode::StrLit(sym) => {
                if m.interner.resolve(sym).len() > lunaria_vm::SSO_MAX_LEN {
                    self.mark_current_alloc();
                }
                Type::Str
            }
            AstNode::FormatStr {
                ..
            } => {
                self.err(mod_id, "E3900", "unsupported syntax: format strings `f\"...\"`", span);
                Type::Error
            }
            AstNode::BoolLit(_) => Type::Bool,
            AstNode::NilLit
            | AstNode::EnumShorthand {
                ..
            } => expected.cloned().unwrap_or(Type::Unknown),
            AstNode::Ident(sym) => {
                let name = self.sym(mod_id, sym);
                if let Some((lid, ty, _, _)) = self.lookup_local(&name) {
                    self.program
                        .ident_resolutions
                        .insert((mod_id, expr_id), IdentTarget::Local(lid));
                    ty
                } else if let Some(&id) = m.imports.get(&name) {
                    self.program
                        .ident_resolutions
                        .insert((mod_id, expr_id), IdentTarget::ModuleAlias(id));
                    Type::Module(id)
                } else if let Some(&fid) = self.program.module_fns.get(&(mod_id, name.clone())) {
                    self.program.ident_resolutions.insert((mod_id, expr_id), IdentTarget::Fn(fid));
                    self.fn_signature_type(fid)
                } else if let Some(ty) =
                    self.program.module_types.get(&(mod_id, name.clone())).cloned()
                {
                    if let Type::Enum(tid) = ty {
                        self.program
                            .ident_resolutions
                            .insert((mod_id, expr_id), IdentTarget::EnumType(tid));
                    }
                    ty
                } else if let Some(c) =
                    self.program.module_consts.get(&(mod_id, name.clone())).cloned()
                {
                    self.program.ident_resolutions.insert(
                        (mod_id, expr_id),
                        IdentTarget::ModuleConst {
                            module: mod_id,
                            name,
                        },
                    );
                    c.ty
                } else {
                    self.err(mod_id, "E3011", format!("unresolved identifier `{name}`"), span);
                    Type::Unknown
                }
            }
            AstNode::Unary {
                op,
                operand,
            } => {
                let oty = self.check_expr(operand, expected);
                if op == UnaryOp::Not {
                    Type::Bool
                } else {
                    oty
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
                    BinOp::Add if lty == Type::Str && rty == Type::Str => {
                        self.mark_current_alloc();
                        Type::Str
                    }
                    _ => {
                        if lty != Type::Unknown
                            && rty != Type::Unknown
                            && !((lty.is_int() && rty.is_int())
                                || (lty.is_float() && rty.is_float()))
                        {
                            self.err(
                                mod_id,
                                "E3013",
                                format!(
                                    "incompatible operand types `{lty}` and `{rty}` for operator `{op:?}`"
                                ),
                                span,
                            );
                            Type::Unknown
                        } else if lty == Type::F32 || rty == Type::F32 {
                            Type::F32
                        } else if lty.is_float() || rty.is_float() {
                            Type::F64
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
                self.check_type_visibility(mod_id, &sty, span);
                if matches!(sty, Type::RefStruct(_)) {
                    self.mark_current_alloc();
                }
                for fid in m.arena.slice(fields).to_vec() {
                    if let AstNode::StructLitField {
                        name: fname,
                        value,
                    } = *m.arena.get(fid)
                    {
                        let fname_str = self.sym(mod_id, fname);
                        let fspan = self.module(mod_id).arena.span(fid);
                        self.check_field_visibility(mod_id, &sty, &fname_str, fspan);
                        let f_expected = self.lookup_struct_field_type(&sty, &fname_str);
                        let _ = self.check_expr(value, f_expected.as_ref());
                    }
                }
                sty
            }
            AstNode::ArrayLit {
                elems,
            } => {
                let annotated = match expected {
                    Some(Type::Slice(elem) | Type::DynArray(elem)) => Some(elem.as_ref()),
                    _ => None,
                };
                let mut elem_ty = annotated.cloned();
                for eid in m.arena.slice(elems).to_vec() {
                    let actual = self.check_expr(eid, elem_ty.as_ref());
                    elem_ty.get_or_insert(actual);
                }
                self.mark_current_alloc();
                if let Some(Type::Slice(_)) = expected {
                    Type::Slice(Box::new(elem_ty.unwrap_or(Type::Unknown)))
                } else {
                    Type::DynArray(Box::new(elem_ty.unwrap_or(Type::Unknown)))
                }
            }
            AstNode::MapLit {
                entries,
            } => {
                self.mark_current_alloc();
                let (mut kt, mut vt) = match expected {
                    Some(Type::Map(key, value)) => (Some(*key.clone()), Some(*value.clone())),
                    _ => (None, None),
                };
                for eid in m.arena.slice(entries).to_vec() {
                    if let AstNode::MapEntry {
                        key,
                        value,
                    } = *m.arena.get(eid)
                    {
                        let found_key = self.check_expr(key, kt.as_ref());
                        let found_value = self.check_expr(value, vt.as_ref());
                        kt.get_or_insert(found_key);
                        vt.get_or_insert(found_value);
                    }
                }
                Type::Map(
                    Box::new(kt.unwrap_or(Type::Unknown)),
                    Box::new(vt.unwrap_or(Type::Unknown)),
                )
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let obj_ty = self.check_expr(object, None);
                let field_name = self.sym(mod_id, field);
                match obj_ty {
                    Type::Module(target_mod) => {
                        if let Some(&fid) =
                            self.program.module_fns.get(&(target_mod, field_name.clone()))
                        {
                            let is_pub = self.program.functions[fid.0].is_pub;
                            let fn_ty = self.fn_signature_type(fid);
                            self.check_fn_visibility(mod_id, target_mod, is_pub, &field_name, span);
                            fn_ty
                        } else if let Some(ty) = self
                            .program
                            .module_types
                            .get(&(target_mod, field_name.clone()))
                            .cloned()
                        {
                            self.check_type_visibility(mod_id, &ty, span);
                            ty
                        } else if let Some(cinfo) = self
                            .program
                            .module_consts
                            .get(&(target_mod, field_name.clone()))
                            .cloned()
                        {
                            if !cinfo.is_pub && target_mod != mod_id {
                                self.err(
                                    mod_id,
                                    "E3004",
                                    format!("const `{field_name}` is private"),
                                    span,
                                );
                            }
                            self.program.field_accesses.insert(
                                (mod_id, expr_id),
                                super::FieldAccessKind::ModuleConst {
                                    module: target_mod,
                                    name: field_name.clone(),
                                },
                            );
                            self.program.field_targets.insert(
                                (mod_id, expr_id),
                                FieldTarget::ModuleConst {
                                    module: target_mod,
                                    name: field_name,
                                },
                            );
                            cinfo.ty
                        } else {
                            self.err(
                                mod_id,
                                "E3012",
                                format!("unresolved member `{field_name}` in module"),
                                span,
                            );
                            Type::Unknown
                        }
                    }
                    Type::Slice(_) | Type::DynArray(_) | Type::Map(_, _) | Type::Str
                        if field_name == "len" =>
                    {
                        self.program
                            .field_accesses
                            .insert((mod_id, expr_id), super::FieldAccessKind::BuiltinLen);
                        self.program
                            .field_targets
                            .insert((mod_id, expr_id), FieldTarget::BuiltinLen);
                        Type::I64
                    }
                    Type::Enum(eid) => {
                        if let Some(tag) = self.program.enum_variant_tag(eid, &field_name) {
                            self.program.field_accesses.insert(
                                (mod_id, expr_id),
                                super::FieldAccessKind::EnumVariant {
                                    tag,
                                },
                            );
                            self.program.field_targets.insert(
                                (mod_id, expr_id),
                                FieldTarget::EnumVariant {
                                    tag,
                                },
                            );
                            Type::Enum(eid)
                        } else {
                            self.err(
                                mod_id,
                                "E3012",
                                format!("no variant `{field_name}` on enum"),
                                span,
                            );
                            Type::Unknown
                        }
                    }
                    Type::Optional(inner) => {
                        if let Some(ft) = self.lookup_struct_field_type(&inner, &field_name) {
                            Type::Optional(Box::new(ft))
                        } else {
                            self.err(
                                mod_id,
                                "E3012",
                                format!("no field `{field_name}` on type `?{inner}`"),
                                span,
                            );
                            Type::Unknown
                        }
                    }
                    Type::BuiltinNamed(ref n) if n == "Error" && field_name == "message" => {
                        Type::Str
                    }
                    Type::Unknown => Type::Unknown,
                    other => {
                        if let Some(ft) = self.lookup_struct_field_type(&other, &field_name) {
                            self.check_field_visibility(mod_id, &other, &field_name, span);
                            let field_idx = match other {
                                Type::Struct(id) | Type::RefStruct(id) => self
                                    .program
                                    .get_struct(id)
                                    .and_then(|s| {
                                        s.fields.iter().position(|f| f.name == field_name)
                                    })
                                    .and_then(|i| u16::try_from(i).ok()),
                                _ => None,
                            };
                            if let Some(field_idx) = field_idx {
                                self.program.field_targets.insert(
                                    (mod_id, expr_id),
                                    FieldTarget::StructField {
                                        struct_ty: other.clone(),
                                        field_idx,
                                    },
                                );
                            }
                            self.program.field_accesses.insert(
                                (mod_id, expr_id),
                                super::FieldAccessKind::StructField {
                                    struct_ty: other,
                                    field: field_name,
                                },
                            );
                            ft
                        } else if let Some(&fid) =
                            self.program.methods.get(&(other.clone(), field_name.clone()))
                        {
                            self.fn_signature_type(fid)
                        } else {
                            self.err(
                                mod_id,
                                "E3012",
                                format!("no field `{field_name}` on type `{other}`"),
                                span,
                            );
                            Type::Unknown
                        }
                    }
                }
            }
            AstNode::Index {
                object,
                index,
            } => {
                let obj_ty = self.check_expr(object, None);
                let _ = self.check_expr(index, None);
                let is_slice = matches!(
                    self.module(mod_id).arena.get(index),
                    AstNode::FullRange
                        | AstNode::Binary {
                            op: BinOp::Range | BinOp::RangeInclusive,
                            ..
                        }
                );
                match (is_slice, obj_ty) {
                    (true, Type::Slice(e) | Type::DynArray(e)) => Type::Slice(e),
                    (true, other) => other,
                    (false, Type::Slice(e) | Type::DynArray(e)) => *e,
                    (false, Type::Map(_, v)) => *v,
                    _ => Type::Unknown,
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
            } => {
                if trailing_block.is_some() {
                    self.err(mod_id, "E3900", "unsupported syntax: trailing blocks", span);
                }
                self.check_call(expr_id, callee, args, span)
            }
            AstNode::TrailingBlock {
                ..
            } => {
                self.err(mod_id, "E3900", "unsupported syntax: trailing blocks", span);
                Type::Error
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
                self.with_scope(|this| {
                    if let Some(cap_sym) = capture {
                        let inner = match cty {
                            Type::Optional(t) | Type::Weak(t) => *t,
                            other => other,
                        };
                        let cname = this.sym(mod_id, cap_sym);
                        let lid = this.define_local(cname, inner, false, false, span);
                        this.program.decl_locals.insert((mod_id, expr_id), lid);
                    }
                    this.check_stmt(then_branch);
                });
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
                for aid in m.arena.slice(arms).to_vec() {
                    if let AstNode::MatchArm {
                        pattern,
                        guard,
                        body,
                    } = *m.arena.get(aid)
                    {
                        self.with_scope(|this| {
                            this.bind_pattern(pattern, &sty);
                            if let Some(g) = guard {
                                let gspan = this.module(mod_id).arena.span(g);
                                this.err(
                                    mod_id,
                                    "E3900",
                                    "unsupported syntax: match arm guards",
                                    gspan,
                                );
                            }
                            this.check_stmt(body);
                        });
                    }
                }
                Type::Unit
            }
            AstNode::Closure {
                ..
            } => {
                self.err(mod_id, "E3900", "unsupported syntax: closures", span);
                Type::Error
            }
            AstNode::Try {
                ..
            } => {
                self.err(mod_id, "E3900", "unsupported syntax: `try` expressions", span);
                Type::Error
            }
            AstNode::Catch {
                ..
            } => {
                self.err(mod_id, "E3900", "unsupported syntax: `catch` expressions", span);
                Type::Error
            }
            _ => Type::Unknown,
        };

        self.depth -= 1;
        self.program.expr_types.insert((mod_id, expr_id), ty.clone());
        ty
    }

    fn check_call(&mut self, call_id: AstId, callee: AstId, args: AstRange, span: Span) -> Type {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let arg_ids: Vec<AstId> = m.arena.slice(args).to_vec();

        if let Some(ty) = self.check_builtin_call(call_id, callee, &arg_ids, span) {
            return ty;
        }

        if let AstNode::FieldAccess {
            object,
            field,
        } = *m.arena.get(callee)
        {
            let receiver = self.check_expr(object, None);
            let name = self.sym(mod_id, field);
            if receiver == Type::Str && name == "slice" {
                self.mark_current_alloc();
                if arg_ids.len() != 2 {
                    self.err(mod_id, "E3002", "wrong argument count for `slice`", span);
                }
                for id in arg_ids {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *self.module(mod_id).arena.get(id)
                    {
                        let aty = self.check_expr(value, Some(&Type::I64));
                        if aty != Type::Unknown && !aty.is_int() {
                            self.err(
                                mod_id,
                                "E3014",
                                format!("`str.slice` expects `i64` bounds, found `{aty}`"),
                                span,
                            );
                        }
                    }
                }
                self.program
                    .resolved_calls
                    .insert((mod_id, call_id), ResolvedCall::Builtin(BuiltinCall::StrSlice));
                return Type::Str;
            }
            let builtin = match (receiver, name.as_str()) {
                (Type::Slice(_) | Type::DynArray(_) | Type::Map(_, _) | Type::Str, "len") => {
                    Some((Type::I64, None, BuiltinCall::Len))
                }
                (Type::DynArray(elem), "push") => {
                    self.mark_current_alloc();
                    Some((Type::Unit, Some(elem), BuiltinCall::ArrayPush))
                }
                (Type::Map(key, value), "get") => {
                    Some((Type::Optional(value), Some(key), BuiltinCall::MapGet))
                }
                _ => None,
            };
            if let Some((ret, arg_ty, bkind)) = builtin {
                if arg_ids.len() != usize::from(arg_ty.is_some()) {
                    self.err(mod_id, "E3002", format!("wrong argument count for `{name}`"), span);
                }
                for id in arg_ids {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *self.module(mod_id).arena.get(id)
                    {
                        let aty = self.check_expr(value, arg_ty.as_deref());
                        if let Some(ref exp) = arg_ty
                            && !types_compatible(exp, &aty)
                        {
                            self.err(
                                mod_id,
                                "E3002",
                                format!("argument type mismatch: expected `{exp}`, found `{aty}`"),
                                self.module(mod_id).arena.span(value),
                            );
                        }
                    }
                }
                self.program.resolved_calls.insert((mod_id, call_id), ResolvedCall::Builtin(bkind));
                return ret;
            }
        }

        let resolved_fn = self.resolve_callee(callee);
        if let Some(fid) = resolved_fn {
            let f = self.program.functions[fid.0].clone();
            let target_mod = self.module(f.module);
            if target_mod.is_builtin
                && target_mod.name == "std.math"
                && matches!(f.name.as_str(), "abs" | "min" | "max" | "clamp")
            {
                self.program.call_targets.insert((mod_id, call_id), fid);
                self.record_call_edge(fid);
                let bkind = match f.name.as_str() {
                    "abs" => BuiltinCall::MathAbs,
                    "min" => BuiltinCall::MathMin,
                    "max" => BuiltinCall::MathMax,
                    "clamp" => BuiltinCall::MathClamp,
                    _ => unreachable!(),
                };
                self.program.resolved_calls.insert((mod_id, call_id), ResolvedCall::Builtin(bkind));
                let expected_argc = match f.name.as_str() {
                    "abs" => 1,
                    "min" | "max" => 2,
                    "clamp" => 3,
                    _ => unreachable!(),
                };
                if arg_ids.len() != expected_argc {
                    self.err(
                        mod_id,
                        "E3002",
                        format!("wrong argument count for `std.math.{}`", f.name),
                        span,
                    );
                    return Type::F64;
                }
                let mut arg_tys = Vec::with_capacity(expected_argc);
                for &aid in &arg_ids {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *self.module(mod_id).arena.get(aid)
                    {
                        arg_tys.push(self.check_expr(value, None));
                    }
                }
                let first = arg_tys.first().cloned().unwrap_or(Type::F64);
                let valid =
                    matches!(first, Type::I64 | Type::F64) && arg_tys.iter().all(|t| t == &first);
                if !valid {
                    self.err(
                        mod_id,
                        "E3014",
                        format!("`std.math.{}` requires matching `i64` or `f64` arguments", f.name),
                        span,
                    );
                    return Type::F64;
                }
                return first;
            }
            if target_mod.is_builtin
                && target_mod.name == "std.io"
                && matches!(f.name.as_str(), "print" | "println")
            {
                self.program.call_targets.insert((mod_id, call_id), fid);
                self.record_call_edge(fid);
                let bkind = if f.name == "print" {
                    BuiltinCall::IoPrint
                } else {
                    BuiltinCall::IoPrintln
                };
                self.program.resolved_calls.insert((mod_id, call_id), ResolvedCall::Builtin(bkind));
                if f.name == "println" && arg_ids.is_empty() {
                    return Type::Unit;
                }
                if arg_ids.len() != 1 {
                    self.err(
                        mod_id,
                        "E3002",
                        format!("wrong argument count for `std.io.{}`", f.name),
                        span,
                    );
                }
                if let Some(&aid) = arg_ids.first()
                    && let AstNode::CallArg {
                        value,
                        ..
                    } = *self.module(mod_id).arena.get(aid)
                {
                    let arg_ty = self.check_expr(value, None);
                    if !matches!(
                        arg_ty,
                        Type::I64
                            | Type::U64
                            | Type::I32
                            | Type::U8
                            | Type::F64
                            | Type::F32
                            | Type::Bool
                            | Type::Str
                    ) {
                        self.err(
                            mod_id,
                            "E3001",
                            format!(
                                "unsupported argument type `{arg_ty}` for `std.io.{}` (expected i64, f64, bool, or str)",
                                f.name
                            ),
                            span,
                        );
                    }
                }
                return Type::Unit;
            }
        }
        let (params, ret_ty) = if let Some(fid) = resolved_fn {
            self.program.call_targets.insert((mod_id, call_id), fid);
            self.record_call_edge(fid);
            let f = self.program.functions[fid.0].clone();
            self.check_fn_visibility(mod_id, f.module, f.is_pub, &f.name, span);
            (Some(f.params), f.ret)
        } else if matches!(self.module(mod_id).arena.get(callee), AstNode::FieldAccess { .. }) {
            (None, Type::Unknown)
        } else {
            let ret = match self.check_expr(callee, None) {
                Type::Fn {
                    ret,
                    ..
                } => *ret,
                other => other,
            };
            (None, ret)
        };

        if let Some(ps) = &params
            && arg_ids.len() != ps.len()
        {
            self.err(
                mod_id,
                "E3002",
                format!("argument count mismatch: expected {}, found {}", ps.len(), arg_ids.len()),
                span,
            );
        }

        let mut seen_params = params.as_ref().map(|ps| vec![false; ps.len()]);
        let mut arg_order = params.as_ref().map(|ps| vec![usize::MAX; ps.len()]);
        for (i, &aid) in arg_ids.iter().enumerate() {
            if let AstNode::CallArg {
                name,
                value,
            } = *self.module(mod_id).arena.get(aid)
            {
                let arg_span = self.module(mod_id).arena.span(aid);
                let expected = if let Some(ps) = &params {
                    let seen = seen_params.as_mut().unwrap();
                    let order = arg_order.as_mut().unwrap();
                    if let Some(nsym) = name {
                        let nstr = self.module(mod_id).interner.resolve(nsym).to_string();
                        if let Some(idx) = ps.iter().position(|p| p.name == nstr) {
                            if seen[idx] {
                                self.err(
                                    mod_id,
                                    "E3002",
                                    format!("duplicate argument for parameter `{nstr}`"),
                                    arg_span,
                                );
                            } else {
                                seen[idx] = true;
                                order[idx] = i;
                            }
                            Some(&ps[idx].ty)
                        } else {
                            self.err(
                                mod_id,
                                "E3002",
                                format!("unknown parameter name `{nstr}`"),
                                arg_span,
                            );
                            None
                        }
                    } else if let Some(p) = ps.get(i) {
                        if seen[i] {
                            self.err(
                                mod_id,
                                "E3002",
                                format!("duplicate argument for parameter `{}`", p.name),
                                arg_span,
                            );
                        } else {
                            seen[i] = true;
                            order[i] = i;
                        }
                        Some(&p.ty)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let aty = self.check_expr(value, expected);
                if let Some(exp) = expected
                    && !types_compatible(exp, &aty)
                {
                    self.err(
                        mod_id,
                        "E3002",
                        format!("argument type mismatch: expected `{exp}`, found `{aty}`"),
                        self.module(mod_id).arena.span(value),
                    );
                }
            }
        }

        if let Some(fid) = resolved_fn
            && let Some(order) = arg_order
            && order.iter().all(|&idx| idx != usize::MAX)
        {
            let f = &self.program.functions[fid.0];
            let target_mod = self.module(f.module);
            let host_name = if f.is_host {
                Some(f.name.clone())
            } else if target_mod.is_builtin
                && matches!(
                    (target_mod.name.as_str(), f.name.as_str()),
                    (
                        "std.math",
                        "sqrt"
                            | "sin"
                            | "cos"
                            | "tan"
                            | "abs"
                            | "floor"
                            | "ceil"
                            | "pow"
                            | "min"
                            | "max",
                    ) | ("std.fs", "read_text" | "write_text" | "exists")
                )
            {
                Some(format!("{}.{}", target_mod.name, f.name))
            } else {
                None
            };
            let resolved = match host_name {
                Some(host_name) => ResolvedCall::HostFn {
                    fn_id: fid,
                    host_name,
                    arg_order: order,
                },
                None => ResolvedCall::UserFn {
                    fn_id: fid,
                    arg_order: order,
                },
            };
            self.program.resolved_calls.insert((mod_id, call_id), resolved);
        }

        ret_ty
    }

    fn check_builtin_call(
        &mut self,
        call_id: AstId,
        callee: AstId,
        arg_ids: &[AstId],
        span: Span,
    ) -> Option<Type> {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let AstNode::Ident(sym) = *m.arena.get(callee) else {
            return None;
        };
        let name = m.interner.resolve(sym);
        let arg_val = |aid| match *m.arena.get(aid) {
            AstNode::CallArg {
                value,
                ..
            } => Some(value),
            _ => None,
        };
        match name {
            "len" if !self.program.module_fns.contains_key(&(mod_id, name.to_string())) => {
                if arg_ids.len() != 1 {
                    self.err(mod_id, "E3002", "wrong argument count for `len`", span);
                }
                for &id in arg_ids {
                    if let Some(value) = arg_val(id) {
                        let ty = self.check_expr(value, None);
                        if !matches!(
                            ty,
                            Type::DynArray(_)
                                | Type::Slice(_)
                                | Type::Map(_, _)
                                | Type::Unknown
                                | Type::Error
                        ) {
                            self.err(
                                mod_id,
                                "E3002",
                                format!("`len` expects an array, slice, or map, found `{ty}`"),
                                span,
                            );
                        }
                    }
                }
                self.program
                    .resolved_calls
                    .insert((mod_id, call_id), ResolvedCall::Builtin(BuiltinCall::Len));
                Some(Type::I64)
            }
            "arena_alloc" => {
                self.err(mod_id, "E3900", "unsupported builtin: `arena_alloc`", span);
                Some(Type::Error)
            }
            "weak" => {
                self.err(mod_id, "E3900", "unsupported builtin: `weak`", span);
                Some(Type::Error)
            }
            "err" => {
                self.err(mod_id, "E3900", "unsupported builtin: `err`", span);
                Some(Type::Error)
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
                self.program.module_fns.get(&(mod_id, self.sym(mod_id, sym))).copied()
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let obj_ty = self.check_expr(object, None);
                let field_name = self.sym(mod_id, field);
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
