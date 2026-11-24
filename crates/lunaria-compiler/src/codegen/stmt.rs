//! Statement and control-flow bytecode emission.

use lunaria_syntax::{AssignOp, AstId, AstNode, BinOp};
use lunaria_vm::{Instruction, Opcode};

use super::{FnCodegen, LoopContext, Place};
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
                is_mut,
                ..
            } => {
                let vname = self.module.interner.resolve(name).to_string();
                let ty = self.expr_type(stmt_id);
                // An arena literal used only through fields can stay in registers.
                let inline_fields = match init.map(|id| self.module.arena.get(id)) {
                    Some(AstNode::StructLit {
                        fields,
                        ..
                    }) if !is_mut
                        && matches!(ty, Type::ArenaStruct(_))
                        && self.field_only_local(name) =>
                    {
                        Some(*fields)
                    }
                    _ => None,
                };
                let width = if inline_fields.is_some() {
                    self.cg.struct_payload_width(&ty)?
                } else {
                    self.cg.slot_width(&ty).max(1)
                };
                let dst = self.regs.alloc_local(vname.clone(), width)?;
                self.inline_arena[usize::from(dst)] = inline_fields.is_some();
                self.local_types.insert(vname, ty.clone());
                if let Some(fields) = inline_fields {
                    self.emit_struct_fields(&ty, fields, dst)?;
                } else if let Some(iid) = init {
                    self.emit_expr_into(iid, dst)?;
                } else {
                    self.emit_zero_range(dst, width);
                }
            }
            AstNode::Assign {
                target,
                op,
                value,
            } => self.with_temps(|this| {
                let dst = this.emit_place(target, true)?;
                let ty = this.expr_type(target);
                let width = this.cg.slot_width(&ty).max(1);
                if op == AssignOp::Assign {
                    if let Place::Slots(reg) = dst {
                        return this.emit_expr_into(value, reg);
                    }
                    let rhs = this.regs.alloc_range(width)?;
                    this.emit_expr_into(value, rhs)?;
                    this.store_place(dst, rhs, width);
                    return Ok(());
                }
                if !ty.is_numeric() {
                    return Err(format!(
                        "compound assignment requires a numeric target, found `{ty}`"
                    ));
                }
                let op = match op {
                    AssignOp::AddAssign => BinOp::Add,
                    AssignOp::SubAssign => BinOp::Sub,
                    AssignOp::MulAssign => BinOp::Mul,
                    AssignOp::DivAssign => BinOp::Div,
                    AssignOp::RemAssign => BinOp::Rem,
                    AssignOp::Assign => unreachable!(),
                };
                let opc = super::bin_arith_opc(op, ty.is_float())?;
                let rhs = this.regs.alloc_temp()?;
                this.emit_expr_into(value, rhs)?;
                let lhs = match dst {
                    Place::Slots(reg) => reg,
                    _ => {
                        let reg = this.regs.alloc_temp()?;
                        this.load_place(reg, dst, 1);
                        reg
                    }
                };
                this.abc(opc, lhs, lhs, rhs);
                this.store_place(dst, lhs, 1);
                Ok(())
            })?,
            AstNode::Return {
                value,
            } => {
                let width = self.cg.slot_width(&self.ret_ty);
                if let Some(src) = value.filter(|_| width == 1).and_then(|id| self.scalar_local(id))
                {
                    self.abc(Opcode::Ret, src, 0, 0);
                    return Ok(());
                }
                self.with_temps(|this| -> Result<(), String> {
                    if let Some(vid) = value {
                        let dst = this.regs.alloc_range(width.max(1))?;
                        this.emit_expr_into(vid, dst)?;
                        for i in (1..width).rev() {
                            this.abc(Opcode::CtxPush, dst + i, 0, 0);
                        }
                        this.abc(Opcode::Ret, dst, 0, 0);
                    } else {
                        this.ret_zero()?;
                    }
                    Ok(())
                })?;
            }
            AstNode::While {
                cond,
                body,
            } => {
                let head_pc = self.current_pc();
                let (cond_reg, exit_jmp) = self.emit_cond_jump(cond)?;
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
                    let (end_reg, step_reg, cond_reg) =
                        (self.regs.alloc_temp()?, self.regs.alloc_temp()?, self.regs.alloc_temp()?);

                    self.emit_expr_into(lhs, idx_reg)?;
                    self.emit_expr_into(rhs, end_reg)?;
                    self.imm(step_reg, 1);

                    let head_pc = self.current_pc();
                    let cmp_op = if op == BinOp::RangeInclusive {
                        Opcode::CmpLeI64
                    } else {
                        Opcode::CmpLtI64
                    };
                    self.abc(cmp_op, cond_reg, idx_reg, end_reg);
                    let exit_jmp = self.emit(Instruction::ad_signed(Opcode::JmpIfNot, cond_reg, 0));

                    self.loops.push(LoopContext {
                        head_pc,
                        break_patches: Vec::new(),
                    });
                    self.emit_stmt(body)?;
                    self.abc(Opcode::AddI64, idx_reg, idx_reg, step_reg);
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
                    self.with_temps(|this| -> Result<(), String> {
                        let ty = this.expr_type(expr);
                        let tmp = this.regs.alloc_range(this.cg.slot_width(&ty).max(1))?;
                        this.emit_expr_into(expr, tmp)
                    })?;
                }
            }
            AstNode::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                let (cond_reg, else_jmp) = self.emit_cond_jump(cond)?;
                self.emit_stmt(then_branch)?;
                if let Some(eb) = else_branch {
                    let end_jmp = self.emit(Instruction::e(Opcode::Jmp, 0));
                    self.patch_jump_ad(else_jmp, cond_reg, self.current_pc());
                    self.emit_stmt(eb)?;
                    self.patch_jump_e(end_jmp, self.current_pc());
                } else {
                    self.patch_jump_ad(else_jmp, cond_reg, self.current_pc());
                }
            }
            AstNode::Match {
                scrutinee,
                arms,
            } => self.with_temps(|this| -> Result<(), String> {
                let scr_reg = this.regs.alloc_temp()?;
                this.emit_expr_into(scrutinee, scr_reg)?;
                let scr_ty = this.expr_type(scrutinee);
                let mut end_jumps = Vec::new();
                for &aid in this.module.arena.slice(arms) {
                    if let AstNode::MatchArm {
                        pattern,
                        body,
                        ..
                    } = *this.module.arena.get(aid)
                    {
                        let next_jmp = if let Some(tag) = this.pattern_tag(pattern, &scr_ty) {
                            let (tag_reg, eq_reg) =
                                (this.regs.alloc_temp()?, this.regs.alloc_temp()?);
                            this.imm(tag_reg, tag as i16);
                            this.abc(Opcode::CmpEq, eq_reg, scr_reg, tag_reg);
                            let j = this.emit(Instruction::ad_signed(Opcode::JmpIfNot, eq_reg, 0));
                            Some((j, eq_reg))
                        } else {
                            None
                        };
                        this.emit_stmt(body)?;
                        end_jumps.push(this.emit(Instruction::e(Opcode::Jmp, 0)));
                        if let Some((j, eq_reg)) = next_jmp {
                            this.patch_jump_ad(j, eq_reg, this.current_pc());
                        }
                    }
                }
                let end_pc = this.current_pc();
                for ej in end_jumps {
                    this.patch_jump_e(ej, end_pc);
                }
                Ok(())
            })?,
            _ => self.with_temps(|this| -> Result<(), String> {
                let tmp = this.regs.alloc_temp()?;
                this.emit_expr_into(stmt_id, tmp)
            })?,
        }
        Ok(())
    }

    fn emit_cond_jump(&mut self, cond: AstId) -> Result<(u8, usize), String> {
        self.with_temps(|this| {
            let c = this.regs.alloc_temp()?;
            this.emit_expr_into(cond, c)?;
            let jmp = this.emit(Instruction::ad_signed(Opcode::JmpIfNot, c, 0));
            Ok((c, jmp))
        })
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
