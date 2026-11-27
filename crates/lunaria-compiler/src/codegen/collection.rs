//! Dynamic arrays and borrowed slice views.

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp, Symbol};
use lunaria_vm::{Instruction, Opcode};

use super::{FnCodegen, LoopContext, Place};
use crate::types::Type;

fn collection(ty: Type) -> Result<(Type, bool), String> {
    match ty {
        Type::DynArray(elem) => Ok((*elem, false)),
        Type::Slice(elem) => Ok((*elem, true)),
        _ => Err(format!("unsupported collection type `{ty}`")),
    }
}

impl FnCodegen<'_, '_> {
    fn emit_array_operand(&mut self, id: AstId, slice: bool) -> Result<u8, String> {
        let reg = self.regs.alloc_range(1 + u8::from(slice))?;
        self.emit_expr_into(id, reg)?;
        Ok(reg)
    }

    fn emit_index_operand(&mut self, id: AstId, reg: u8) -> Result<(), String> {
        if !self.expr_type(id).is_int() {
            return Err("array indices and slice endpoints must be integers".into());
        }
        self.emit_expr_into(id, reg)
    }

    pub(super) fn emit_array_literal(
        &mut self,
        id: AstId,
        elems: AstRange,
        dst: u8,
    ) -> Result<(), String> {
        let (elem, slice) = collection(self.expr_type(id))?;
        let width = self.cg.slot_width(&elem).max(1);
        self.with_temps(|this| {
            let array = this.regs.alloc_temp()?;
            this.abc(Opcode::ArrayNew, array, width, 0);
            let value = this.regs.alloc_range(width)?;
            for &id in this.module.arena.slice(elems) {
                this.emit_typed(id, value, &elem)?;
                this.abc(Opcode::ArrayPush, array, value, width);
            }
            if slice {
                this.abc(Opcode::ArraySlice, dst, array, 0);
                this.abc(Opcode::Nop, 4, 0, 0);
            } else {
                this.emit_mov_range(dst, array, 1);
            }
            Ok(())
        })
    }

    pub(super) fn emit_element_place(
        &mut self,
        object: AstId,
        index: AstId,
    ) -> Result<Place, String> {
        if matches!(self.expr_type(object), Type::Map(_, _)) {
            return self.emit_map_index(object, index);
        }
        let (_, slice) = collection(self.expr_type(object))?;
        let object = self.emit_array_operand(object, slice)?;
        let idx = self.regs.alloc_temp()?;
        self.emit_index_operand(index, idx)?;
        Ok(Place::Element {
            object,
            index: idx,
            offset: 0,
            slice,
        })
    }

    pub(super) fn emit_index(
        &mut self,
        id: AstId,
        object: AstId,
        index: AstId,
        dst: u8,
    ) -> Result<(), String> {
        self.with_temps(|this| {
            let flags = match *this.module.arena.get(index) {
                AstNode::FullRange => 4,
                AstNode::Binary {
                    op: BinOp::Range,
                    ..
                } => 0,
                AstNode::Binary {
                    op: BinOp::RangeInclusive,
                    ..
                } => 2,
                _ => {
                    if let Type::Map(key_ty, val_ty) = this.expr_type(object)
                        && super::map::is_fast_scalar_map(&key_ty, &val_ty)
                    {
                        let map = this.regs.alloc_temp()?;
                        this.emit_expr_into(object, map)?;
                        let k_reg = this.regs.alloc_temp()?;
                        this.emit_typed(index, k_reg, &key_ty)?;
                        let pair = this.regs.alloc_range(2)?;
                        this.abc(Opcode::MapGet, pair, map, k_reg);
                        this.emit_mov_range(dst, pair, 1);
                        return Ok(());
                    }
                    let place = this.emit_element_place(object, index)?;
                    this.load_place(dst, place, this.cg.slot_width(&this.expr_type(id)).max(1));
                    return Ok(());
                }
            };
            let (_, slice) = collection(this.expr_type(object))?;
            let reg = this.emit_array_operand(object, slice)?;
            let mut bounds = 0;
            if let AstNode::Binary {
                lhs,
                rhs,
                ..
            } = *this.module.arena.get(index)
            {
                bounds = this.regs.alloc_range(2)?;
                this.emit_index_operand(lhs, bounds)?;
                this.emit_index_operand(rhs, bounds + 1)?;
            }
            this.abc(Opcode::ArraySlice, dst, reg, bounds);
            this.abc(Opcode::Nop, flags | u8::from(slice), 0, 0);
            Ok(())
        })
    }

    pub(super) fn emit_array_len(&mut self, object: AstId, dst: u8) -> Result<(), String> {
        self.with_temps(|this| {
            let slice = match this.expr_type(object) {
                Type::DynArray(_) | Type::Map(_, _) => false,
                Type::Slice(_) => true,
                ty => return Err(format!("unsupported collection type `{ty}`")),
            };
            let object = this.emit_array_operand(object, slice)?;
            this.abc(Opcode::ArrayLen, dst, object, u8::from(slice));
            Ok(())
        })
    }

