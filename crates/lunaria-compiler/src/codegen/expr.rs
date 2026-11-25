//! Expression and call-site bytecode emission.

use std::ops::Range;

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp, UnaryOp};
use lunaria_vm::Opcode;

use super::{FnCodegen, Place};
use crate::types::Type;

impl<'a, 'b> FnCodegen<'a, 'b> {
    pub(super) fn emit_typed(&mut self, id: AstId, dst: u8, expected: &Type) -> Result<(), String> {
        let actual = self.expr_type(id);
        if actual == *expected
            || (actual.is_int() && expected.is_int())
            || (actual.is_float() && expected.is_float())
        {
            return self.emit_expr_into(id, dst);
        }
        if let Type::Optional(inner) = expected {
            self.emit_typed(id, dst + 1, inner)?;
            self.imm(dst, 1);
            return Ok(());
        }
        Err(format!("expected `{expected}`, found `{actual}` in bytecode expression"))
    }

    pub(super) fn emit_expr_into(&mut self, expr_id: AstId, dst: u8) -> Result<(), String> {
        match *self.module.arena.get(expr_id) {
            AstNode::IntLit(v) => {
                self.emit_int(dst, v)?;
            }
            AstNode::FloatLit(v) => {
                let cidx = self.cg.intern_const(v.to_bits())?;
                self.ad(Opcode::LoadConst, dst, cidx);
            }
            AstNode::BoolLit(b) => {
                self.imm(dst, i16::from(b));
            }
            AstNode::NilLit => {
                let ty = self.expr_type(expr_id);
                if !matches!(
                    ty,
                    Type::Optional(_)
                        | Type::Rid
                        | Type::Weak(_)
                        | Type::Unknown
                        | Type::RefStruct(_)
                        | Type::ArenaStruct(_)
                        | Type::DynArray(_)
                        | Type::Slice(_)
                ) {
                    return Err(format!("nil cannot initialize `{ty}`"));
                }
                self.emit_zero_range(dst, self.cg.slot_width(&ty).max(1));
            }
            AstNode::StrLit(sym) => {
                let text = self.module.interner.resolve(sym);
                let constant = self.cg.intern_string(text)?;
                self.ad(Opcode::LoadStr, dst, constant);
            }
            AstNode::EnumShorthand {
                name,
            } => {
                let ty = self.expr_type(expr_id);
                let tag = self
                    .resolve_enum_tag(&ty, self.module.interner.resolve(name))
                    .ok_or("unresolved enum variant")?;
                self.emit_int(dst, i64::from(tag))?;
            }
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                if let Some(src) = self.regs.lookup_local(name) {
                    let ty = self.expr_type(expr_id);
                    let w = self.cg.slot_width(&ty).max(1);
                    self.emit_mov_range(dst, src, w);
                } else {
                    return Err(format!("unresolved value `{name}`"));
                }
            }
            AstNode::Unary {
                op,
                operand,
            } => self.with_temps(|this| -> Result<(), String> {
                let ty = this.expr_type(operand);
                let valid = match op {
                    UnaryOp::Neg => ty.is_numeric(),
                    UnaryOp::BitNot => ty.is_int(),
                    UnaryOp::Not => ty == Type::Bool,
                };
                if !valid {
                    return Err(format!("unsupported unary operator {op:?} for `{ty}`"));
                }
                let op_reg = this.regs.alloc_temp()?;
                this.emit_expr_into(operand, op_reg)?;
                let zero = this.regs.alloc_temp()?;
                match op {
                    UnaryOp::Neg if ty.is_float() => {
                        this.emit_int(zero, i64::MIN)?;
                        this.abc(Opcode::BitXor, dst, zero, op_reg);
                    }
                    UnaryOp::Neg => {
                        this.imm(zero, 0);
                        this.abc(Opcode::SubI64, dst, zero, op_reg);
                    }
                    UnaryOp::BitNot => {
                        this.imm(zero, -1);
                        this.abc(Opcode::BitXor, dst, op_reg, zero);
                    }
                    UnaryOp::Not => {
                        this.imm(zero, 0);
                        this.abc(Opcode::CmpEq, dst, op_reg, zero);
                    }
                }
                Ok(())
            })?,
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => self.emit_binary(op, lhs, rhs, dst)?,
            AstNode::StructLit {
                fields,
                ..
            } => {
                let sty = self.expr_type(expr_id);
                if matches!(sty, Type::RefStruct(_) | Type::ArenaStruct(_)) {
                    self.emit_allocated_struct(&sty, Some(fields), expr_id, dst)?;
                } else {
                    self.emit_struct_fields(&sty, fields, dst)?;
                }
            }
            AstNode::MapLit {
                entries,
            } => self.emit_map_literal(expr_id, entries, dst)?,
            AstNode::ArrayLit {
                elems,
            } => self.emit_array_literal(expr_id, elems, dst)?,
            AstNode::Index {
                object,
                index,
            } => self.emit_index(expr_id, object, index, dst)?,
            AstNode::FieldAccess {
                object,
                field,
            } if self.module.interner.resolve(field) == "len"
                && matches!(self.expr_type(object), Type::DynArray(_) | Type::Slice(_)) =>
            {
                self.emit_array_len(object, dst)?;
            }
            AstNode::FieldAccess {
                ..
            } => self.with_temps(|this| {
                let src = this.emit_place(expr_id, false)?;
                let width = this.cg.slot_width(&this.expr_type(expr_id)).max(1);
                this.load_place(dst, src, width);
                Ok::<_, String>(())
            })?,
            AstNode::Call {
                callee,
                args,
                trailing_block,
            } => self.emit_call(expr_id, callee, args, trailing_block, dst)?,
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                self.emit_expr_into(expr, dst)?;
                self.emit_trailing_block(dst, block)?;
            }
            ref node => return Err(format!("unsupported expression {node:?}")),
        }
        Ok(())
    }

    pub(super) fn emit_int(&mut self, dst: u8, value: i64) -> Result<(), String> {
        if let Ok(imm) = i16::try_from(value) {
            self.imm(dst, imm);
        } else {
            let constant = self.cg.intern_const(value as u64)?;
            self.ad(Opcode::LoadConst, dst, constant);
        }
        Ok(())
    }

    fn emit_allocated_struct(
        &mut self,
        ty: &Type,
        fields: Option<AstRange>,
        value: AstId,
        dst: u8,
    ) -> Result<(), String> {
        self.with_temps(|this| {
            let width = match ty {
                Type::RefStruct(_) | Type::ArenaStruct(_) => this.cg.struct_payload_width(ty)?,
                _ => this.cg.slot_width(ty).max(1),
            };
            let src = this.regs.alloc_range(width)?;
            if let Some(fields) = fields {
                this.emit_struct_fields(ty, fields, src)?;
            } else {
                this.emit_expr_into(value, dst)?;
                if matches!(ty, Type::ArenaStruct(_)) {
                    this.load_place(
                        src,
                        Place::Memory {
                            object: dst,
                            offset: 0,
                            arena: true,
                        },
                        width,
                    );
                } else {
                    this.emit_mov_range(src, dst, width);
                }
            }
            let size = this.regs.alloc_temp()?;
            this.imm(size, i16::from(width) * 8);
            let is_ref = matches!(ty, Type::RefStruct(_));
            let object = if is_ref || matches!(ty, Type::ArenaStruct(_)) {
                dst
            } else {
                this.regs.alloc_temp()?
            };
            let op = if is_ref {
                Opcode::ArcAlloc
            } else {
                Opcode::ArenaAlloc
            };
            this.abc(op, object, size, 3);
            this.store_place(
                Place::Memory {
                    object,
                    offset: 0,
                    arena: !is_ref,
                },
                src,
                width,
            );
            if object != dst {
                this.emit_mov_range(dst, src, width);
            }
            Ok(())
        })
    }

    pub(super) fn emit_struct_fields(
        &mut self,
        sty: &Type,
        fields: AstRange,
        dst: u8,
    ) -> Result<(), String> {
        let width = self.cg.struct_payload_width(sty)?;
        let mut field_values = Vec::new();
        for &fid in self.module.arena.slice(fields) {
            let AstNode::StructLitField {
                name,
                value,
            } = *self.module.arena.get(fid)
            else {
                return Err("invalid struct initializer".into());
            };
            let name = self.module.interner.resolve(name);
            let (off, ty) = self
                .cg
                .field_slot_offset(sty, name)
                .ok_or_else(|| format!("unknown field `{name}` in `{sty}`"))?;
            field_values.push((off, ty, value));
        }
        let mut filled = [false; 256];
        let destination = dst..dst.saturating_add(width);
        // Field expressions can observe the initial zeroes when rebuilding a local.
        if field_values.iter().all(|&(_, _, value)| self.is_pure_operand(value, Some(&destination)))
        {
            for &(off, ref ty, value) in &field_values {
                if self.cg.slot_width(ty) == 1 && self.cg.slot_width(&self.expr_type(value)) == 1 {
                    filled[usize::from(off)] = true;
                }
            }
        }
        for off in 0..width {
            if !filled[usize::from(off)] {
                self.imm(dst + off, 0);
            }
        }
        for (off, ty, value) in field_values {
            self.emit_typed(value, dst + off, &ty)?;
        }
        Ok(())
    }

    fn emit_binary(&mut self, op: BinOp, lhs: AstId, rhs: AstId, dst: u8) -> Result<(), String> {
        let lhs_ty = self.expr_type(lhs);
        let rhs_ty = self.expr_type(rhs);
        if matches!(op, BinOp::And | BinOp::Or) {
            return self.with_temps(|this| {
                let result = this.regs.alloc_temp()?;
                this.emit_typed(lhs, result, &Type::Bool)?;
                let branch = if op == BinOp::And {
                    Opcode::JmpIfNot
                } else {
                    Opcode::JmpIf
                };
                let jump = this.emit(lunaria_vm::Instruction::ad_signed(branch, result, 0));
                this.emit_typed(rhs, result, &Type::Bool)?;
                let distance = i16::try_from(this.current_pc() - jump)
                    .map_err(|_| "logical expression exceeds branch range")?;
                this.cg.code[jump] = lunaria_vm::Instruction::ad_signed(branch, result, distance);
                this.emit_mov_range(dst, result, 1);
                Ok(())
            });
        }
        let is_float = lhs_ty.is_float() && rhs_ty.is_float();
        let is_int = lhs_ty.is_int() && rhs_ty.is_int();
        let eq_op = match (&lhs_ty, &rhs_ty) {
            (Type::Str, Type::Str) => Some(Opcode::CmpEqStr),
            (Type::Bool, Type::Bool) => Some(Opcode::CmpEq),
            (Type::Enum(a), Type::Enum(b)) if a == b => Some(Opcode::CmpEq),
            (Type::RefStruct(a), Type::RefStruct(b)) if a == b => Some(Opcode::CmpEq),
            _ if is_float => Some(Opcode::CmpEqF64),
            _ if is_int => Some(Opcode::CmpEq),
            _ => None,
        };
        let supported = match op {
            BinOp::Eq | BinOp::Ne => eq_op.is_some(),
            BinOp::Add
            | BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Ge => is_float || is_int,
            BinOp::Rem | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
                is_int
            }
            _ => false,
        };
        if !supported {
            return Err(format!(
                "unsupported binary operator {op:?} for `{lhs_ty}` and `{rhs_ty}`"
            ));
        }
        self.with_temps(|this| {
            // A trailing block on the right can mutate a local read on the left.
            let lwidth = this.cg.slot_width(&lhs_ty);
            let rwidth = this.cg.slot_width(&rhs_ty);
            let scalar = lwidth == 1 && rwidth == 1;
            let left = scalar
                .then(|| this.resolve_lvalue_reg(lhs))
                .flatten()
                .filter(|_| this.is_pure_operand(rhs, None));
            let right = scalar.then(|| this.resolve_lvalue_reg(rhs)).flatten();
            if scalar
                && !this.expr_type(lhs).is_float()
                && let AstNode::IntLit(imm) = *this.module.arena.get(rhs)
                && let Some(imm) = match op {
                    BinOp::Add => Some(imm),
                    BinOp::Sub => imm.checked_neg(),
                    _ => None,
                }
                .and_then(|v| i8::try_from(v).ok())
            {
                let src = left.map_or_else(|| this.regs.alloc_temp(), Ok)?;
                if left.is_none() {
                    this.emit_expr_into(lhs, src)?;
                }
                this.abc(Opcode::AddI64Imm, dst, src, imm as u8);
                return Ok(());
            }
            let lreg = left.map_or_else(|| this.regs.alloc_range(lwidth), Ok)?;
            let rreg = right.map_or_else(|| this.regs.alloc_range(rwidth), Ok)?;
            if left.is_none() {
                this.emit_expr_into(lhs, lreg)?;
            }
            if right.is_none() {
                this.emit_expr_into(rhs, rreg)?;
            }
            match op {
                BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::Rem
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
                | BinOp::Shl
                | BinOp::Shr => {
                    this.abc(super::bin_arith_opc(op, &lhs_ty)?, dst, lreg, rreg);
                }
                BinOp::Eq => {
                    this.abc(eq_op.expect("validated equality operator"), dst, lreg, rreg);
                }
                BinOp::Ne => {
                    let z = this.regs.alloc_temp()?;
                    this.abc(eq_op.expect("validated equality operator"), dst, lreg, rreg);
                    this.imm(z, 0);
                    this.abc(Opcode::CmpEq, dst, dst, z);
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    let (lt, le) = if is_float {
                        (Opcode::CmpLtF64, Opcode::CmpLeF64)
                    } else if lhs_ty == Type::U64 {
                        (Opcode::CmpLtU64, Opcode::CmpLeU64)
                    } else {
                        (Opcode::CmpLtI64, Opcode::CmpLeI64)
                    };
                    let (opc, swap) = match op {
                        BinOp::Lt => (lt, false),
                        BinOp::Le => (le, false),
                        BinOp::Gt => (lt, true),
                        _ => (le, true),
                    };
                    let (a, b) = if swap {
                        (rreg, lreg)
                    } else {
                        (lreg, rreg)
                    };
                    this.abc(opc, dst, a, b);
                }
                _ => return Err(format!("unsupported binary operator {op:?}")),
            }
            Ok(())
        })
    }

    pub(super) fn scalar_local(&self, id: AstId) -> Option<u8> {
        self.resolve_lvalue_reg(id).filter(|_| self.cg.slot_width(&self.expr_type(id)) == 1)
    }

    pub(super) fn is_pure_operand(&self, id: AstId, overwritten: Option<&Range<u8>>) -> bool {
        if let Some(range) = overwritten
            && let Some(src) = self.resolve_lvalue_reg(id)
        {
            let width = self.cg.slot_width(&self.expr_type(id)).max(1);
            return src >= range.end || src.saturating_add(width) <= range.start;
        }
        match *self.module.arena.get(id) {
            AstNode::Ident(_) | AstNode::IntLit(_) | AstNode::FloatLit(_) | AstNode::BoolLit(_) => {
                true
            }
            AstNode::Unary {
                operand,
                ..
            }
            | AstNode::FieldAccess {
                object: operand,
                ..
            } => self.is_pure_operand(operand, overwritten),
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => {
                (!matches!(op, BinOp::Div | BinOp::Rem) || overwritten.is_none())
                    && self.is_pure_operand(lhs, overwritten)
                    && self.is_pure_operand(rhs, overwritten)
            }
            _ => false,
        }
    }

    fn emit_call(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: AstRange,
        trailing_block: Option<AstId>,
        dst: u8,
    ) -> Result<(), String> {
        if let Some(&target_fn) = self.cg.checked.call_targets.get(&(self.mod_id, call_id)) {
            let f = self.cg.checked.functions[target_fn.0].clone();
            let vm_fn_idx = self.cg.fn_vm_index[&target_fn] as u8;
            self.with_temps(|this| -> Result<(), String> {
                let arg_base = this.regs.reg_top();
                if let Some(ref rty) = f.receiver_type
                    && let AstNode::FieldAccess {
                        object,
                        ..
                    } = *this.module.arena.get(callee)
                {
                    let rw = this.cg.slot_width(rty).max(1);
                    let rreg = this.regs.alloc_range(rw)?;
                    this.emit_expr_into(object, rreg)?;
                }

                let mut ordered = vec![None; f.params.len()];
                for (i, &aid) in this.module.arena.slice(args).iter().enumerate() {
                    if let AstNode::CallArg {
                        name,
                        value,
                    } = *this.module.arena.get(aid)
                    {
                        let pos = name
                            .and_then(|nsym| {
                                let nstr = this.module.interner.resolve(nsym);
                                f.params.iter().position(|p| p.name == nstr)
                            })
                            .or(Some(i));
                        if let Some(idx) = pos.filter(|&idx| idx < ordered.len()) {
                            ordered[idx] = Some(value);
                        }
                    }
                }

                for (param, arg_opt) in f.params.iter().zip(ordered) {
                    let pw = this.cg.slot_width(&param.ty).max(1);
                    let areg = this.regs.alloc_range(pw)?;
                    match arg_opt {
                        Some(aval) => this.emit_typed(aval, areg, &param.ty)?,
                        None => return Err(format!("missing argument `{}`", param.name)),
                    }
                }

                this.abc(Opcode::Call, arg_base, vm_fn_idx, dst);
                for i in 1..this.cg.slot_width(&f.ret) {
                    this.abc(Opcode::CtxPop, dst + i, 0, 0);
                }
                Ok(())
            })?;
        } else if matches!(*self.module.arena.get(callee),
            AstNode::Ident(name) if self.module.interner.resolve(name) == "arena_alloc")
        {
            let [arg] = self.module.arena.slice(args) else {
                return Err("arena_alloc requires one argument".into());
            };
            let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(*arg)
            else {
                return Err("invalid arena_alloc argument".into());
            };
            let ty = self.expr_type(value);
            let fields = match *self.module.arena.get(value) {
                AstNode::StructLit {
                    fields,
                    ..
                } => Some(fields),
                _ => None,
            };
            self.emit_allocated_struct(&ty, fields, value, dst)?;
        } else if !self.emit_collection_call(callee, args, dst)?
            && !self.emit_map_call(callee, args, dst)?
        {
            let target = match self.module.arena.get(callee) {
                AstNode::Ident(name)
                | AstNode::FieldAccess {
                    field: name,
                    ..
                } => self.module.interner.resolve(*name),
                _ => "<expression>",
            };
            return Err(format!("unsupported call to `{target}`"));
        }

        if let Some(tb) = trailing_block {
            self.emit_trailing_block(dst, tb)?;
        }
        Ok(())
    }
}
