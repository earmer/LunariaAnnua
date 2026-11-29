//! Encapsulated `?T` optional slot layout and construction/unpacking primitives.
//!
//! Layout invariant (single source of truth):
//! - Slot `0`: tag (`0` = `nil` / `None`, `1` = `Some`)
//! - Slots `1 .. 1 + payload_slots`: payload slots of `T` (zero-filled when `None`).

use super::{LoweredVal, Lowerer};
use crate::ir::{BlockId, CmpOp, InstOp, IrType, ValId};
use crate::types::Type;

pub(super) struct OptVal {
    pub(super) tag: ValId,
    pub(super) payload: Vec<ValId>,
    pub(super) inner_ty: Type,
}

impl OptVal {
    pub(super) const PAYLOAD_OFFSET: u8 = 1;

    /// Total number of register/memory slots occupied by `?T` given `T`'s slot width.
    ///
    /// The single implementation of the tag-plus-payload rule; every layout site
    /// (`slots_of`, parameter binding, struct limits) goes through it.
    pub(super) fn total_slots(payload_slots: usize) -> usize {
        payload_slots.max(1) + usize::from(Self::PAYLOAD_OFFSET)
    }

    /// Flattens `[tag, payload...]` into a raw slot vector.
    pub(super) fn into_slots(self) -> Vec<ValId> {
        let mut slots = Vec::with_capacity(1 + self.payload.len());
        slots.push(self.tag);
        slots.extend(self.payload);
        slots
    }

    /// Packs `OptVal` into a `LoweredVal` of type `Type::Optional(inner_ty)`.
    pub(super) fn into_lowered(self) -> LoweredVal {
        let ty = Type::Optional(Box::new(self.inner_ty.clone()));
        LoweredVal::multi(self.into_slots(), ty)
    }

    /// Unpacks a `LoweredVal` of type `Type::Optional(inner)` into `(tag, payload_val)`.
    ///
    /// A failure here is a lowering bug, not a user error, so it surfaces as an internal
    /// `Err` instead of degrading into `Ok(None)` / "unsupported construct".
    pub(super) fn unpack(val: LoweredVal) -> Result<(ValId, LoweredVal), String> {
        let Type::Optional(inner) = val.ty else {
            return Err(format!("optional operation on non-optional type `{}`", val.ty));
        };
        let Some((&tag, payload)) = val.slots.split_first() else {
            return Err("optional value has no tag slot".to_string());
        };
        Ok((tag, LoweredVal::multi(payload.to_vec(), *inner)))
    }
}

impl<'a> Lowerer<'a> {
    /// Emits a `None` (`nil`) optional value of type `?inner_ty` in `self.cur_bb`.
    pub(super) fn opt_none(&mut self, inner_ty: &Type) -> LoweredVal {
        self.opt_none_in(self.cur_bb, inner_ty).into_lowered()
    }

    /// Emits a `None` (`nil`) optional value of type `?inner_ty` in block `bb`.
    pub(super) fn opt_none_in(&mut self, bb: BlockId, inner_ty: &Type) -> OptVal {
        let payload_w = self.type_slots(inner_ty).max(1) as usize;
        let tag = self.func.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        let payload = (0..payload_w)
            .map(|_| self.func.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap())
            .collect();
        OptVal {
            tag,
            payload,
            inner_ty: inner_ty.clone(),
        }
    }

    /// Wraps `payload` (of type `inner_ty`) into a `Some` optional value of type `?inner_ty`
    /// in `self.cur_bb`.
    pub(super) fn opt_some(&mut self, payload: LoweredVal, inner_ty: &Type) -> LoweredVal {
        self.opt_some_in(self.cur_bb, payload.slots, inner_ty).into_lowered()
    }

    /// Wraps raw `payload` slots into a `Some` optional value of type `?inner_ty` in block `bb`.
    pub(super) fn opt_some_in(
        &mut self,
        bb: BlockId,
        payload: Vec<ValId>,
        inner_ty: &Type,
    ) -> OptVal {
        let tag = self.func.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(1)).1.unwrap();
        OptVal {
            tag,
            payload,
            inner_ty: inner_ty.clone(),
        }
    }

    /// Emits `tag == 0` (when `expect_none`) or `tag != 0` (otherwise) for `?T`.
    pub(super) fn opt_test_nil(
        &mut self,
        opt: LoweredVal,
        expect_none: bool,
    ) -> Result<ValId, String> {
        let (tag, _) = OptVal::unpack(opt)?;
        let zero = self.emit_const_i64(0);
        let op = if expect_none {
            CmpOp::Eq
        } else {
            CmpOp::Ne
        };
        self.func
            .push_inst(
                self.cur_bb,
                Some(IrType::Bool),
                InstOp::Cmp {
                    op,
                    lhs: tag,
                    rhs: zero,
                },
            )
            .1
            .ok_or_else(|| "optional nil test produced no value".to_string())
    }

    /// Computes `(arc_mask, str_mask)` for `?inner_ty` by shifting `inner_ty`'s masks by
    /// `OptVal::PAYLOAD_OFFSET`.
    pub(super) fn opt_drop_masks(&self, inner_ty: &Type) -> Result<(u64, u64), String> {
        let (am, sm) = self.type_drop_masks(inner_ty)?;
        Self::shift_drop_masks(am, sm, u32::from(OptVal::PAYLOAD_OFFSET))
            .ok_or_else(|| "optional ARC/str payload exceeds 64-slot drop mask limit".into())
    }
}
