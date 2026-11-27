//! `.lbc` bytecode code generator targeting `lunaria_vm::Module`.

mod collection;
mod expr;
mod map;
mod stmt;

use std::collections::{HashMap, HashSet};

use lunaria_syntax::{AstId, AstNode, BinOp, Symbol};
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
    if total_fns > 256 {
        return Err("module exceeds the 256 bytecode function limit".into());
    }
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

#[derive(Clone, Copy)]
pub(super) enum Place {
    Slots(u8),
    Element {
        object: u8,
        index: u8,
        offset: u8,
        slice: bool,
    },
    Memory {
        object: u8,
        offset: u8,
        arena: bool,
    },
}

impl Place {
    fn field(self, offset: u8) -> Self {
        match self {
            Self::Slots(base) => Self::Slots(base + offset),
            Self::Element {
                object,
                index,
                offset: base,
                slice,
            } => Self::Element {
                object,
                index,
                offset: base + offset,
                slice,
            },
            Self::Memory {
                object,
                offset: base,
                arena,
            } => Self::Memory {
                object,
                offset: base + offset,
                arena,
            },
        }
    }
}

pub(super) struct LoopContext {
    pub(super) head_pc: usize,
    pub(super) break_patches: Vec<usize>,
    pub(super) continues: Option<Vec<usize>>,
}

pub(super) struct Codegen<'a> {
    pub(super) graph: &'a ModuleGraph,
    pub(super) checked: &'a CheckedProgram,
    pub(super) code: Vec<Instruction>,
    pub(super) constants: Vec<u64>,
    pub(super) const_map: HashMap<u64, u16>,
    pub(super) functions: Vec<FunctionMeta>,
    pub(super) fn_vm_index: HashMap<FnId, usize>,
}

