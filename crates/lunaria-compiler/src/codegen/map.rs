//! Map entries share the collection storage and iteration instructions.

use lunaria_syntax::{AstId, AstNode, AstRange};
use lunaria_vm::{Instruction, Opcode};

use super::{FnCodegen, Place};
use crate::types::Type;

pub(super) fn is_fast_scalar_map(key: &Type, value: &Type) -> bool {
    key.is_int() && (value.is_int() || value.is_float() || *value == Type::Bool)
}

impl FnCodegen<'_, '_> {
    fn map_find(&mut self, object: u8, key: u8, ty: &Type) -> Result<u8, String> {
        if !ty.is_int() && !matches!(ty, Type::Str | Type::Bool) {
            return Err(format!("unsupported map key type `{ty}`"));
        }
        let index = self.regs.alloc_temp()?;
        self.abc(Opcode::MapFind, index, object, key);
        self.abc(Opcode::Nop, u8::from(*ty == Type::Str), 0, 0);
        Ok(index)
    }

    fn map_entry(&self, object: u8, index: u8, key: &Type) -> Place {
        Place::Element {
            object,
            index,
            offset: self.cg.slot_width(key),
            slice: false,
        }
    }

    fn emit_map_insert(
        &mut self,
        receiver: (Place, u8),
        entry: u8,
        key: &Type,
        value_width: u8,
    ) -> Result<(), String> {
        let (_, object) = receiver;
        let key_width = self.cg.slot_width(key);
        let index = self.map_find(object, entry, key)?;
        let missing = self.regs.alloc_temp()?;
        self.imm(missing, -1);
        self.abc(Opcode::CmpEq, missing, index, missing);
        let replace = self.emit(Instruction::ad_signed(Opcode::JmpIfNot, missing, 0));
        self.push_collection(receiver, entry, key_width + value_width)?;
        let done = self.emit(Instruction::e(Opcode::Jmp, 0));
        self.patch_jump_ad(replace, missing, self.current_pc())?;
        self.store_place(self.map_entry(object, index, key), entry + key_width, value_width);
        self.patch_jump_e(done, self.current_pc());
        Ok(())
    }

    pub(super) fn emit_map_literal(
        &mut self,
        id: AstId,
        entries: AstRange,
        dst: u8,
    ) -> Result<(), String> {
        let Type::Map(key, value) = self.expr_type(id) else {
            return Err("missing map type".into());
        };
        if is_fast_scalar_map(&key, &value) {
            return self.with_temps(|this| {
                let map = this.regs.alloc_temp()?;
                this.abc(Opcode::MapNew, map, 1, 0);
                let k_reg = this.regs.alloc_temp()?;
                let v_reg = this.regs.alloc_temp()?;
                for &id in this.module.arena.slice(entries) {
                    let AstNode::MapEntry { key: k, value: v } = *this.module.arena.get(id) else {
                        return Err("invalid map initializer".into());
                    };
                    this.emit_typed(k, k_reg, &key)?;
                    this.emit_typed(v, v_reg, &value)?;
                    this.abc(Opcode::MapInsert, map, k_reg, v_reg);
                }
                this.emit_mov_range(dst, map, 1);
                Ok(())
            });
        }
        let key_width = self.cg.slot_width(&key);
        let value_width = self.cg.slot_width(&value).max(1);
        let width = key_width.checked_add(value_width).ok_or("map entry exceeds 255 slots")?;
        self.with_temps(|this| {
            let array = this.regs.alloc_temp()?;
            this.abc(Opcode::ArrayNew, array, width, 0);
            let entry = this.regs.alloc_range(width)?;
            for &id in this.module.arena.slice(entries) {
                let AstNode::MapEntry {
                    key: k,
                    value: v,
                } = *this.module.arena.get(id)
                else {
                    return Err("invalid map initializer".into());
                };
                this.emit_typed(k, entry, &key)?;
                this.emit_typed(v, entry + key_width, &value)?;
                this.with_temps(|this| {
                    this.emit_map_insert((Place::Slots(array), array), entry, &key, value_width)
                })?;
            }
            this.emit_mov_range(dst, array, 1);
            Ok(())
        })
    }

    pub(super) fn emit_map_index(&mut self, object: AstId, index: AstId) -> Result<Place, String> {
        let Type::Map(key, _) = self.expr_type(object) else {
            return Err("missing map type".into());
        };
        let map = self.regs.alloc_temp()?;
        self.emit_expr_into(object, map)?;
        let k = self.regs.alloc_range(self.cg.slot_width(&key).max(1))?;
        self.emit_typed(index, k, &key)?;
        let index = self.map_find(map, k, &key)?;
        Ok(self.map_entry(map, index, &key))
    }

    pub(super) fn emit_map_assignment(
        &mut self,
        target: AstId,
        rhs: AstId,
    ) -> Result<bool, String> {
        let AstNode::Index {
            object,
            index,
        } = *self.module.arena.get(target)
        else {
            return Ok(false);
        };
        let Type::Map(key, value) = self.expr_type(object) else {
            return Ok(false);
        };
        if is_fast_scalar_map(&key, &value) {
            let map = self.regs.alloc_temp()?;
            self.emit_expr_into(object, map)?;
            let k_reg = self.regs.alloc_temp()?;
            let v_reg = self.regs.alloc_temp()?;
            self.emit_typed(index, k_reg, &key)?;
            self.emit_typed(rhs, v_reg, &value)?;
            self.abc(Opcode::MapInsert, map, k_reg, v_reg);
            return Ok(true);
        }
        let key_width = self.cg.slot_width(&key);
        let value_width = self.cg.slot_width(&value).max(1);
        let width = key_width.checked_add(value_width).ok_or("map entry exceeds 255 slots")?;
        let receiver = self.collection_receiver(object)?;
        let entry = self.regs.alloc_range(width)?;
        self.emit_typed(index, entry, &key)?;
        self.emit_typed(rhs, entry + key_width, &value)?;
        self.emit_map_insert(receiver, entry, &key, value_width)?;
        Ok(true)
    }

    pub(super) fn emit_map_call(
        &mut self,
        callee: AstId,
        args: AstRange,
        dst: u8,
    ) -> Result<bool, String> {
        let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(callee)
        else {
            return Ok(false);
        };
        let Type::Map(_, value) = self.expr_type(object) else {
            return Ok(false);
        };
        if self.module.interner.resolve(field) != "get" {
            return Ok(false);
        }
        let [arg] = self.module.arena.slice(args) else {
            return Err("get requires one argument".into());
        };
        let AstNode::CallArg {
            value: key,
            ..
        } = *self.module.arena.get(*arg)
        else {
            return Err("invalid map key".into());
        };
        self.with_temps(|this| {
            let place = this.emit_map_index(object, key)?;
            let Place::Element {
                index,
                ..
            } = place
            else {
                unreachable!()
            };
            let width = this.cg.slot_width(&value).max(1);
            let missing = this.regs.alloc_temp()?;
            this.imm(missing, -1);
            this.abc(Opcode::CmpEq, missing, index, missing);
            this.emit_zero_range(dst, width + 1);
            let done = this.emit(Instruction::ad_signed(Opcode::JmpIf, missing, 0));
            this.imm(dst, 1);
            this.load_place(dst + 1, place, width);
            let delta = i16::try_from(this.current_pc() - done)
                .map_err(|_| "map get branch is too long")?;
            this.cg.code[done] = Instruction::ad_signed(Opcode::JmpIf, missing, delta);
            Ok(true)
        })
    }
}
