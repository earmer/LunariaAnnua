//! Acyclic IR emission primitives, field resolution, casts, and AST inspection helpers.

use std::collections::{HashMap, HashSet};

use lunaria_syntax::{AssignOp, AstId, AstNode, BinOp, Span, line_col_from_offset};

use super::opt_val::OptVal;
use super::types::lower_type;
use super::{LoweredVal, Lowerer};
use crate::checker::{CheckedProgram, FnId};
use crate::ir::{CmpOp, DEF_PARAM, InstOp, IrFunc, IrType, ValId};
use crate::resolver::ModuleGraph;
use crate::types::Type;

fn bind_param_slots(
    func: &mut IrFunc,
    checked: &CheckedProgram,
    ty: &Type,
    out: &mut Vec<ValId>,
) -> Option<()> {
    match ty {
        Type::Slice(_) => {
            let lo = func.new_val(IrType::I64, DEF_PARAM);
            let hi = func.new_val(IrType::I64, DEF_PARAM);
            func.params.push((lo, IrType::I64, false));
            func.params.push((hi, IrType::I64, false));
            out.push(lo);
            out.push(hi);
            Some(())
        }
        Type::Str => {
            let lo = func.new_val(IrType::StrLo, DEF_PARAM);
            let hi = func.new_val(IrType::StrHi, DEF_PARAM);
            func.params.push((lo, IrType::StrLo, false));
            func.params.push((hi, IrType::StrHi, false));
            out.push(lo);
            out.push(hi);
            Some(())
        }
        Type::Optional(inner) => {
            let tag = func.new_val(IrType::I64, DEF_PARAM);
            func.params.push((tag, IrType::I64, false));
            out.push(tag);
            bind_param_slots(func, checked, inner, out)
        }
        Type::Struct(id) => {
            let s = checked.get_struct(*id)?;
            for f in &s.fields {
                bind_param_slots(func, checked, &f.ty, out)?;
            }
            Some(())
        }
        _ => {
            let ir_ty = lower_type(checked, ty)?;
            if ir_ty.slots() > 1 {
                return None;
            }
            let v = func.new_val(ir_ty, DEF_PARAM);
            func.params.push((v, ir_ty, false));
            out.push(v);
            Some(())
        }
    }
}

pub(super) fn bind_param(
    func: &mut IrFunc,
    checked: &CheckedProgram,
    ty: &Type,
) -> Option<LoweredVal> {
    let mut slots = Vec::new();
    bind_param_slots(func, checked, ty, &mut slots)?;
    Some(LoweredVal::multi(slots, ty.clone()))
}

pub(super) fn host_import_name(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    fid: FnId,
) -> Option<String> {
    let f = &checked.functions[fid.0];
    let m = graph.get(f.module);
    if f.caps.iter().any(|c| {
        matches!(c, lunaria_syntax::CapabilityKind::Custom(sym) if m.interner.resolve(*sym) == "host")
    }) {
        return Some(f.name.clone());
    }
    if m.is_builtin
        && matches!(
            (m.name.as_str(), f.name.as_str()),
            (
                "std.math",
                "sqrt" | "sin" | "cos" | "tan" | "abs" | "floor" | "ceil" | "pow" | "min" | "max",
            ) | ("std.fs", "read_text" | "write_text" | "exists")
        )
    {
        return Some(format!("{}.{}", m.name, f.name));
    }
    None
}

pub(super) fn assign_to_bin(op: AssignOp) -> BinOp {
    match op {
        AssignOp::AddAssign => BinOp::Add,
        AssignOp::SubAssign => BinOp::Sub,
        AssignOp::MulAssign => BinOp::Mul,
        AssignOp::DivAssign => BinOp::Div,
        AssignOp::RemAssign => BinOp::Rem,
        AssignOp::Assign => unreachable!(),
    }
}

