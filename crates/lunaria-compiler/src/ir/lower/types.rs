//! Type layout, slot width, ARC/string drop masks, and default value emission.
//!
//! Leaf cluster in the `ir::lower` dependency graph: zero dependency on statement
//! or expression lowering.

use super::Lowerer;
use crate::checker::CheckedProgram;
use crate::ir::{InstOp, IrType, ValId};
use crate::types::{ModuleId, Type, TypeDefId};

pub(super) fn struct_total_slots(checked: &CheckedProgram, id: TypeDefId, depth: usize) -> usize {
    if depth > 64 {
        return usize::MAX;
    }
    let Some(s) = checked.get_struct(id) else {
        return 1;
    };
    let mut total: usize = 0;
    for f in &s.fields {
        let w = match &f.ty {
            Type::Struct(fid) => struct_total_slots(checked, *fid, depth + 1),
            Type::Slice(_) | Type::Str => 2,
            Type::Optional(inner) => match inner.as_ref() {
                Type::Struct(fid) => struct_total_slots(checked, *fid, depth + 1).saturating_add(1),
                Type::Slice(_) | Type::Str => 3,
                _ => 2,
            },
            _ => 1,
        };
        total = total.saturating_add(w.max(1));
    }
    total
}

pub(super) fn lower_type(checked: &CheckedProgram, ty: &Type) -> Option<IrType> {
    match ty {
        Type::Unit => Some(IrType::Unit),
        Type::Bool => Some(IrType::Bool),
        Type::I32
        | Type::I64
        | Type::Enum(_)
        | Type::Result(_)
        | Type::Fn {
            ..
        }
        | Type::Weak(_)
        | Type::Interface(_)
        | Type::BuiltinNamed(_)
        | Type::Unknown => Some(IrType::I64),
        Type::U8 | Type::U64 | Type::Rid => Some(IrType::U64),
        Type::F32 | Type::F64 => Some(IrType::F64),
        Type::DynArray(_) | Type::RefStruct(_) | Type::Map(_, _) => Some(IrType::ArcHandle),
        Type::ArenaStruct(_) => Some(IrType::ArenaPtr),
        Type::Optional(inner) => {
            let w = lower_type(checked, inner)?.slots().max(1).saturating_add(1);
            Some(IrType::Struct {
                def: TypeDefId {
                    module: ModuleId(0),
                    index: usize::MAX - 1,
                },
                slots: w,
            })
        }
        Type::Slice(_) | Type::Str => Some(IrType::Struct {
            def: TypeDefId {
                module: ModuleId(0),
                index: usize::MAX,
            },
            slots: 2,
        }),
        Type::Struct(id) => {
            let s = checked.get_struct(*id)?;
            let mut total: usize = 0;
            for f in &s.fields {
                total += usize::from(lower_type(checked, &f.ty)?.slots().max(1));
            }
            if total == 0 || total > 255 {
                return None;
            }
            Some(IrType::Struct {
                def: *id,
                slots: total as u8,
            })
        }
        _ => None,
    }
}

impl<'a> Lowerer<'a> {
    pub(super) fn type_slots(&self, ty: &Type) -> u8 {
        match ty {
            Type::Unit => 0,
            Type::Slice(_) | Type::Str => 2,
            Type::Optional(inner) => self.type_slots(inner).max(1).saturating_add(1),
            Type::Struct(id) => self
                .checked
                .get_struct(*id)
                .map(|s| {
                    s.fields
                        .iter()
                        .fold(0u8, |acc, f| acc.saturating_add(self.type_slots(&f.ty).max(1)))
                        .max(1)
                })
                .unwrap_or(1),
            _ => 1,
        }
    }

    pub(super) fn shift_drop_masks(arc: u64, str_: u64, shift: u32) -> Option<(u64, u64)> {
        let fits = |m: u64| m == 0 || (shift < 64 && (64 - m.leading_zeros()) + shift <= 64);
        (fits(arc) && fits(str_))
            .then(|| (arc.checked_shl(shift).unwrap_or(0), str_.checked_shl(shift).unwrap_or(0)))
    }

