//! Statement and control-flow bytecode emission.

use lunaria_syntax::{AssignOp, AstId, AstNode, BinOp};
use lunaria_vm::{Instruction, Opcode};

use super::{FnCodegen, LoopContext};
use crate::types::Type;

impl<'a, 'b> FnCodegen<'a, 'b> {
    pub(super) fn emit_stmt(&mut self, stmt_id: AstId) -> Result<(), String> {
        match *self.module.arena.get(stmt_id) {
            AstNode::Block {
                stmts,
            } => {
                let scope = self.regs.enter_scope();
                for &sid in self.module.arena.slice(stmts) {
                    self.emit_stmt(sid)?;
                }
                self.regs.free_local_regs(scope);
            }
            AstNode::VarDecl {
                name,
                init,
                ..
            } => {
                let vname = self.module.interner.resolve(name).to_string();
                let ty = self.expr_type(stmt_id);
                let width = self.cg.slot_width(&ty).max(1);
                let dst = self.regs.alloc_local(vname.clone(), width)?;
                self.local_types.insert(vname, ty);
                if let Some(iid) = init {
                    self.emit_expr_into(iid, dst)?;
                } else {
                    self.emit_zero_range(dst, width);
                }
            }
            AstNode::Assign {
                target,
                op,
                value,
            } => {
                if let AstNode::Ident(sym) = *self.module.arena.get(target) {
                    let name = self.module.interner.resolve(sym);
                    if let Some(dst) = self.regs.lookup_local(name) {
                        if op == AssignOp::Assign {
                            self.emit_expr_into(value, dst)?;
                        } else {
                            let mark = self.regs.reg_top();
                            let rhs = self.regs.alloc_temp()?;
                            self.emit_expr_into(value, rhs)?;
                            let is_float = self.local_types.get(name).is_some_and(Type::is_float);
                            let opc = match (op, is_float) {
                                (AssignOp::AddAssign, false) => Opcode::AddI64,
                                (AssignOp::SubAssign, false) => Opcode::SubI64,
                                (AssignOp::MulAssign, false) => Opcode::MulI64,
                                (AssignOp::DivAssign, false) => Opcode::DivI64,
                                (AssignOp::AddAssign, true) => Opcode::AddF64,
                                (AssignOp::SubAssign, true) => Opcode::SubF64,
                                (AssignOp::MulAssign, true) => Opcode::MulF64,
                                (AssignOp::DivAssign, true) => Opcode::DivF64,
                                _ => Opcode::AddI64,
                            };
                            self.emit(Instruction::abc(opc, dst, dst, rhs));
                            self.regs.free_temps_to(mark);
                        }
                    }
                }
            }
            AstNode::Return {
                value,
            } => {
                let mark = self.regs.reg_top();
                let width = self.cg.slot_width(&self.ret_ty);
                if let Some(vid) = value {
                    let dst = self.regs.alloc_range(width.max(1))?;
                    self.emit_expr_into(vid, dst)?;
                    // For multi-slot return values, push slots 1..width in reverse onto ctx stack.
                    for i in (1..width).rev() {
                        self.emit(Instruction::abc(Opcode::CtxPush, dst + i, 0, 0));
                    }
                    self.emit(Instruction::abc(Opcode::Ret, dst, 0, 0));
                } else {
                    let z = self.regs.alloc_temp()?;
                    self.emit(Instruction::ad_signed(Opcode::LoadImm, z, 0));
                    self.emit(Instruction::abc(Opcode::Ret, z, 0, 0));
                }
                self.regs.free_temps_to(mark);
            }
            AstNode::While {
                cond,
                body,
            } => {
                let head_pc = self.current_pc();
                let mark = self.regs.reg_top();
                let cond_reg = self.regs.alloc_temp()?;
                self.emit_expr_into(cond, cond_reg)?;
                let exit_jmp = self.emit(Instruction::ad_signed(Opcode::JmpIfNot, cond_reg, 0));
                self.regs.free_temps_to(mark);

                self.loops.push(LoopContext {
                    head_pc,
                    break_patches: Vec::new(),
                });
                self.emit_stmt(body)?;
                self.finish_loop(head_pc, exit_jmp, cond_reg);
            }
            AstNode::For {
                binding,
                iter,
                body,
                ..
            } => {
                // Support `for i in start..end do ... end` and `start..=end`.
                if let AstNode::Binary {
                    op: op @ (BinOp::Range | BinOp::RangeInclusive),
                    lhs,
                    rhs,
                } = *self.module.arena.get(iter)
                {
                    let scope = self.regs.enter_scope();
                    let bname = self.module.interner.resolve(binding).to_string();
                    let idx_reg = self.regs.alloc_local(bname.clone(), 1)?;
                    self.local_types.insert(bname, Type::I64);
                    let end_reg = self.regs.alloc_temp()?;
                    let step_reg = self.regs.alloc_temp()?;
                    let cond_reg = self.regs.alloc_temp()?;

                    self.emit_expr_into(lhs, idx_reg)?;
                    self.emit_expr_into(rhs, end_reg)?;
                    self.emit(Instruction::ad_signed(Opcode::LoadImm, step_reg, 1));

                    let head_pc = self.current_pc();
                    let cmp_op = if op == BinOp::RangeInclusive {
                        Opcode::CmpLeI64
                    } else {
                        Opcode::CmpLtI64
                    };
                    self.emit(Instruction::abc(cmp_op, cond_reg, idx_reg, end_reg));
                    let exit_jmp = self.emit(Instruction::ad_signed(Opcode::JmpIfNot, cond_reg, 0));

                    self.loops.push(LoopContext {
                        head_pc,
                        break_patches: Vec::new(),
                    });
                    self.emit_stmt(body)?;
                    self.emit(Instruction::abc(Opcode::AddI64, idx_reg, idx_reg, step_reg));
                    self.finish_loop(head_pc, exit_jmp, cond_reg);
                    self.regs.free_local_regs(scope);
                }
            }
            AstNode::Break {
                ..
            } => {
                let pc = self.emit(Instruction::e(Opcode::Jmp, 0));
                if let Some(lctx) = self.loops.last_mut() {
                    lctx.break_patches.push(pc);
                }
            }
            AstNode::Continue => {
                if let Some(lctx) = self.loops.last() {
                    let target = lctx.head_pc;
                    self.emit_jmp_back(target);
                }
            }
            AstNode::ExprStmt {
                expr,
            } => {
                if matches!(
                    *self.module.arena.get(expr),
                    AstNode::If { .. } | AstNode::Match { .. }
                ) {
                    self.emit_stmt(expr)?;
                } else {
                    let mark = self.regs.reg_top();
                    let ty = self.expr_type(expr);
                    let w = self.cg.slot_width(&ty).max(1);
                    let tmp = self.regs.alloc_range(w)?;
                    self.emit_expr_into(expr, tmp)?;
                    self.regs.free_temps_to(mark);
                }
            }
            AstNode::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                let mark = self.regs.reg_top();
                let cond_reg = self.regs.alloc_temp()?;
                self.emit_expr_into(cond, cond_reg)?;
                let else_jmp = self.emit(Instruction::ad_signed(Opcode::JmpIfNot, cond_reg, 0));
                self.regs.free_temps_to(mark);

                self.emit_stmt(then_branch)?;
                if let Some(eb) = else_branch {
                    let end_jmp = self.emit(Instruction::e(Opcode::Jmp, 0));
                    let else_pc = self.current_pc();
                    self.patch_jump_ad(else_jmp, cond_reg, Opcode::JmpIfNot, else_pc);
                    self.emit_stmt(eb)?;
                    let end_pc = self.current_pc();
                    self.patch_jump_e(end_jmp, Opcode::Jmp, end_pc);
                } else {
                    let end_pc = self.current_pc();
                    self.patch_jump_ad(else_jmp, cond_reg, Opcode::JmpIfNot, end_pc);
                }
            }
            AstNode::Match {
                scrutinee,
                arms,
            } => {
                let mark = self.regs.reg_top();
                let scr_reg = self.regs.alloc_temp()?;
                self.emit_expr_into(scrutinee, scr_reg)?;
                let scr_ty = self.expr_type(scrutinee);
                let mut end_jumps = Vec::new();
                for &aid in self.module.arena.slice(arms) {
                    if let AstNode::MatchArm {
                        pattern,
                        body,
                        ..
                    } = *self.module.arena.get(aid)
                    {
                        if let Some(tag) = self.pattern_tag(pattern, &scr_ty) {
                            let tag_reg = self.regs.alloc_temp()?;
                            let eq_reg = self.regs.alloc_temp()?;
                            self.emit(Instruction::ad_signed(Opcode::LoadImm, tag_reg, tag as i16));
                            self.emit(Instruction::abc(Opcode::CmpEq, eq_reg, scr_reg, tag_reg));
                            let next_jmp =
                                self.emit(Instruction::ad_signed(Opcode::JmpIfNot, eq_reg, 0));
                            self.emit_stmt(body)?;
                            end_jumps.push(self.emit(Instruction::e(Opcode::Jmp, 0)));
                            let next_pc = self.current_pc();
                            self.patch_jump_ad(next_jmp, eq_reg, Opcode::JmpIfNot, next_pc);
                        } else {
                            self.emit_stmt(body)?;
                            end_jumps.push(self.emit(Instruction::e(Opcode::Jmp, 0)));
                        }
                    }
                }
                let end_pc = self.current_pc();
                for ej in end_jumps {
                    self.patch_jump_e(ej, Opcode::Jmp, end_pc);
                }
                self.regs.free_temps_to(mark);
            }
            _ => {
                let mark = self.regs.reg_top();
                let tmp = self.regs.alloc_temp()?;
                self.emit_expr_into(stmt_id, tmp)?;
                self.regs.free_temps_to(mark);
            }
        }
        Ok(())
    }

    fn pattern_tag(&self, pat_id: AstId, scr_ty: &Type) -> Option<u32> {
        match *self.module.arena.get(pat_id) {
            AstNode::IntLit(v) => Some(v as u32),
            AstNode::EnumShorthand {
                name,
            } => {
                let vname = self.module.interner.resolve(name);
                self.resolve_enum_tag(scr_ty, vname)
            }
            _ => None,
        }
    }
}
