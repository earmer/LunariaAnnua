//! `.lbc` bytecode code generator targeting `lunaria_vm::Module`.

use std::collections::HashMap;

use lunaria_syntax::{AssignOp, AstId, AstNode, BinOp, UnaryOp};
use lunaria_vm::{FunctionMeta, Instruction, Module, Opcode};

use crate::checker::{CheckedProgram, FnId};
use crate::regalloc::RegAllocator;
use crate::resolver::{LoadedModule, ModuleGraph};
use crate::types::{ModuleId, Type};

/// Compiles a checked multi-file program into a `lunaria_vm::Module` ready for execution or `.lbc` encoding.
pub fn generate_module(graph: &ModuleGraph, checked: &CheckedProgram) -> Result<Module, String> {
    let mut cg = Codegen {
        graph,
        checked,
        code: Vec::new(),
        constants: Vec::new(),
        const_map: HashMap::new(),
        functions: Vec::new(),
        fn_vm_index: HashMap::new(),
    };

    // Reserve VM function indices for all user/builtin functions.
    // Index 0 is reserved for the entry thunk if `main` exists.
    let entry_main = checked.find_entry_main(graph.entry);
    let base_idx = usize::from(entry_main.is_some());
    for (i, f) in checked.functions.iter().enumerate() {
        cg.fn_vm_index.insert(f.id, base_idx + i);
    }

    // Reserve function metadata slots.
    let total_fns = base_idx + checked.functions.len();
    cg.functions.resize(
        total_fns,
        FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 1,
        },
    );

    // Emit entry thunk at PC 0 if `main` exists:
    //   CALL arg_base=1, func_id=main_idx, ret_reg=0
    //   HALT
    if let Some(main_id) = entry_main {
        let main_vm_idx = cg.fn_vm_index[&main_id] as u8;
        cg.functions[0] = FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 4,
        };
        cg.code.push(Instruction::abc(Opcode::Call, 1, main_vm_idx, 0));
        cg.code.push(Instruction::abc(Opcode::Halt, 0, 0, 0));
    }

    // Compile each function body.
    for i in 0..checked.functions.len() {
        let fn_id = FnId(i);
        cg.compile_function(fn_id)?;
    }

    Ok(Module::new(cg.functions, cg.constants, cg.code))
}

struct LoopContext {
    head_pc: usize,
    break_patches: Vec<usize>,
}

struct Codegen<'a> {
    graph: &'a ModuleGraph,
    checked: &'a CheckedProgram,
    code: Vec<Instruction>,
    constants: Vec<u64>,
    const_map: HashMap<u64, u16>,
    functions: Vec<FunctionMeta>,
    fn_vm_index: HashMap<FnId, usize>,
}

impl<'a> Codegen<'a> {
    fn intern_const(&mut self, bits: u64) -> Result<u16, String> {
        if let Some(&idx) = self.const_map.get(&bits) {
            return Ok(idx);
        }
        let idx = u16::try_from(self.constants.len())
            .map_err(|_| "constant pool overflow (> 65535 constants)".to_string())?;
        self.constants.push(bits);
        self.const_map.insert(bits, idx);
        Ok(idx)
    }

    /// Number of scalar 64-bit register slots occupied by a value of type `ty`.
    fn slot_width(&self, ty: &Type) -> u8 {
        match ty {
            Type::Unit => 0,
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => {
                if let Some(s) = self.checked.get_struct(*id) {
                    let sum: u8 = s.fields.iter().map(|f| self.slot_width(&f.ty).max(1)).sum();
                    sum.max(1)
                } else {
                    1
                }
            }
            _ => 1,
        }
    }