    pub(super) fn type_drop_masks(&self, ty: &Type) -> Result<(u64, u64), String> {
        match ty {
            Type::DynArray(_) | Type::Map(..) | Type::RefStruct(_) | Type::Slice(_) => Ok((1, 0)),
            Type::Str => Ok((0, 1)),
            Type::Struct(id) => self.struct_drop_masks(*id),
            Type::Optional(inner) => {
                let (am, sm) = self.type_drop_masks(inner)?;
                Self::shift_drop_masks(am, sm, 1).ok_or_else(|| {
                    "optional ARC/str payload exceeds 64-slot drop mask limit".into()
                })
            }
            _ => Ok((0, 0)),
        }
    }

    pub(super) fn struct_drop_masks(&self, id: TypeDefId) -> Result<(u64, u64), String> {
        let Some(s) = self.checked.get_struct(id) else {
            return Ok((0, 0));
        };
        let (mut arc_mask, mut str_mask, mut off) = (0u64, 0u64, 0u32);
        for f in &s.fields {
            let (fam, fsm) = self.type_drop_masks(&f.ty)?;
            let (sam, ssm) = Self::shift_drop_masks(fam, fsm, off).ok_or_else(|| {
                format!(
                    "struct `{}` ARC/str field `{}` exceeds 64-slot drop mask limit",
                    s.name, f.name
                )
            })?;
            arc_mask |= sam;
            str_mask |= ssm;
            off += u32::from(self.type_slots(&f.ty).max(1));
        }
        Ok((arc_mask, str_mask))
    }

    pub(super) fn has_eager_default(&self, ty: &Type) -> bool {
        match ty {
            Type::DynArray(_) | Type::Map(..) => true,
            Type::Struct(id) => self
                .checked
                .get_struct(*id)
                .is_some_and(|s| s.fields.iter().any(|f| self.has_eager_default(&f.ty))),
            _ => false,
        }
    }

    pub(super) fn field_offset(&self, ty: &Type, name: &str) -> Option<(u8, u8)> {
        let id = match ty {
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => *id,
            _ => return None,
        };
        let s = self.checked.get_struct(id)?;
        let mut total = 0u8;
        let mut found = None;
        for f in &s.fields {
            if f.name == name {
                found = Some(total);
            }
            total = total.saturating_add(self.type_slots(&f.ty).max(1));
        }
        found.map(|off| (off, total.max(1)))
    }

    pub(super) fn emit_default_vals(&mut self, ty: &Type) -> Result<Vec<ValId>, String> {
        match ty {
            Type::DynArray(elem) => {
                let elem_slots =
                    lower_type(self.checked, elem).map(|t| t.slots().max(1)).unwrap_or(1);
                let (arc_mask, str_mask) = self.type_drop_masks(elem)?;
                let arr = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(IrType::ArcHandle),
                        InstOp::ArrayNew {
                            elem_slots,
                            arc_mask,
                            str_mask,
                        },
                    )
                    .1
                    .unwrap();
                Ok(vec![arr])
            }
            Type::Map(k, v) => Ok(vec![self.emit_new_map(k, v)?]),
            Type::Struct(id) => {
                let Some(s) = self.checked.get_struct(*id) else {
                    return Ok(vec![self.emit_const_i64(0)]);
                };
                let field_tys: Vec<Type> = s.fields.iter().map(|f| f.ty.clone()).collect();
                let mut out = Vec::new();
                for fty in field_tys {
                    out.extend(self.emit_default_vals(&fty)?);
                }
                Ok(out)
            }
            _ => {
                let w = self.type_slots(ty).max(1) as usize;
                Ok((0..w).map(|_| self.emit_const_i64(0)).collect())
            }
        }
    }
}