pub(super) fn to_cmp_op(
    op: BinOp,
    is_float: bool,
    is_unsigned: bool,
    l: ValId,
    r: ValId,
) -> Option<(CmpOp, ValId, ValId)> {
    match op {
        BinOp::Eq => Some((
            if is_float {
                CmpOp::EqF64
            } else {
                CmpOp::Eq
            },
            l,
            r,
        )),
        BinOp::Ne => Some((
            if is_float {
                CmpOp::NeF64
            } else {
                CmpOp::Ne
            },
            l,
            r,
        )),
        BinOp::Lt => Some((
            if is_float {
                CmpOp::LtF64
            } else if is_unsigned {
                CmpOp::LtU64
            } else {
                CmpOp::LtI64
            },
            l,
            r,
        )),
        BinOp::Le => Some((
            if is_float {
                CmpOp::LeF64
            } else if is_unsigned {
                CmpOp::LeU64
            } else {
                CmpOp::LeI64
            },
            l,
            r,
        )),
        BinOp::Gt => {
            if is_float {
                Some((CmpOp::LtF64, r, l))
            } else if is_unsigned {
                Some((CmpOp::LtU64, r, l))
            } else {
                Some((CmpOp::GtI64, l, r))
            }
        }
        BinOp::Ge => {
            if is_float {
                Some((CmpOp::LeF64, r, l))
            } else if is_unsigned {
                Some((CmpOp::LeU64, r, l))
            } else {
                Some((CmpOp::GeI64, l, r))
            }
        }
        _ => None,
    }
}

pub(super) fn flatten_env_vars(env: &HashMap<String, LoweredVal>, vars: &[String]) -> Vec<ValId> {
    let mut out = Vec::new();
    for k in vars {
        out.extend_from_slice(&env[k].slots);
    }
    out
}

impl<'a> Lowerer<'a> {
    pub(super) fn expr_type(&self, id: AstId) -> Type {
        self.checked.expr_type(self.mod_id, id).cloned().unwrap_or(Type::I64)
    }

    pub(super) fn set_span(&mut self, span: Span) {
        self.current_span = span;
        if let Some(fid) = self.file_id {
            let (line, _) =
                line_col_from_offset(self.module.source.as_bytes(), span.start as usize);
            self.func.cur_loc = Some((fid, line));
        }
    }

    pub(super) fn emit_const_i64(&mut self, v: i64) -> ValId {
        self.func.push_inst(self.cur_bb, Some(IrType::I64), InstOp::ConstI64(v)).1.unwrap()
    }

    pub(super) fn emit_load_str(&mut self, text: String) -> Option<[ValId; 2]> {
        let len_val = self.func.new_val(IrType::StrHi, DEF_PARAM);
        let (iid, Some(ptr)) = self.func.push_inst(
            self.cur_bb,
            Some(IrType::StrLo),
            InstOp::LoadStr {
                text,
                len_val,
            },
        ) else {
            return None;
        };
        self.func.val_defs[len_val.0 as usize] = iid;
        Some([ptr, len_val])
    }

    pub(super) fn emit_assign_binop(
        &mut self,
        op: AssignOp,
        lhs: ValId,
        rhs: ValId,
        ty: &Type,
        ir_ty: IrType,
    ) -> ValId {
        self.func
            .push_inst(
                self.cur_bb,
                Some(ir_ty),
                InstOp::BinOp {
                    op: assign_to_bin(op),
                    lhs,
                    rhs,
                    is_float: ty.is_float(),
                    is_unsigned: ty.is_unsigned_int(),
                },
            )
            .1
            .unwrap()
    }

    pub(super) fn emit_mem_load(
        &mut self,
        obj: ValId,
        slot_off: u8,
        is_arena: bool,
        ir_ty: IrType,
    ) -> ValId {
        let op = if is_arena {
            InstOp::LoadArenaField {
                ptr: obj,
                slot_off,
            }
        } else {
            InstOp::LoadField {
                obj,
                slot_off,
            }
        };
        self.func.push_inst(self.cur_bb, Some(ir_ty), op).1.unwrap()
    }

    pub(super) fn emit_mem_store(&mut self, obj: ValId, slot_off: u8, is_arena: bool, val: ValId) {
        let op = if is_arena {
            InstOp::StoreArenaField {
                ptr: obj,
                slot_off,
                val,
            }
        } else {
            InstOp::StoreField {
                obj,
                slot_off,
                val,
            }
        };
        self.func.push_inst(self.cur_bb, None, op);
    }