    /// Returns `(slot_offset, field_type)` for a field on a struct type.
    fn field_slot_offset(&self, ty: &Type, field_name: &str) -> Option<(u8, Type)> {
        let id = match ty {
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => *id,
            _ => return None,
        };
        let s = self.checked.get_struct(id)?;
        let mut offset = 0u8;
        for f in &s.fields {
            let w = self.slot_width(&f.ty).max(1);
            if f.name == field_name {
                return Some((offset, f.ty.clone()));
            }
            offset = offset.saturating_add(w);
        }
        None
    }

    fn compile_function(&mut self, fn_id: FnId) -> Result<(), String> {
        let f = &self.checked.functions[fn_id.0];
        let mod_id = f.module;
        let m = self.graph.get(mod_id);
        let entry_pc = self.code.len() as u32;

        let mut regs = RegAllocator::new();
        let mut local_types: HashMap<String, Type> = HashMap::new();

        let AstNode::FnDecl {
            receiver,
            body,
            ..
        } = *m.arena.get(f.ast_id)
        else {
            return Ok(());
        };

        // Bind receiver (if method) and parameters into r0..rN.
        if let Some(rid) = receiver
            && let AstNode::Param {
                name,
                ..
            } = *m.arena.get(rid)
            && let Some(rty) = &f.receiver_type
        {
            let rname = m.interner.resolve(name).to_string();
            let w = self.slot_width(rty).max(1);
            regs.alloc_local(rname.clone(), w)?;
            local_types.insert(rname, rty.clone());
        }

        for p in &f.params {
            let w = self.slot_width(&p.ty).max(1);
            regs.alloc_local(p.name.clone(), w)?;
            local_types.insert(p.name.clone(), p.ty.clone());
        }
        let num_params = regs.reg_top();
        let ret_ty = f.ret.clone();

        let mut fn_cg = FnCodegen {
            cg: self,
            module: m,
            mod_id,
            regs,
            local_types,
            ret_ty,
            loops: Vec::new(),
        };

        fn_cg.emit_stmt(body)?;

        // Implicit return 0 at end of function in case control falls through.
        let z = fn_cg.regs.alloc_temp()?;
        fn_cg.cg.code.push(Instruction::ad_signed(Opcode::LoadImm, z, 0));
        fn_cg.cg.code.push(Instruction::abc(Opcode::Ret, z, 0, 0));

        let max_stack = fn_cg.regs.max_stack_size().max(1);
        let vm_idx = self.fn_vm_index[&fn_id];
        self.functions[vm_idx] = FunctionMeta {
            entry_pc,
            num_params,
            max_stack_size: max_stack,
        };
        Ok(())
    }
}

struct FnCodegen<'a, 'b> {
    cg: &'b mut Codegen<'a>,
    module: &'a LoadedModule,
    mod_id: ModuleId,
    regs: RegAllocator,
    local_types: HashMap<String, Type>,
    ret_ty: Type,
    loops: Vec<LoopContext>,
}

impl<'a, 'b> FnCodegen<'a, 'b> {
    fn emit(&mut self, insn: Instruction) -> usize {
        let pc = self.cg.code.len();
        self.cg.code.push(insn);
        pc
    }

    fn patch_jump_ad(&mut self, jmp_pc: usize, cond_reg: u8, op: Opcode, target_pc: usize) {
        let offset = (target_pc as isize - jmp_pc as isize) as i16;
        self.cg.code[jmp_pc] = Instruction::ad_signed(op, cond_reg, offset);
    }

    fn patch_jump_e(&mut self, jmp_pc: usize, op: Opcode, target_pc: usize) {
        let offset = (target_pc as isize - jmp_pc as isize) as i32;
        self.cg.code[jmp_pc] = Instruction::e(op, offset);
    }

    fn expr_type(&self, id: AstId) -> Type {
        self.cg.checked.expr_type(self.mod_id, id).cloned().unwrap_or(Type::I64)
    }