impl<'a> Codegen<'a> {
    pub(super) fn intern_string(&mut self, value: &str) -> Result<u16, String> {
        let index = u16::try_from(self.constants.len()).map_err(|_| "constant pool overflow")?;
        self.constants.push(value.len() as u64);
        for chunk in value.as_bytes().chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.constants.push(u64::from_le_bytes(word));
        }
        Ok(index)
    }

    pub(super) fn intern_const(&mut self, bits: u64) -> Result<u16, String> {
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
    pub(super) fn slot_width(&self, ty: &Type) -> u8 {
        match ty {
            Type::Unit => 0,
            Type::Slice(_) | Type::Str => 2,
            Type::Optional(inner) => self.slot_width(inner).max(1).saturating_add(1),
            Type::Struct(id) => {
                if let Some(s) = self.checked.get_struct(*id) {
                    let sum = s
                        .fields
                        .iter()
                        .fold(0u8, |sum, f| sum.saturating_add(self.slot_width(&f.ty).max(1)));
                    sum.max(1)
                } else {
                    1
                }
            }
            _ => 1,
        }
    }

    pub(super) fn struct_payload_width(&self, ty: &Type) -> Result<u8, String> {
        let id = match ty {
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => *id,
            _ => return Err(format!("`{ty}` has no struct layout")),
        };
        let info = self.checked.get_struct(id).ok_or("missing struct layout")?;
        info.fields
            .iter()
            .try_fold(0u8, |sum, f| {
                sum.checked_add(self.slot_width(&f.ty).max(1))
                    .ok_or_else(|| "struct exceeds 255 slots".to_string())
            })
            .map(|sum| sum.max(1))
    }

    /// Returns `(slot_offset, field_type)` for a field on a struct type.
    pub(super) fn field_slot_offset(&self, ty: &Type, field_name: &str) -> Option<(u8, Type)> {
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

        // Try the flat SSA IR + 4-pass optimizing pipeline first.
        if let Some(mut ir_func) = crate::ir::lower::lower_function(self.graph, self.checked, fn_id)?
        {
            crate::ir::opt::optimize(&mut ir_func);
            let ra = crate::ir::regalloc::allocate_regs(&ir_func)?;
            let num_params: u8 = ir_func.params.iter().map(|(_, ty, _)| ty.slots().max(1)).sum();
            let mut emit_ctx = crate::ir::emit::EmitContext {
                code: &mut self.code,
                constants: &mut self.constants,
                const_map: &mut self.const_map,
                fn_vm_index: &self.fn_vm_index,
            };
            let max_stack = crate::ir::emit::emit_function(&mut emit_ctx, &ir_func, &ra)?;
            let vm_idx = self.fn_vm_index[&fn_id];
            self.functions[vm_idx] = FunctionMeta {
                entry_pc,
                num_params,
                max_stack_size: max_stack,
            };
            return Ok(());
        }
        if std::env::var_os("LUNARIA_NO_FALLBACK").is_some() {
            return Err(format!("unsupported construct in `{}` (IR fallback hit)", f.name));
        }

        let mut regs = RegAllocator::new();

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
        }

        for p in &f.params {
            let w = self.slot_width(&p.ty).max(1);
            regs.alloc_local(p.name.clone(), w)?;
        }
        let num_params = regs.reg_top();
        let ret_ty = f.ret.clone();

        let mut fn_cg = FnCodegen {
            cg: self,
            module: m,
            mod_id,
            regs,
            inline_arena: [false; 256],
            field_only: None,
            ret_ty,
            loops: Vec::new(),
        };

        fn_cg.emit_stmt(body)?;
        if fn_cg.cg.slot_width(&fn_cg.ret_ty) <= 1
            || !matches!(m.arena.get(body), AstNode::Block { stmts }
            if m.arena.slice(*stmts).last().is_some_and(|&id| matches!(m.arena.get(id), AstNode::Return { .. })))
        {
            fn_cg.ret_zero()?;
        }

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

pub(super) struct FnCodegen<'a, 'b> {
    pub(super) cg: &'b mut Codegen<'a>,
    pub(super) module: &'a LoadedModule,
    pub(super) mod_id: ModuleId,
    pub(super) regs: RegAllocator,
    pub(super) inline_arena: [bool; 256],
    field_only: Option<HashSet<Symbol>>,
    pub(super) ret_ty: Type,
    pub(super) loops: Vec<LoopContext>,
}

impl<'a, 'b> FnCodegen<'a, 'b> {
    pub(super) fn emit(&mut self, insn: Instruction) -> usize {
        let pc = self.cg.code.len();
        self.cg.code.push(insn);
        pc
    }

    pub(super) fn abc(&mut self, op: Opcode, a: u8, b: u8, c: u8) -> usize {
        self.emit(Instruction::abc(op, a, b, c))
    }

    pub(super) fn imm(&mut self, dst: u8, v: i16) -> usize {
        self.emit(Instruction::ad_signed(Opcode::LoadImm, dst, v))
    }

    pub(super) fn ad(&mut self, op: Opcode, a: u8, d: u16) -> usize {
        self.emit(Instruction::ad(op, a, d))
    }

    pub(super) fn with_temps<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let mark = self.regs.reg_top();
        let res = f(self);
        self.regs.free_temps_to(mark);
        res
    }

    pub(super) fn ret_zero(&mut self) -> Result<(), String> {
        let width = self.cg.slot_width(&self.ret_ty).max(1);
        let z = self.regs.alloc_range(width)?;
        self.emit_zero_range(z, width);
        for i in (1..width).rev() {
            self.abc(Opcode::CtxPush, z + i, 0, 0);
        }
        self.abc(Opcode::Ret, z, 0, 0);
        Ok(())
    }

    pub(super) fn current_pc(&self) -> usize {
        self.cg.code.len()
    }

    pub(super) fn emit_zero_range(&mut self, dst: u8, width: u8) {
        for i in 0..width {
            self.imm(dst + i, 0);
        }
    }

    pub(super) fn emit_mov_range(&mut self, dst: u8, src: u8, width: u8) {
        if dst > src && dst - src < width {
            for i in (0..width).rev() {
                self.abc(Opcode::Mov, dst + i, src + i, 0);
            }
            return;
        }
        if width == 2 && dst != src {
            self.abc(Opcode::Mov2, dst, src, 0);
            return;
        }
        for i in 0..width {
            if dst + i != src + i {
                self.abc(Opcode::Mov, dst + i, src + i, 0);
            }
        }
    }

    pub(super) fn emit_jmp_back(&mut self, target_pc: usize) {
        let off = (target_pc as isize - self.current_pc() as isize) as i32;
        self.emit(Instruction::e(Opcode::JmpBack, off));
    }

    pub(super) fn patch_jump_ad(
        &mut self,
        jmp_pc: usize,
        cond_reg: u8,
        target_pc: usize,
    ) -> Result<(), String> {
        let offset = i16::try_from(target_pc as isize - jmp_pc as isize)
            .map_err(|_| "branch exceeds signed 16-bit range")?;
        let cmp = self.cg.code[jmp_pc - 1];
        let branch = match cmp.opcode() {
            Some(Opcode::CmpEq) => Some(Opcode::JmpUnlessEq),
            Some(Opcode::CmpLtI64) => Some(Opcode::JmpUnlessLtI64),
            Some(Opcode::CmpLeI64) => Some(Opcode::JmpUnlessLeI64),
            _ => None,
        };
        if let Some(branch) = branch.filter(|_| cmp.a() == cond_reg) {
            self.cg.code[jmp_pc - 1] = Instruction::abc(branch, cmp.b(), cmp.c(), 0);
            self.cg.code[jmp_pc] = Instruction::ad_signed(Opcode::Nop, 0, offset);
        } else {
            self.cg.code[jmp_pc] = Instruction::ad_signed(Opcode::JmpIfNot, cond_reg, offset);
        }
        Ok(())
    }

    pub(super) fn patch_jump_e(&mut self, jmp_pc: usize, target_pc: usize) {
        let offset = (target_pc as isize - jmp_pc as isize) as i32;
        self.cg.code[jmp_pc] = Instruction::e(Opcode::Jmp, offset);
    }

    pub(super) fn finish_loop(
        &mut self,
        head_pc: usize,
        exit_jmp: usize,
        cond_reg: u8,
    ) -> Result<(), String> {
        let back_pc = self.current_pc();
        let after_pc = back_pc + 1;
        self.patch_jump_ad(exit_jmp, cond_reg, after_pc)?;
        let guard = self.cg.code[exit_jmp - 1];
        let load = self.cg.code[head_pc];
        let back = match guard.opcode() {
            Some(Opcode::JmpUnlessLtI64)
                if exit_jmp == head_pc + 2
                    && load.opcode() == Some(Opcode::LoadConst)
                    && guard.b() == load.a()
                    && guard.a() != load.a() =>
            {
                u8::try_from(load.d()).ok().map(|k| (Opcode::LoopIfLtI64Const, k))
            }
            Some(Opcode::JmpUnlessLtI64) if exit_jmp == head_pc + 1 => {
                Some((Opcode::LoopIfLtI64, guard.b()))
            }
            Some(Opcode::JmpUnlessLeI64) if exit_jmp == head_pc + 1 => {
                Some((Opcode::LoopIfLeI64, guard.b()))
            }
            _ => None,
        };
        // The back edge can read live registers and constants without replaying the guard.
        if let Some((op, rhs)) = back
            && guard.a() < self.regs.reg_top()
            && (op == Opcode::LoopIfLtI64Const || rhs < self.regs.reg_top())
            && let Ok(distance) = u8::try_from(back_pc - (exit_jmp + 1))
        {
            self.abc(op, guard.a(), rhs, distance);
        } else {
            self.emit_jmp_back(head_pc);
        }
        if let Some(lctx) = self.loops.pop() {
            for bp in lctx.break_patches {
                self.patch_jump_e(bp, after_pc);
            }
        }
        Ok(())
    }

    pub(super) fn emit_trailing_block(&mut self, dst: u8, block: AstId) -> Result<(), String> {
        self.abc(Opcode::CtxPush, dst, 0, 0);
        self.emit_stmt(block)?;
        self.with_temps(|this| -> Result<(), String> {
            let tmp = this.regs.alloc_temp()?;
            this.abc(Opcode::CtxPop, tmp, 0, 0);
            Ok(())
        })
    }

    pub(super) fn expr_type(&self, id: AstId) -> Type {
        self.cg.checked.expr_type(self.mod_id, id).cloned().unwrap_or(Type::I64)
    }

    pub(super) fn resolve_enum_tag(&self, ty: &Type, variant_name: &str) -> Option<u32> {
        if let Type::Enum(eid) = ty {
            self.cg
                .checked
                .get_enum(*eid)
                .and_then(|e| e.variants.iter().find(|v| v.name == variant_name))
                .map(|v| v.tag)
        } else {
            None
        }
    }

    fn is_inline_arena(&self, id: AstId) -> bool {
        matches!(self.module.arena.get(id), AstNode::Ident(_))
            && self.resolve_lvalue_reg(id).is_some_and(|reg| self.inline_arena[usize::from(reg)])
    }

    pub(super) fn field_only_local(&mut self, name: Symbol) -> bool {
        self.field_only
            .get_or_insert_with(|| {
                let nodes = &self.module.arena.nodes;
                let callees: HashSet<_> = nodes
                    .iter()
                    .filter_map(|node| match node {
                        AstNode::Call {
                            callee,
                            ..
                        } => Some(callee.index()),
                        _ => None,
                    })
                    .collect();
                let receivers: HashSet<_> = nodes
                    .iter()
                    .enumerate()
                    .filter_map(|(id, node)| match node {
                        AstNode::FieldAccess {
                            object,
                            ..
                        } if !callees.contains(&id) => Some(object.index()),
                        _ => None,
                    })
                    .collect();
                let mut field_only = HashSet::new();
                let mut escapes = HashSet::new();
                for (id, node) in nodes.iter().enumerate() {
                    if let AstNode::Ident(name) = node {
                        if receivers.contains(&id) {
                            field_only.insert(*name);
                        } else {
                            escapes.insert(*name);
                        }
                    }
                }
                field_only.retain(|name| !escapes.contains(name));
                field_only
            })
            .contains(&name)
    }

    pub(super) fn bind_local(&mut self, name: String, reg: u8, inline_arena: bool) {
        self.regs.bind_local(name, reg);
        self.inline_arena[usize::from(reg)] = inline_arena;
    }

    pub(super) fn emit_place(&mut self, id: AstId, writing: bool) -> Result<Place, String> {
        if let Some(reg) = self.resolve_lvalue_reg(id) {
            return Ok(Place::Slots(reg));
        }
        if let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(id)
        {
            let ty = self.expr_type(object);
            let name = self.module.interner.resolve(field);
            let (offset, _) = self
                .cg
                .field_slot_offset(&ty, name)
                .ok_or_else(|| format!("unsupported field `{name}` on `{ty}`"))?;
            let base = if matches!(ty, Type::RefStruct(_) | Type::ArenaStruct(_))
                && !self.is_inline_arena(object)
            {
                let reg = self.regs.alloc_temp()?;
                self.emit_expr_into(object, reg)?;
                Place::Memory {
                    object: reg,
                    offset: 0,
                    arena: matches!(ty, Type::ArenaStruct(_)),
                }
            } else {
                self.emit_place(object, writing)?
            };
            return Ok(base.field(offset));
        }
        if let AstNode::Index {
            object,
            index,
        } = *self.module.arena.get(id)
        {
            return self.emit_element_place(object, index);
        }
        if writing {
            return Err(format!("unsupported assignment target {:?}", self.module.arena.get(id)));
        }
        let reg = self.regs.alloc_range(self.cg.slot_width(&self.expr_type(id)).max(1))?;
        self.emit_expr_into(id, reg)?;
        Ok(Place::Slots(reg))
    }

    pub(super) fn load_place(&mut self, dst: u8, src: Place, width: u8) {
        match src {
            Place::Slots(reg) => self.emit_mov_range(dst, reg, width),
            Place::Element {
                object,
                index,
                offset,
                slice,
            } => {
                if !slice && width <= 2 && let Ok(ptr) = self.regs.alloc_temp() {
                    self.abc(Opcode::ElemAddr, ptr, object, index);
                    for i in 0..width {
                        self.abc(Opcode::LoadOff, dst + i, ptr, offset + i);
                    }
                    self.regs.free_temps_to(ptr);
                } else {
                    self.abc(Opcode::ArrayLoad, dst, object, index);
                    self.abc(Opcode::Nop, width, offset, u8::from(slice));
                }
            }
            Place::Memory {
                object,
                offset,
                arena,
            } => {
                let op = if arena {
                    Opcode::LoadArenaField
                } else {
                    Opcode::LoadField
                };
                for i in 0..width {
                    self.abc(op, dst + i, object, offset + i);
                }
            }
        }
    }

    pub(super) fn store_place(&mut self, dst: Place, src: u8, width: u8) {
        match dst {
            Place::Slots(reg) => self.emit_mov_range(reg, src, width),
            Place::Element {
                object,
                index,
                offset,
                slice,
            } => {
                if !slice && width <= 2 && let Ok(ptr) = self.regs.alloc_temp() {
                    self.abc(Opcode::ElemAddr, ptr, object, index);
                    for i in 0..width {
                        self.abc(Opcode::StoreOff, src + i, ptr, offset + i);
                    }
                    self.regs.free_temps_to(ptr);
                } else {
                    self.abc(Opcode::ArrayStore, src, object, index);
                    self.abc(Opcode::Nop, width, offset, u8::from(slice));
                }
            }
            Place::Memory {
                object,
                offset,
                arena,
            } => {
                let op = if arena {
                    Opcode::StoreArenaField
                } else {
                    Opcode::StoreField
                };
                for i in 0..width {
                    self.abc(op, src + i, object, offset + i);
                }
            }
        }
    }

    /// Resolves a chain of `Ident` / `FieldAccess` directly to a local register offset, if possible.
    pub(super) fn resolve_lvalue_reg(&self, expr_id: AstId) -> Option<u8> {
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
                if matches!(obj_ty, Type::RefStruct(_) | Type::ArenaStruct(_))
                    && !self.is_inline_arena(object)
                {
                    return None;
                }
                let fname = self.module.interner.resolve(field);
                let (off, _) = self.cg.field_slot_offset(&obj_ty, fname)?;
                Some(base + off)
            }
            _ => None,
        }
    }
}

