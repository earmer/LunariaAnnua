//! Expression and call-site bytecode emission.

use std::ops::Range;

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp, UnaryOp};
use lunaria_vm::Opcode;

use super::{FnCodegen, Place};
use crate::types::Type;

impl<'a, 'b> FnCodegen<'a, 'b> {
    pub(super) fn emit_expr_into(&mut self, expr_id: AstId, dst: u8) -> Result<(), String> {
        match *self.module.arena.get(expr_id) {
            AstNode::IntLit(v) => {
                if let Ok(imm) = i16::try_from(v) {
                    self.imm(dst, imm);
                } else {
                    let cidx = self.cg.intern_const(v as u64)?;
                    self.ad(Opcode::LoadConst, dst, cidx);
                }
            }
            AstNode::FloatLit(v) => {
                let cidx = self.cg.intern_const(v.to_bits())?;
                self.ad(Opcode::LoadConst, dst, cidx);
            }
            AstNode::BoolLit(b) => {
                self.imm(dst, i16::from(b));
            }
            AstNode::NilLit | AstNode::StrLit(_) => {
                self.imm(dst, 0);
            }
            AstNode::EnumShorthand {
                name,
            } => {
                let ty = self.expr_type(expr_id);
                let tag =
                    self.resolve_enum_tag(&ty, self.module.interner.resolve(name)).unwrap_or(0);
                self.imm(dst, tag as i16);
            }
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                if let Some(src) = self.regs.lookup_local(name) {
                    let ty = self.local_types.get(name).cloned().unwrap_or(Type::I64);
                    let w = self.cg.slot_width(&ty).max(1);
                    self.emit_mov_range(dst, src, w);
                } else {
                    self.imm(dst, 0);
                }
            }
            AstNode::Unary {
                op,
                operand,
            } => self.with_temps(|this| -> Result<(), String> {
                let op_reg = this.regs.alloc_temp()?;
                this.emit_expr_into(operand, op_reg)?;
                let zero = this.regs.alloc_temp()?;
                match op {
                    UnaryOp::Neg if this.expr_type(operand).is_float() => {
                        let cidx = this.cg.intern_const(0.0_f64.to_bits())?;
                        this.ad(Opcode::LoadConst, zero, cidx);
                        this.abc(Opcode::SubF64, dst, zero, op_reg);
                    }
                    UnaryOp::Neg => {
                        this.imm(zero, 0);
                        this.abc(Opcode::SubI64, dst, zero, op_reg);
                    }
                    UnaryOp::BitNot => {
                        if !this.expr_type(operand).is_int() {
                            return Err("bitwise not requires an integer operand".into());
                        }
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
            _ => {
                self.imm(dst, 0);
            }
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
            if let AstNode::StructLitField {
                name,
                value,
            } = *self.module.arena.get(fid)
                && let Some((off, ty)) =
                    self.cg.field_slot_offset(sty, self.module.interner.resolve(name))
            {
                field_values.push((off, ty, value));
            }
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
        for (off, _, value) in field_values {
            self.emit_expr_into(value, dst + off)?;
        }
        Ok(())
    }

    fn emit_binary(&mut self, op: BinOp, lhs: AstId, rhs: AstId, dst: u8) -> Result<(), String> {
        self.with_temps(|this| {
            // A trailing block on the right can mutate a local read on the left.
            let scalar = this.cg.slot_width(&this.expr_type(lhs)) == 1
                && this.cg.slot_width(&this.expr_type(rhs)) == 1;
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
            let lreg = left.map_or_else(|| this.regs.alloc_temp(), Ok)?;
            let rreg = right.map_or_else(|| this.regs.alloc_temp(), Ok)?;
            if left.is_none() {
                this.emit_expr_into(lhs, lreg)?;
            }
            if right.is_none() {
                this.emit_expr_into(rhs, rreg)?;
            }
            let is_float = this.expr_type(lhs).is_float() || this.expr_type(rhs).is_float();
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
                    this.abc(super::bin_arith_opc(op, is_float)?, dst, lreg, rreg);
                }
                BinOp::Eq | BinOp::And => {
                    let opc = if op == BinOp::Eq {
                        Opcode::CmpEq
                    } else {
                        Opcode::MulI64
                    };
                    this.abc(opc, dst, lreg, rreg);
                }
                BinOp::Ne => {
                    let z = this.regs.alloc_temp()?;
                    this.abc(Opcode::CmpEq, dst, lreg, rreg);
                    this.imm(z, 0);
                    this.abc(Opcode::CmpEq, dst, dst, z);
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    let (opc, swap) = match op {
                        BinOp::Lt => (Opcode::CmpLtI64, false),
                        BinOp::Le => (Opcode::CmpLeI64, false),
                        BinOp::Gt => (Opcode::CmpLtI64, true),
                        _ => (Opcode::CmpLeI64, true),
                    };
                    let (a, b) = if swap {
                        (rreg, lreg)
                    } else {
                        (lreg, rreg)
                    };
                    this.abc(opc, dst, a, b);
                }
                BinOp::Or => {
                    let z = this.regs.alloc_temp()?;
                    this.abc(Opcode::AddI64, dst, lreg, rreg);
                    this.imm(z, 0);
                    this.abc(Opcode::CmpLtI64, dst, z, dst);
                }
                _ => return Err(format!("unsupported binary operator {op:?}")),
            }
            Ok(())
        })
    }

    pub(super) fn scalar_local(&self, id: AstId) -> Option<u8> {
        self.resolve_lvalue_reg(id).filter(|_| self.cg.slot_width(&self.expr_type(id)) == 1)
    }

    fn is_pure_operand(&self, id: AstId, overwritten: Option<&Range<u8>>) -> bool {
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
                (op != BinOp::Div || overwritten.is_none())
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
                        Some(aval) => this.emit_expr_into(aval, areg)?,
                        None => this.emit_zero_range(areg, pw),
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
        } else {
            self.imm(dst, 0);
        }

        if let Some(tb) = trailing_block {
            self.emit_trailing_block(dst, tb)?;
        }
        Ok(())
    }
}