    fn emit_stmt(&mut self, stmt_id: AstId) -> Result<(), String> {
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
                    for i in 0..width {
                        self.emit(Instruction::ad_signed(Opcode::LoadImm, dst + i, 0));
                    }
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
                let head_pc = self.cg.code.len();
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
                let back_pc = self.cg.code.len();
                let back_off = (head_pc as isize - back_pc as isize) as i32;
                self.emit(Instruction::e(Opcode::JmpBack, back_off));

                let after_pc = self.cg.code.len();
                self.patch_jump_ad(exit_jmp, cond_reg, Opcode::JmpIfNot, after_pc);
                if let Some(lctx) = self.loops.pop() {
                    for bp in lctx.break_patches {
                        self.patch_jump_e(bp, Opcode::Jmp, after_pc);
                    }
                }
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

                    let head_pc = self.cg.code.len();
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
                    let back_pc = self.cg.code.len();
                    self.emit(Instruction::e(
                        Opcode::JmpBack,
                        (head_pc as isize - back_pc as isize) as i32,
                    ));

                    let after_pc = self.cg.code.len();
                    self.patch_jump_ad(exit_jmp, cond_reg, Opcode::JmpIfNot, after_pc);
                    if let Some(lctx) = self.loops.pop() {
                        for bp in lctx.break_patches {
                            self.patch_jump_e(bp, Opcode::Jmp, after_pc);
                        }
                    }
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
                    let pc = self.cg.code.len();
                    self.emit(Instruction::e(
                        Opcode::JmpBack,
                        (target as isize - pc as isize) as i32,
                    ));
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
                    let else_pc = self.cg.code.len();
                    self.patch_jump_ad(else_jmp, cond_reg, Opcode::JmpIfNot, else_pc);
                    self.emit_stmt(eb)?;
                    let end_pc = self.cg.code.len();
                    self.patch_jump_e(end_jmp, Opcode::Jmp, end_pc);
                } else {
                    let end_pc = self.cg.code.len();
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
                        let pat_tag = self.pattern_tag(pattern, &scr_ty);
                        if let Some(tag) = pat_tag {
                            let tag_reg = self.regs.alloc_temp()?;
                            let eq_reg = self.regs.alloc_temp()?;
                            self.emit(Instruction::ad_signed(Opcode::LoadImm, tag_reg, tag as i16));
                            self.emit(Instruction::abc(Opcode::CmpEq, eq_reg, scr_reg, tag_reg));
                            let next_jmp =
                                self.emit(Instruction::ad_signed(Opcode::JmpIfNot, eq_reg, 0));
                            self.emit_stmt(body)?;
                            end_jumps.push(self.emit(Instruction::e(Opcode::Jmp, 0)));
                            let next_pc = self.cg.code.len();
                            self.patch_jump_ad(next_jmp, eq_reg, Opcode::JmpIfNot, next_pc);
                        } else {
                            self.emit_stmt(body)?;
                            end_jumps.push(self.emit(Instruction::e(Opcode::Jmp, 0)));
                        }
                    }
                }
                let end_pc = self.cg.code.len();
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
                if let Type::Enum(eid) = scr_ty {
                    self.cg
                        .checked
                        .get_enum(*eid)
                        .and_then(|e| e.variants.iter().find(|v| v.name == vname))
                        .map(|v| v.tag)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn emit_expr_into(&mut self, expr_id: AstId, dst: u8) -> Result<(), String> {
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
                let tag = if let Type::Enum(eid) = ty {
                    let vname = self.module.interner.resolve(name);
                    self.cg
                        .checked
                        .get_enum(eid)
                        .and_then(|e| e.variants.iter().find(|v| v.name == vname))
                        .map_or(0, |v| v.tag)
                } else {
                    0
                };
                self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, tag as i16));
            }
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                if let Some(src) = self.regs.lookup_local(name) {
                    let ty = self.local_types.get(name).cloned().unwrap_or(Type::I64);
                    let w = self.cg.slot_width(&ty).max(1);
                    for i in 0..w {
                        if dst + i != src + i {
                            self.emit(Instruction::abc(Opcode::Mov, dst + i, src + i, 0));
                        }
                    }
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
                let mark = self.regs.reg_top();
                let lreg = self.regs.alloc_temp()?;
                let rreg = self.regs.alloc_temp()?;
                self.emit_expr_into(lhs, lreg)?;
                self.emit_expr_into(rhs, rreg)?;
                let is_float = self.expr_type(lhs).is_float() || self.expr_type(rhs).is_float();
                match op {
                    BinOp::Add => {
                        let opc = if is_float {
                            Opcode::AddF64
                        } else {
                            Opcode::AddI64
                        };
                        self.emit(Instruction::abc(opc, dst, lreg, rreg));
                    }
                    BinOp::Sub => {
                        let opc = if is_float {
                            Opcode::SubF64
                        } else {
                            Opcode::SubI64
                        };
                        self.emit(Instruction::abc(opc, dst, lreg, rreg));
                    }
                    BinOp::Mul => {
                        let opc = if is_float {
                            Opcode::MulF64
                        } else {
                            Opcode::MulI64
                        };
                        self.emit(Instruction::abc(opc, dst, lreg, rreg));
                    }
                    BinOp::Div => {
                        let opc = if is_float {
                            Opcode::DivF64
                        } else {
                            Opcode::DivI64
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
            }
            AstNode::StructLit {
                fields,
                ..
            } => {
                let sty = self.expr_type(expr_id);
                let width = self.cg.slot_width(&sty).max(1);
                for i in 0..width {
                    self.emit(Instruction::ad_signed(Opcode::LoadImm, dst + i, 0));
                }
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
                        for i in 0..fw {
                            if dst + i != base_reg + off + i {
                                self.emit(Instruction::abc(
                                    Opcode::Mov,
                                    dst + i,
                                    base_reg + off + i,
                                    0,
                                ));
                            }
                        }
                    } else {
                        let mark = self.regs.reg_top();
                        let ow = self.cg.slot_width(&obj_ty).max(1);
                        let tmp = self.regs.alloc_range(ow)?;
                        self.emit_expr_into(object, tmp)?;
                        for i in 0..fw {
                            self.emit(Instruction::abc(Opcode::Mov, dst + i, tmp + off + i, 0));
                        }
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
                if let Some(&target_fn) = self.cg.checked.call_targets.get(&(self.mod_id, expr_id))
                {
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
                            for i in 0..pw {
                                self.emit(Instruction::ad_signed(Opcode::LoadImm, areg + i, 0));
                            }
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
                    self.emit(Instruction::abc(Opcode::CtxPush, dst, 0, 0));
                    self.emit_stmt(tb)?;
                    let tmp = self.regs.alloc_temp()?;
                    self.emit(Instruction::abc(Opcode::CtxPop, tmp, 0, 0));
                }
            }
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                self.emit_expr_into(expr, dst)?;
                self.emit(Instruction::abc(Opcode::CtxPush, dst, 0, 0));
                self.emit_stmt(block)?;
                let mark = self.regs.reg_top();
                let tmp = self.regs.alloc_temp()?;
                self.emit(Instruction::abc(Opcode::CtxPop, tmp, 0, 0));
                self.regs.free_temps_to(mark);
            }
            _ => {
                self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, 0));
            }
        }
        Ok(())
    }

    /// Resolves a chain of `Ident` / `FieldAccess` directly to a local register offset, if possible.
    fn resolve_lvalue_reg(&self, expr_id: AstId) -> Option<u8> {
        match *self.module.arena.get(expr_id) {
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                self.regs.lookup_local(name)
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let base = self.resolve_lvalue_reg(object)?;
                let obj_ty = self.expr_type(object);
                let fname = self.module.interner.resolve(field);
                let (off, _) = self.cg.field_slot_offset(&obj_ty, fname)?;
                Some(base + off)
            }
            _ => None,
        }
    }
}