pub(super) fn bin_arith_opc(op: BinOp, ty: &Type) -> Result<Opcode, String> {
    Ok(match (op, ty.is_float()) {
        (BinOp::Rem, false) if ty.is_unsigned_int() => Opcode::RemU64,
        (BinOp::Div, false) if ty.is_unsigned_int() => Opcode::DivU64,
        (BinOp::Shr, false) if ty.is_unsigned_int() => Opcode::ShrU64,
        (BinOp::Add, false) => Opcode::AddI64,
        (BinOp::Sub, false) => Opcode::SubI64,
        (BinOp::Mul, false) => Opcode::MulI64,
        (BinOp::Div, false) => Opcode::DivI64,
        (BinOp::Add, true) => Opcode::AddF64,
        (BinOp::Sub, true) => Opcode::SubF64,
        (BinOp::Mul, true) => Opcode::MulF64,
        (BinOp::Div, true) => Opcode::DivF64,
        (BinOp::Rem, false) => Opcode::RemI64,
        (BinOp::BitAnd, false) => Opcode::BitAnd,
        (BinOp::BitOr, false) => Opcode::BitOr,
        (BinOp::BitXor, false) => Opcode::BitXor,
        (BinOp::Shl, false) => Opcode::Shl,
        (BinOp::Shr, false) => Opcode::Shr,
        _ => return Err(format!("unsupported arithmetic operator {op:?} for these operands")),
    })
}