    // Push may create the backing object for a default-initialized handle.
    pub(super) fn collection_receiver(&mut self, id: AstId) -> Result<(Place, u8), String> {
        let place = self.emit_place(id, false)?;
        let array = self.regs.alloc_temp()?;
        self.load_place(array, place, 1);
        Ok((place, array))
    }

    pub(super) fn push_collection(
        &mut self,
        receiver: (Place, u8),
        src: u8,
        width: u8,
    ) -> Result<(), String> {
        let (place, array) = receiver;
        let original = self.regs.alloc_temp()?;
        self.emit_mov_range(original, array, 1);
        self.abc(Opcode::ArrayPush, array, src, width);
        let existing = self.emit(Instruction::ad_signed(Opcode::JmpIf, original, 0));
        self.store_place(place, array, 1);
        let delta =
            i16::try_from(self.current_pc() - existing).map_err(|_| "push branch is too long")?;
        self.cg.code[existing] = Instruction::ad_signed(Opcode::JmpIf, original, delta);
        Ok(())
    }

    pub(super) fn emit_collection_call(
        &mut self,
        callee: AstId,
        args: AstRange,
        dst: u8,
    ) -> Result<bool, String> {
        let object_and_field = match *self.module.arena.get(callee) {
            AstNode::Ident(name) if self.module.interner.resolve(name) == "len" => {
                let [arg] = self.module.arena.slice(args) else {
                    return Err("len requires one argument".into());
                };
                let AstNode::CallArg {
                    value,
                    ..
                } = *self.module.arena.get(*arg)
                else {
                    return Err("invalid len argument".into());
                };
                self.emit_array_len(value, dst)?;
                return Ok(true);
            }
            AstNode::FieldAccess {
                object,
                field,
            } => (object, field),
            _ => return Ok(false),
        };
        let (object, field) = object_and_field;
        let ty = self.expr_type(object);
        match (self.module.interner.resolve(field), ty) {
            ("len", Type::DynArray(_) | Type::Slice(_) | Type::Map(_, _)) if args.is_empty() => {
                self.emit_array_len(object, dst)?;
                Ok(true)
            }
            ("push", Type::DynArray(elem)) => self.with_temps(|this| {
                let [arg] = this.module.arena.slice(args) else {
                    return Err("push requires one argument".into());
                };
                let AstNode::CallArg {
                    value,
                    ..
                } = *this.module.arena.get(*arg)
                else {
                    return Err("invalid push argument".into());
                };
                let receiver = this.collection_receiver(object)?;
                let width = this.cg.slot_width(&elem).max(1);
                let src = this.regs.alloc_range(width)?;
                this.emit_typed(value, src, &elem)?;
                this.push_collection(receiver, src, width)?;
                this.imm(dst, 0);
                Ok(true)
            }),
            _ => Ok(false),
        }
    }

    pub(super) fn emit_array_for(
        &mut self,
        binding: Symbol,
        index: Option<Symbol>,
        iter: AstId,
        body: AstId,
    ) -> Result<(), String> {
        let ty = self.expr_type(iter);
        let (elem, slice, map_key) = match ty {
            Type::Map(key, elem) => (*elem, false, Some(*key)),
            ty => {
                let (elem, slice) = collection(ty)?;
                (elem, slice, None)
            }
        };
        let scope = self.regs.enter_scope();
        let array = self.emit_array_operand(iter, slice)?;
        let idx = self.regs.alloc_temp()?;
        let len = self.regs.alloc_temp()?;
        let cond = self.regs.alloc_temp()?;
        let width = self.cg.slot_width(&elem).max(1);
        let dst = self.regs.alloc_range(width)?;
        self.bind_local(self.module.interner.resolve(binding).to_string(), dst, false);
        let key_width = map_key.as_ref().map_or(0, |k| self.cg.slot_width(k));
        let mut index_copy = None;
        if let Some(name) = index {
            let reg = self.regs.alloc_range(key_width.max(1))?;
            self.bind_local(self.module.interner.resolve(name).to_string(), reg, false);
            index_copy = Some(reg);
        }
        self.imm(idx, 0);
        self.abc(Opcode::ArrayLen, len, array, u8::from(slice));
        let head_pc = self.current_pc();
        self.abc(Opcode::CmpLtI64, cond, idx, len);
        let exit = self.emit(Instruction::ad_signed(Opcode::JmpIfNot, cond, 0));
        let place = Place::Element {
            object: array,
            index: idx,
            offset: 0,
            slice,
        };
        self.load_place(dst, place.field(key_width), width);
        if let Some(reg) = index_copy {
            if map_key.is_some() {
                self.load_place(reg, place, key_width);
            } else {
                self.emit_mov_range(reg, idx, 1);
            }
        }
        self.loops.push(LoopContext {
            head_pc,
            break_patches: Vec::new(),
            continues: Some(Vec::new()),
        });
        self.emit_stmt(body)?;
        self.patch_for_continues();
        self.abc(Opcode::AddI64Imm, idx, idx, 1);
        self.finish_loop(head_pc, exit, cond)?;
        self.regs.free_local_regs(scope);
        Ok(())
    }
}
