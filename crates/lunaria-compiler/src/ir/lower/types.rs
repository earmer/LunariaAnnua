//! Type layout, slot width, ARC/string drop masks, and default value emission.
//!
//! Leaf cluster in the `ir::lower` dependency graph: zero dependency on statement
//! or expression lowering.

use super::Lowerer;
use super::opt_val::OptVal;
use crate::checker::CheckedProgram;
use crate::ir::{InstOp, IrType, ValId};
use crate::types::{ModuleId, Type, TypeDefId};

/// Canonical slot width of a lowered value.
///
/// The single source of truth for every layout decision: `lower_type`, `Lowerer::type_slots`,
/// parameter binding, and the 255-slot struct limit all read this.
pub(super) fn slots_of(checked: &CheckedProgram, ty: &Type) -> Option<usize> {
    fn width(checked: &CheckedProgram, ty: &Type, depth: usize) -> Option<usize> {
        if depth > 64 {
            return None;
        }
        Some(match ty {
            Type::Unit => 0,
            Type::Str | Type::Slice(_) => 2,
            Type::Optional(inner) => OptVal::total_slots(width(checked, inner, depth + 1)?),
            Type::Struct(id) => {
                let s = checked.get_struct(*id)?;
                let total = s.fields.iter().try_fold(0usize, |acc, f| {
                    Some(acc.saturating_add(width(checked, &f.ty, depth + 1)?.max(1)))
                })?;
                total.max(1)
            }
            _ => 1,
        })
    }
    width(checked, ty, 0)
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
        Type::Optional(_) => Some(IrType::Struct {
            def: TypeDefId {
                module: ModuleId(0),
                index: usize::MAX - 1,
            },
            slots: u8::try_from(slots_of(checked, ty)?).ok()?,
        }),
        Type::Slice(_) | Type::Str => Some(IrType::Struct {
            def: TypeDefId {
                module: ModuleId(0),
                index: usize::MAX,
            },
            slots: 2,
        }),
        Type::Struct(id) => {
            let total = slots_of(checked, ty)?;
            if total > 255 {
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
        slots_of(self.checked, ty).unwrap_or(1).min(usize::from(u8::MAX)) as u8
    }

    /// Flattens a lowered value type into exact per-slot [`IrType`]s so multi-slot
    /// `ArrayLoad` destinations and merge block parameters preserve `ArcHandle`/`StrLo`/`StrHi`.
    pub(super) fn slot_ir_types(&self, ty: &Type) -> Vec<IrType> {
        match ty {
            Type::Str => vec![IrType::StrLo, IrType::StrHi],
            Type::Slice(_) => vec![IrType::ArcHandle, IrType::I64],
            Type::Struct(id) => {
                let Some(s) = self.checked.get_struct(*id) else {
                    return vec![IrType::I64];
                };
                let mut out = Vec::new();
                for f in &s.fields {
                    out.extend(self.slot_ir_types(&f.ty));
                }
                if out.is_empty() {
                    out.push(IrType::I64);
                }
                out
            }
            _ => {
                let w = usize::from(self.type_slots(ty).max(1));
                if w == 1 {
                    vec![lower_type(self.checked, ty).unwrap_or(IrType::I64)]
                } else {
                    vec![IrType::I64; w]
                }
            }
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
            Type::Optional(inner) => self.opt_drop_masks(inner),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::{FieldInfo, StructInfo};
    use crate::types::StructKind;
    use lunaria_syntax::Span;

    fn struct_program() -> (CheckedProgram, TypeDefId) {
        let id = TypeDefId {
            module: ModuleId(0),
            index: 0,
        };
        let mut checked = CheckedProgram::default();
        checked.structs.push(StructInfo {
            id,
            name: "S".to_string(),
            kind: StructKind::Value,
            is_pub: true,
            fields: vec![
                FieldInfo {
                    name: "a".to_string(),
                    is_pub: true,
                    ty: Type::I64,
                    span: Span::default(),
                },
                FieldInfo {
                    name: "b".to_string(),
                    is_pub: true,
                    ty: Type::Optional(Box::new(Type::Unit)),
                    span: Span::default(),
                },
            ],
            span: Span::default(),
        });
        checked.struct_map.insert(id, 0);
        (checked, id)
    }

    #[test]
    fn slots_of_agrees_with_lower_type_for_optionals() {
        let checked = CheckedProgram::default();
        let cases = [
            (Type::Optional(Box::new(Type::I64)), 2usize),
            (Type::Optional(Box::new(Type::Optional(Box::new(Type::I64)))), 3),
            (Type::Optional(Box::new(Type::Str)), 3),
            (Type::Optional(Box::new(Type::Unit)), 2),
            (Type::Optional(Box::new(Type::Optional(Box::new(Type::Unit)))), 3),
            (Type::Str, 2),
            (Type::I64, 1),
        ];
        for (ty, want) in cases {
            assert_eq!(slots_of(&checked, &ty), Some(want), "slots_of({ty:?})");
            assert_eq!(
                usize::from(lower_type(&checked, &ty).expect("lower_type").slots()),
                want,
                "lower_type({ty:?})"
            );
        }
    }

    #[test]
    fn slots_of_matches_struct_field_sum() {
        let (checked, id) = struct_program();
        let ty = Type::Struct(id);
        let field_sum: usize = checked
            .get_struct(id)
            .expect("struct")
            .fields
            .iter()
            .map(|f| slots_of(&checked, &f.ty).expect("field width").max(1))
            .sum();
        assert_eq!(slots_of(&checked, &ty), Some(field_sum));
        assert_eq!(field_sum, 3);
        assert_eq!(usize::from(lower_type(&checked, &ty).expect("lower_type").slots()), field_sum);
    }
}