    pub(super) fn emit_str_retains(&mut self, ty: &Type, vals: &[ValId]) {
        match ty {
            Type::Str if vals.len() >= 2 => {
                self.func.push_inst(self.cur_bb, None, InstOp::StrRetain([vals[0], vals[1]]));
            }
            Type::Optional(inner) if vals.len() > usize::from(OptVal::PAYLOAD_OFFSET) => {
                self.emit_str_retains(inner, &vals[usize::from(OptVal::PAYLOAD_OFFSET)..]);
            }
            Type::Struct(id) => {
                if let Some(s) = self.checked.get_struct(*id) {
                    let fields: Vec<Type> = s.fields.iter().map(|f| f.ty.clone()).collect();
                    let mut off = 0usize;
                    for fty in fields {
                        let w = self.type_slots(&fty).max(1) as usize;
                        if off + w <= vals.len() {
                            self.emit_str_retains(&fty, &vals[off..off + w]);
                        }
                        off += w;
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn is_pure_bool_expr(&self, id: AstId) -> bool {
        match *self.module.arena.get(id) {
            AstNode::IntLit(_) | AstNode::BoolLit(_) | AstNode::Ident(_) => true,
            AstNode::Unary {
                operand,
                ..
            }
            | AstNode::FieldAccess {
                object: operand,
                ..
            } => self.is_pure_bool_expr(operand),
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => {
                !matches!(op, BinOp::Div | BinOp::Rem)
                    && self.is_pure_bool_expr(lhs)
                    && self.is_pure_bool_expr(rhs)
            }
            _ => false,
        }
    }

    /// Collects names of outer variables assigned inside `ast_id`.
    ///
    /// Exhaustively matches every `AstNode` variant (no `_ => {}` wildcard) so newly added
    /// control-flow or statement constructs cannot silently skip loop-carried phi collection.
    pub(super) fn collect_assigned_vars(&self, ast_id: AstId, out: &mut HashSet<String>) {
        match *self.module.arena.get(ast_id) {
            AstNode::Block {
                stmts,
            } => {
                for &s in self.module.arena.slice(stmts) {
                    self.collect_assigned_vars(s, out);
                }
            }
            AstNode::Assign {
                target,
                value,
                ..
            } => {
                let mut cur = target;
                loop {
                    match *self.module.arena.get(cur) {
                        AstNode::Ident(sym) => {
                            out.insert(self.module.interner.resolve(sym).to_string());
                            break;
                        }
                        AstNode::FieldAccess {
                            object,
                            ..
                        } => cur = object,
                        _ => break,
                    }
                }
                self.collect_assigned_vars(value, out);
            }
            AstNode::VarDecl {
                init,
                ..
            }
            | AstNode::ConstDecl {
                init,
                ..
            } => {
                if let Some(id) = init {
                    self.collect_assigned_vars(id, out);
                }
            }
            AstNode::Return {
                value,
            }
            | AstNode::Break {
                value,
            } => {
                if let Some(id) = value {
                    self.collect_assigned_vars(id, out);
                }
            }
            AstNode::ExprStmt {
                expr,
            }
            | AstNode::Try {
                expr,
            }
            | AstNode::Cast {
                expr,
                ..
            }
            | AstNode::FormatPart {
                expr,
                ..
            } => self.collect_assigned_vars(expr, out),
            AstNode::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                self.collect_assigned_vars(cond, out);
                self.collect_assigned_vars(then_branch, out);
                if let Some(eb) = else_branch {
                    self.collect_assigned_vars(eb, out);
                }
            }
            AstNode::Match {
                scrutinee,
                arms,
            } => {
                self.collect_assigned_vars(scrutinee, out);
                for &arm in self.module.arena.slice(arms) {
                    self.collect_assigned_vars(arm, out);
                }
            }
            AstNode::MatchArm {
                guard,
                body,
                ..
            } => {
                if let Some(g) = guard {
                    self.collect_assigned_vars(g, out);
                }
                self.collect_assigned_vars(body, out);
            }
            AstNode::While {
                cond,
                body,
            } => {
                self.collect_assigned_vars(cond, out);
                self.collect_assigned_vars(body, out);
            }
            AstNode::For {
                iter,
                body,
                ..
            } => {
                self.collect_assigned_vars(iter, out);
                self.collect_assigned_vars(body, out);
            }
            AstNode::Catch {
                expr,
                handler,
                ..
            } => {
                self.collect_assigned_vars(expr, out);
                self.collect_assigned_vars(handler, out);
            }
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                self.collect_assigned_vars(expr, out);
                self.collect_assigned_vars(block, out);
            }
            AstNode::Call {
                callee,
                args,
                trailing_block,
            } => {
                self.collect_assigned_vars(callee, out);
                for &a in self.module.arena.slice(args) {
                    self.collect_assigned_vars(a, out);
                }
                if let Some(tb) = trailing_block {
                    self.collect_assigned_vars(tb, out);
                }
            }
            AstNode::CallArg {
                value,
                ..
            }
            | AstNode::StructLitField {
                value,
                ..
            } => self.collect_assigned_vars(value, out),
            AstNode::Unary {
                operand,
                ..
            } => self.collect_assigned_vars(operand, out),
            AstNode::Binary {
                lhs,
                rhs,
                ..
            } => {
                self.collect_assigned_vars(lhs, out);
                self.collect_assigned_vars(rhs, out);
            }
            AstNode::FieldAccess {
                object,
                ..
            } => self.collect_assigned_vars(object, out),
            AstNode::Index {
                object,
                index,
            } => {
                self.collect_assigned_vars(object, out);
                self.collect_assigned_vars(index, out);
            }
            AstNode::StructLit {
                fields,
                ..
            } => {
                for &f in self.module.arena.slice(fields) {
                    self.collect_assigned_vars(f, out);
                }
            }
            AstNode::MapLit {
                entries,
            } => {
                for &e in self.module.arena.slice(entries) {
                    self.collect_assigned_vars(e, out);
                }
            }
            AstNode::MapEntry {
                key,
                value,
            } => {
                self.collect_assigned_vars(key, out);
                self.collect_assigned_vars(value, out);
            }
            AstNode::ArrayLit {
                elems,
            } => {
                for &e in self.module.arena.slice(elems) {
                    self.collect_assigned_vars(e, out);
                }
            }
            AstNode::FormatStr {
                parts,
            } => {
                for &p in self.module.arena.slice(parts) {
                    self.collect_assigned_vars(p, out);
                }
            }
            // Declarations, closures (separate scope), types, literals, and leaves:
            AstNode::Module {
                ..
            }
            | AstNode::Import {
                ..
            }
            | AstNode::Capability {
                ..
            }
            | AstNode::FnDecl {
                ..
            }
            | AstNode::Param {
                ..
            }
            | AstNode::StructDecl {
                ..
            }
            | AstNode::FieldDecl {
                ..
            }
            | AstNode::EnumDecl {
                ..
            }
            | AstNode::EnumVariant {
                ..
            }
            | AstNode::InterfaceDecl {
                ..
            }
            | AstNode::InterfaceMethod {
                ..
            }
            | AstNode::TypeNamed {
                ..
            }
            | AstNode::TypeSlice {
                ..
            }
            | AstNode::TypeDynArray {
                ..
            }
            | AstNode::TypeMap {
                ..
            }
            | AstNode::TypeOptional {
                ..
            }
            | AstNode::TypeResult {
                ..
            }
            | AstNode::TypeWeak {
                ..
            }
            | AstNode::TypeFn {
                ..
            }
            | AstNode::Closure {
                ..
            }
            | AstNode::Continue
            | AstNode::IntLit(_)
            | AstNode::FloatLit(_)
            | AstNode::StrLit(_)
            | AstNode::BoolLit(_)
            | AstNode::NilLit
            | AstNode::Ident(_)
            | AstNode::EnumShorthand {
                ..
            }
            | AstNode::FullRange
            | AstNode::Error => {}
        }
    }

    /// Resolves a chain of `FieldAccess` on a local value struct into `(root_var_name, total_slot_off)`.
    pub(super) fn resolve_local_struct_field(&self, expr_id: AstId) -> Option<(String, u8)> {
        let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(expr_id)
        else {
            return None;
        };
        let fname = self.module.interner.resolve(field);
        let obj_ty = self.expr_type(object);
        if !matches!(obj_ty, Type::Struct(_)) {
            return None;
        }
        let (off, _) = self.field_offset(&obj_ty, fname)?;
        match *self.module.arena.get(object) {
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym).to_string();
                self.env.contains_key(&name).then_some((name, off))
            }
            AstNode::FieldAccess {
                ..
            } => {
                let (root, base_off) = self.resolve_local_struct_field(object)?;
                Some((root, base_off + off))
            }
            _ => None,
        }
    }

    /// Resolves a chain of `FieldAccess` on a `RefStruct` or `ArenaStruct` into `(base_obj_ast, total_slot_off, is_arena)`.
    pub(super) fn resolve_mem_field(&self, expr_id: AstId) -> Option<(AstId, u8, bool)> {
        let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(expr_id)
        else {
            return None;
        };
        let fname = self.module.interner.resolve(field);
        let obj_ty = self.expr_type(object);
        let (off, _) = self.field_offset(&obj_ty, fname)?;
        if matches!(obj_ty, Type::RefStruct(_) | Type::ArenaStruct(_)) {
            return Some((object, off, matches!(obj_ty, Type::ArenaStruct(_))));
        }
        if let Some((base, base_off, is_arena)) = self.resolve_mem_field(object) {
            return Some((base, base_off + off, is_arena));
        }
        None
    }

    pub(super) fn lower_scalar_cast(
        &mut self,
        val: ValId,
        src: &Type,
        dst: &Type,
    ) -> Result<Option<ValId>, String> {
        let Some(dst_ir) = lower_type(self.checked, dst) else {
            return Ok(None);
        };
        // CastKind codes matching `OP_CAST` in `csrc/vm_ops.inc`:
        // 0=I64->F64, 1=U64->F64, 2=F64->I64, 3=F64->U64,
        // 4=TruncI32, 5=TruncU8, 6=F64->F32, 7=Int->Bool, 8=F64->Bool
        let emit = |this: &mut Self, v: ValId, ty: IrType, kind: u8| -> ValId {
            this.func
                .push_inst(
                    this.cur_bb,
                    Some(ty),
                    InstOp::Cast {
                        val: v,
                        kind,
                    },
                )
                .1
                .unwrap()
        };
        let is_signed_int = |t: &Type| matches!(t, Type::I64 | Type::I32);
        let is_unsigned_int = |t: &Type| matches!(t, Type::U64 | Type::U8 | Type::Bool);
        let is_any_int = |t: &Type| is_signed_int(t) || is_unsigned_int(t);
        let is_float = |t: &Type| matches!(t, Type::F64 | Type::F32);

        let res = match (src, dst) {
            (s, d) if s == d => val,
            (s, Type::F64) if is_signed_int(s) => emit(self, val, IrType::F64, 0),
            (s, Type::F64) if is_unsigned_int(s) => emit(self, val, IrType::F64, 1),
            (s, Type::F32) if is_signed_int(s) => {
                let f = emit(self, val, IrType::F64, 0);
                emit(self, f, IrType::F64, 6)
            }
            (s, Type::F32) if is_unsigned_int(s) => {
                let f = emit(self, val, IrType::F64, 1);
                emit(self, f, IrType::F64, 6)
            }
            (Type::F64, Type::F32) => emit(self, val, IrType::F64, 6),
            (Type::F32, Type::F64) => val,
            (s, Type::I64) if is_float(s) => emit(self, val, IrType::I64, 2),
            (s, Type::U64) if is_float(s) => emit(self, val, IrType::U64, 3),
            (s, Type::I32) if is_float(s) => {
                let i = emit(self, val, IrType::I64, 2);
                emit(self, i, IrType::I64, 4)
            }
            (s, Type::U8) if is_float(s) => {
                let u = emit(self, val, IrType::U64, 3);
                emit(self, u, IrType::U64, 5)
            }
            (s, Type::I32) if is_any_int(s) => emit(self, val, IrType::I64, 4),
            (s, Type::U8) if is_any_int(s) => emit(self, val, IrType::U64, 5),
            (s, Type::I64 | Type::U64) if is_any_int(s) => {
                self.func.push_inst(self.cur_bb, Some(dst_ir), InstOp::Copy(val)).1.unwrap()
            }
            (s, Type::Bool) if is_any_int(s) => emit(self, val, IrType::Bool, 7),
            (s, Type::Bool) if is_float(s) => emit(self, val, IrType::Bool, 8),
            _ => return Ok(None),
        };
        Ok(Some(res))
    }
}
