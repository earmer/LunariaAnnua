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
                let dst = self.regs.alloc_range(width)?;
                if let Some(fields) = inline_fields {
                    self.emit_struct_fields(&ty, fields, dst)?;
                } else if let Some(iid) = init {
                    self.emit_typed(iid, dst, &ty)?;
                } else if let Type::DynArray(elem) = &ty {
                    self.abc(Opcode::ArrayNew, dst, self.cg.slot_width(elem).max(1), 0);
                } else if let Type::Map(key, elem) = &ty {
                    let width = self
                        .cg
                        .slot_width(key)
                        .checked_add(self.cg.slot_width(elem).max(1))
                        .ok_or("map entry exceeds 255 slots")?;
                    self.abc(Opcode::ArrayNew, dst, width, 0);
                } else {
                    self.emit_zero_range(dst, width);
                }
                self.bind_local(vname, dst, inline_fields.is_some());
            }
            AstNode::Assign {
                target,
                op,
                value,
            } => self.with_temps(|this| {
                if op == AssignOp::Assign && this.emit_map_assignment(target, value)? {
                    return Ok(());
                }
                let dst = this.emit_place(target, true)?;
                let ty = this.expr_type(target);
                let width = this.cg.slot_width(&ty).max(1);
                if op == AssignOp::Assign {
                    if let Place::Slots(reg) = dst {
                        return this.emit_typed(value, reg, &ty);
                    }
                    // Direct in-place element-to-element struct copy (`a[i] = a[parent]`) via CopySlots.
                    if let Place::Element {
                        object: dst_obj,
                        index: dst_idx,
                        offset: 0,
                        slice: false,
                    } = dst
                        && width >= 2
                        && let AstNode::Index {
                            object: src_obj_ast,
                            index: src_idx_ast,
                        } = *this.module.arena.get(value)
                        && matches!(this.expr_type(src_obj_ast), Type::DynArray(_))
                    {
                        let src_place = this.emit_element_place(src_obj_ast, src_idx_ast)?;
                        if let Place::Element {
                            object: src_obj,
                            index: src_idx,
                            offset: 0,
                            slice: false,
                        } = src_place
                        {
                            let dst_ptr = this.regs.alloc_temp()?;
                            let src_ptr = this.regs.alloc_temp()?;
                            this.abc(Opcode::ElemAddr, dst_ptr, dst_obj, dst_idx);
                            this.abc(Opcode::ElemAddr, src_ptr, src_obj, src_idx);
                            this.abc(Opcode::CopySlots, dst_ptr, src_ptr, width);
                            return Ok(());
                        }
                    }
                    let rhs = this.regs.alloc_range(width)?;
                    this.emit_typed(value, rhs, &ty)?;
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
                let opc = super::bin_arith_opc(op, &ty)?;
                let lhs = match dst {
                    Place::Slots(reg) if this.is_pure_operand(value, None) => reg,
                    _ => {
                        let reg = this.regs.alloc_temp()?;
                        this.load_place(reg, dst, 1);
                        reg
                    }
                };
                let rhs = this.regs.alloc_temp()?;
                this.emit_typed(value, rhs, &ty)?;
                this.abc(opc, lhs, lhs, rhs);
                this.store_place(dst, lhs, 1);
                Ok(())
            })?,
            AstNode::Return {
                value,
            } => {
                let width = self.cg.slot_width(&self.ret_ty);
                if let Some(src) = value
                    .filter(|&id| width == 1 && self.expr_type(id) == self.ret_ty)
                    .and_then(|id| self.scalar_local(id))
                {
                    self.abc(Opcode::Ret, src, 0, 0);
                    return Ok(());
                }
                self.with_temps(|this| -> Result<(), String> {
                    if let Some(vid) = value {
                        let dst = this.regs.alloc_range(width.max(1))?;
                        this.emit_typed(vid, dst, &this.ret_ty.clone())?;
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
                    continues: None,
                });
                self.emit_stmt(body)?;
                self.finish_loop(head_pc, exit_jmp, cond_reg)?;
            }
            AstNode::For {
                binding,
                iter,
                body,
                index,
            } => {
                if let AstNode::Binary {
                    op: op @ (BinOp::Range | BinOp::RangeInclusive),
                    lhs,
                    rhs,
                } = *self.module.arena.get(iter)
                {
                    let scope = self.regs.enter_scope();
                    let bname = self.module.interner.resolve(binding).to_string();
                    let idx_reg = self.regs.alloc_temp()?;
                    let counter = index.map(|_| self.regs.alloc_temp()).transpose()?;
                    let (end_reg, step_reg, cond_reg) =
                        (self.regs.alloc_temp()?, self.regs.alloc_temp()?, self.regs.alloc_temp()?);

                    self.emit_typed(lhs, idx_reg, &Type::I64)?;
                    self.emit_typed(rhs, end_reg, &Type::I64)?;
                    self.imm(step_reg, 1);
                    self.bind_local(bname, idx_reg, false);
                    if let Some((name, r)) = index.zip(counter) {
                        self.imm(r, 0);
                        self.bind_local(self.module.interner.resolve(name).to_string(), r, false);
                    }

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
                        continues: Some(Vec::new()),
                    });
                    self.emit_stmt(body)?;
                    self.patch_for_continues();
                    if let Some(r) = counter {
                        self.abc(Opcode::AddI64, r, r, step_reg);
                    }
                    self.abc(Opcode::AddI64, idx_reg, idx_reg, step_reg);
                    self.finish_loop(head_pc, exit_jmp, cond_reg)?;
                    self.regs.free_local_regs(scope);
                } else {
                    self.emit_array_for(binding, index, iter, body)?;
                }
            }
            AstNode::Break {
                value: None,
            } if !self.loops.is_empty() => {
                let pc = self.emit(Instruction::e(Opcode::Jmp, 0));
                self.loops.last_mut().unwrap().break_patches.push(pc);
            }
            AstNode::Continue if !self.loops.is_empty() => {
                let lctx = self.loops.last().unwrap();
                if lctx.continues.is_some() {
                    let pc = self.emit(Instruction::e(Opcode::Jmp, 0));
                    self.loops.last_mut().unwrap().continues.as_mut().unwrap().push(pc);
                } else {
                    self.emit_jmp_back(lctx.head_pc);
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
                capture,
                then_branch,
                else_branch,
            } => {
                let scope = self.regs.enter_scope();
                let (cond_reg, else_jmp) = if let Some(name) = capture {
                    let Type::Optional(inner) = self.expr_type(cond) else {
                        return Err("if capture requires an optional value".into());
                    };
                    let width = self.cg.slot_width(&Type::Optional(inner));
                    let reg = self.regs.alloc_range(width)?;
                    self.emit_expr_into(cond, reg)?;
                    self.bind_local(self.module.interner.resolve(name).to_string(), reg + 1, false);
                    (reg, self.emit(Instruction::ad_signed(Opcode::JmpIfNot, reg, 0)))
                } else {
                    self.emit_cond_jump(cond)?
                };
                self.emit_stmt(then_branch)?;
                self.regs.free_local_regs(scope);
                if let Some(eb) = else_branch {
                    let end_jmp = self.emit(Instruction::e(Opcode::Jmp, 0));
                    self.patch_jump_ad(else_jmp, cond_reg, self.current_pc())?;
                    self.emit_stmt(eb)?;
                    self.patch_jump_e(end_jmp, self.current_pc());
                } else {
                    self.patch_jump_ad(else_jmp, cond_reg, self.current_pc())?;
                }
            }
            AstNode::Match {
                scrutinee,
                arms,
            } => self.with_temps(|this| -> Result<(), String> {
                let scr_ty = this.expr_type(scrutinee);
                if !scr_ty.is_int() && !matches!(scr_ty, Type::Enum(_)) {
                    return Err(format!("unsupported match scrutinee `{scr_ty}`"));
                }
                let scr_reg = this.regs.alloc_temp()?;
                this.emit_expr_into(scrutinee, scr_reg)?;
                let mut end_jumps = Vec::new();
                for &aid in this.module.arena.slice(arms) {
                    let AstNode::MatchArm {
                        pattern,
                        body,
                        guard: None,
                    } = *this.module.arena.get(aid)
                    else {
                        return Err("unsupported match arm".into());
                    };
                    let next_jmp = if let Some(tag) = this.pattern_tag(pattern, &scr_ty) {
                        let (tag_reg, eq_reg) = (this.regs.alloc_temp()?, this.regs.alloc_temp()?);
                        this.emit_int(tag_reg, tag)?;
                        this.abc(Opcode::CmpEq, eq_reg, scr_reg, tag_reg);
                        let j = this.emit(Instruction::ad_signed(Opcode::JmpIfNot, eq_reg, 0));
                        Some((j, eq_reg))
                    } else if matches!(*this.module.arena.get(pattern), AstNode::Ident(sym)
                        if this.module.interner.resolve(sym) == "_")
                    {
                        None
                    } else {
                        return Err(format!(
                            "unsupported match pattern {:?}",
                            this.module.arena.get(pattern)
                        ));
                    };
                    this.emit_stmt(body)?;
                    end_jumps.push(this.emit(Instruction::e(Opcode::Jmp, 0)));
                    if let Some((j, eq_reg)) = next_jmp {
                        this.patch_jump_ad(j, eq_reg, this.current_pc())?;
                    }
                }
                let end_pc = this.current_pc();
                for ej in end_jumps {
                    this.patch_jump_e(ej, end_pc);
                }
                Ok(())
            })?,
            ref node => return Err(format!("unsupported statement {node:?}")),
        }
        Ok(())
    }

    pub(super) fn patch_for_continues(&mut self) {
        let target = self.current_pc();
        let jumps = self.loops.last_mut().unwrap().continues.take().unwrap();
        for jump in jumps {
            self.patch_jump_e(jump, target);
        }
    }

    fn emit_cond_jump(&mut self, cond: AstId) -> Result<(u8, usize), String> {
        self.with_temps(|this| {
            let c = this.regs.alloc_temp()?;
            this.emit_typed(cond, c, &Type::Bool)?;
            let jmp = this.emit(Instruction::ad_signed(Opcode::JmpIfNot, c, 0));
            Ok((c, jmp))
        })
    }

    fn pattern_tag(&self, pat_id: AstId, scr_ty: &Type) -> Option<i64> {
        match *self.module.arena.get(pat_id) {
            AstNode::IntLit(v) => Some(v),
            AstNode::EnumShorthand {
                name,
            } => {
                let vname = self.module.interner.resolve(name);
                self.resolve_enum_tag(scr_ty, vname).map(i64::from)
            }
            _ => None,
        }
    }
}
