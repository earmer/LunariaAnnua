//! Expression and call-site bytecode emission.

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp, UnaryOp};
use lunaria_vm::{Instruction, Opcode};

use super::FnCodegen;
use crate::types::Type;

impl<'a, 'b> FnCodegen<'a, 'b> {
    pub(super) fn emit_expr_into(&mut self, expr_id: AstId, dst: u8) -> Result<(), String> {
        match *self.module.arena.get(expr_id) {
            AstNode::IntLit(v) => {
                if let Ok(imm) = i16::try_from(v) {
                    self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, imm));
                } else {
                    let cidx = self.cg.intern_const(v as u64)?;
                    self.emit(Instruction::ad(Opcode::LoadConst, dst, cidx));
                }
            }
            AstNode::FloatLit(v) => {
                let cidx = self.cg.intern_const(v.to_bits())?;
                self.emit(Instruction::ad(Opcode::LoadConst, dst, cidx));
            }
            AstNode::BoolLit(b) => {
                self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, i16::from(b)));
            }
            AstNode::NilLit | AstNode::StrLit(_) => {
                self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, 0));
            }
            AstNode::EnumShorthand {
                name,
            } => {
                let ty = self.expr_type(expr_id);
                let vname = self.module.interner.resolve(name);
                let tag = self.resolve_enum_tag(&ty, vname).unwrap_or(0);
                self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, tag as i16));
            }
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                if let Some(src) = self.regs.lookup_local(name) {
                    let ty = self.local_types.get(name).cloned().unwrap_or(Type::I64);
                    let w = self.cg.slot_width(&ty).max(1);
                    self.emit_mov_range(dst, src, w);
                } else {
                    self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, 0));
                }
            }
            AstNode::Unary {
                op,
                operand,
            } => {
                let mark = self.regs.reg_top();
                let op_reg = self.regs.alloc_temp()?;
                self.emit_expr_into(operand, op_reg)?;
                let zero = self.regs.alloc_temp()?;
                let is_float = self.expr_type(operand).is_float();
                match op {
                    UnaryOp::Neg => {
                        if is_float {
                            let cidx = self.cg.intern_const(0.0_f64.to_bits())?;
                            self.emit(Instruction::ad(Opcode::LoadConst, zero, cidx));
                            self.emit(Instruction::abc(Opcode::SubF64, dst, zero, op_reg));
                        } else {
                            self.emit(Instruction::ad_signed(Opcode::LoadImm, zero, 0));
                            self.emit(Instruction::abc(Opcode::SubI64, dst, zero, op_reg));
                        }
                    }
                    UnaryOp::Not | UnaryOp::BitNot => {
                        self.emit(Instruction::ad_signed(Opcode::LoadImm, zero, 0));
                        self.emit(Instruction::abc(Opcode::CmpEq, dst, op_reg, zero));
                    }
                }
                self.regs.free_temps_to(mark);
            }
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => {
                self.emit_binary(op, lhs, rhs, dst)?;
            }
            AstNode::StructLit {
                fields,
                ..
            } => {
                let sty = self.expr_type(expr_id);
                let width = self.cg.slot_width(&sty).max(1);
                self.emit_zero_range(dst, width);
                for &fid in self.module.arena.slice(fields) {
                    if let AstNode::StructLitField {
                        name,
                        value,
                    } = *self.module.arena.get(fid)
                    {
                        let fname = self.module.interner.resolve(name);
                        if let Some((off, _)) = self.cg.field_slot_offset(&sty, fname) {
                            self.emit_expr_into(value, dst + off)?;
                        }
                    }
                }
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let obj_ty = self.expr_type(object);
                let fname = self.module.interner.resolve(field);
                if let Some((off, fty)) = self.cg.field_slot_offset(&obj_ty, fname) {
                    let fw = self.cg.slot_width(&fty).max(1);
                    if let Some(base_reg) = self.resolve_lvalue_reg(object) {
                        self.emit_mov_range(dst, base_reg + off, fw);
                    } else {
                        let mark = self.regs.reg_top();
                        let ow = self.cg.slot_width(&obj_ty).max(1);
                        let tmp = self.regs.alloc_range(ow)?;
                        self.emit_expr_into(object, tmp)?;
                        self.emit_mov_range(dst, tmp + off, fw);
                        self.regs.free_temps_to(mark);
                    }
                } else {
                    self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, 0));
                }
            }
            AstNode::Call {
                callee,
                args,
                trailing_block,
            } => {
                self.emit_call(expr_id, callee, args, trailing_block, dst)?;
            }
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                self.emit_expr_into(expr, dst)?;
                self.emit_trailing_block(dst, block)?;
            }
            _ => {
                self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, 0));
            }
        }
        Ok(())
    }

    fn emit_binary(&mut self, op: BinOp, lhs: AstId, rhs: AstId, dst: u8) -> Result<(), String> {
        let mark = self.regs.reg_top();
        let lreg = self.regs.alloc_temp()?;
        let rreg = self.regs.alloc_temp()?;
        self.emit_expr_into(lhs, lreg)?;
        self.emit_expr_into(rhs, rreg)?;
        let is_float = self.expr_type(lhs).is_float() || self.expr_type(rhs).is_float();
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                let opc = match (op, is_float) {
                    (BinOp::Add, true) => Opcode::AddF64,
                    (BinOp::Add, false) => Opcode::AddI64,
                    (BinOp::Sub, true) => Opcode::SubF64,
                    (BinOp::Sub, false) => Opcode::SubI64,
                    (BinOp::Mul, true) => Opcode::MulF64,
                    (BinOp::Mul, false) => Opcode::MulI64,
                    (BinOp::Div, true) => Opcode::DivF64,
                    _ => Opcode::DivI64,
                };
                self.emit(Instruction::abc(opc, dst, lreg, rreg));
            }
            BinOp::Eq => {
                self.emit(Instruction::abc(Opcode::CmpEq, dst, lreg, rreg));
            }
            BinOp::Ne => {
                let z = self.regs.alloc_temp()?;
                self.emit(Instruction::abc(Opcode::CmpEq, dst, lreg, rreg));
                self.emit(Instruction::ad_signed(Opcode::LoadImm, z, 0));
                self.emit(Instruction::abc(Opcode::CmpEq, dst, dst, z));
            }
            BinOp::Lt => {
                self.emit(Instruction::abc(Opcode::CmpLtI64, dst, lreg, rreg));
            }
            BinOp::Le => {
                self.emit(Instruction::abc(Opcode::CmpLeI64, dst, lreg, rreg));
            }
            BinOp::Gt => {
                self.emit(Instruction::abc(Opcode::CmpLtI64, dst, rreg, lreg));
            }
            BinOp::Ge => {
                self.emit(Instruction::abc(Opcode::CmpLeI64, dst, rreg, lreg));
            }
            BinOp::And => {
                self.emit(Instruction::abc(Opcode::MulI64, dst, lreg, rreg));
            }
            BinOp::Or => {
                let z = self.regs.alloc_temp()?;
                self.emit(Instruction::abc(Opcode::AddI64, dst, lreg, rreg));
                self.emit(Instruction::ad_signed(Opcode::LoadImm, z, 0));
                self.emit(Instruction::abc(Opcode::CmpLtI64, dst, z, dst));
            }
            _ => {
                self.emit(Instruction::abc(Opcode::Mov, dst, lreg, 0));
            }
        }
        self.regs.free_temps_to(mark);
        Ok(())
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
            let mark = self.regs.reg_top();
            let arg_base = self.regs.reg_top();

            // If method call, evaluate receiver first.
            if let Some(ref rty) = f.receiver_type
                && let AstNode::FieldAccess {
                    object,
                    ..
                } = *self.module.arena.get(callee)
            {
                let rw = self.cg.slot_width(rty).max(1);
                let rreg = self.regs.alloc_range(rw)?;
                self.emit_expr_into(object, rreg)?;
            }

            // Order arguments (supporting named arguments).
            let raw_args = self.module.arena.slice(args);
            let mut ordered: Vec<Option<AstId>> = vec![None; f.params.len()];
            for (i, &aid) in raw_args.iter().enumerate() {
                if let AstNode::CallArg {
                    name,
                    value,
                } = *self.module.arena.get(aid)
                {
                    if let Some(nsym) = name {
                        let nstr = self.module.interner.resolve(nsym);
                        if let Some(pos) = f.params.iter().position(|p| p.name == nstr) {
                            ordered[pos] = Some(value);
                        }
                    } else if i < ordered.len() {
                        ordered[i] = Some(value);
                    }
                }
            }

            for (param, arg_opt) in f.params.iter().zip(ordered) {
                let pw = self.cg.slot_width(&param.ty).max(1);
                let areg = self.regs.alloc_range(pw)?;
                if let Some(aval) = arg_opt {
                    self.emit_expr_into(aval, areg)?;
                } else {
                    self.emit_zero_range(areg, pw);
                }
            }

            self.emit(Instruction::abc(Opcode::Call, arg_base, vm_fn_idx, dst));
            let ret_w = self.cg.slot_width(&f.ret);
            for i in 1..ret_w {
                self.emit(Instruction::abc(Opcode::CtxPop, dst + i, 0, 0));
            }
            self.regs.free_temps_to(mark);
        } else {
            self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, 0));
        }

        if let Some(tb) = trailing_block {
            self.emit_trailing_block(dst, tb)?;
        }
        Ok(())
    }
}
