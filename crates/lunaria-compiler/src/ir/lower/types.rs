//! Semantic type mapping, struct table construction, and default value emission.

use super::Lowerer;
use crate::checker::CheckedProgram;
use crate::ir::ValId;
use crate::ir::sem::{SemOp, SemStructDef, SemStructTable, SemType};
use crate::types::{Type, TypeDefId};

/// Maps a compiler [`Type`] to its [`SemType`] representation (`None` for unlowerable types).
pub(super) fn lower_type(ty: &Type) -> Option<SemType> {
    match ty {
        Type::Unit => Some(SemType::Unit),
        Type::Bool => Some(SemType::Bool),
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
        | Type::Unknown => Some(SemType::I64),
        Type::U8 | Type::U64 | Type::Rid => Some(SemType::U64),
        Type::F32 | Type::F64 => Some(SemType::F64),
        Type::Str => Some(SemType::Str),
        Type::DynArray(elem) => Some(SemType::DynArray(Box::new(lower_type(elem)?))),
        Type::Slice(elem) => Some(SemType::Slice(Box::new(lower_type(elem)?))),
        Type::Map(k, v) => Some(SemType::Map {
            key: Box::new(lower_type(k)?),
            val: Box::new(lower_type(v)?),
        }),
        Type::Struct(id) => Some(SemType::Struct(*id)),
        Type::RefStruct(id) => Some(SemType::RefStruct(*id)),
        Type::ArenaStruct(id) => Some(SemType::ArenaStruct(*id)),
        Type::Optional(inner) => Some(SemType::Optional(Box::new(lower_type(inner)?))),
        Type::Module(_) | Type::Error => None,
    }
}

/// Builds the [`SemStructTable`] for all structs in `checked`.
///
/// `lower_type` maps `Struct`/`RefStruct`/`ArenaStruct` by `TypeDefId` without recursing,
/// so self-referential `RefStruct`/`ArenaStruct` definitions are handled directly.
pub fn build_struct_table(checked: &CheckedProgram) -> SemStructTable {
    let mut table = SemStructTable::new();
    for (&id, &idx) in &checked.struct_map {
        let s = &checked.structs[idx];
        let fields = s.fields.iter().map(|f| lower_type(&f.ty).unwrap_or(SemType::I64)).collect();
        table.insert(
            id,
            SemStructDef {
                fields,
                kind: s.kind,
            },
        );
    }
    table
}

impl<'a> Lowerer<'a> {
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

    pub(super) fn field_index(&self, ty: &Type, name: &str) -> Option<(TypeDefId, usize)> {
        let id = match ty {
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => *id,
            _ => return None,
        };
        let s = self.checked.get_struct(id)?;
        let idx = s.fields.iter().position(|f| f.name == name)?;
        Some((id, idx))
    }

    /// Emits a default value of `ty` (`None` for `Type::Unit`), or a `SemType::Unit` value when
    /// `materialize_unit` is needed (e.g. struct fields or `OptSome`).
    pub(super) fn emit_default_val(&mut self, ty: &Type) -> Result<Option<ValId>, String> {
        if *ty == Type::Unit {
            return Ok(None);
        }
        Ok(Some(self.emit_default_val_non_empty(ty)?))
    }

    pub(super) fn emit_default_val_non_empty(&mut self, ty: &Type) -> Result<ValId, String> {
        let sem_ty = lower_type(ty).ok_or_else(|| format!("cannot lower type `{ty}`"))?;
        let val = match ty {
            Type::Unit => self.emit_const_null(SemType::Unit),
            Type::Bool => self.emit_const_bool(false),
            Type::U8 | Type::U64 | Type::Rid => self.emit_const_u64(0),
            Type::F32 | Type::F64 => {
                self.func.push_inst(self.cur_bb, Some(SemType::F64), SemOp::ConstF64(0)).1.unwrap()
            }
            Type::Str => self.emit_load_str(String::new()),
            Type::Optional(_) => {
                self.func.push_inst(self.cur_bb, Some(sem_ty), SemOp::OptNone).1.unwrap()
            }
            Type::DynArray(elem) => {
                let elem_ty =
                    lower_type(elem).ok_or_else(|| format!("cannot lower array elem `{elem}`"))?;
                self.func
                    .push_inst(
                        self.cur_bb,
                        Some(sem_ty),
                        SemOp::ArrNew {
                            elem_ty,
                        },
                    )
                    .1
                    .unwrap()
            }
            Type::Map(k, v) => {
                let key_ty = lower_type(k).ok_or_else(|| format!("cannot lower map key `{k}`"))?;
                let val_ty = lower_type(v).ok_or_else(|| format!("cannot lower map val `{v}`"))?;
                self.func
                    .push_inst(
                        self.cur_bb,
                        Some(sem_ty),
                        SemOp::MapNew {
                            key_ty,
                            val_ty,
                        },
                    )
                    .1
                    .unwrap()
            }
            Type::Struct(id) => {
                let field_tys: Vec<Type> = self
                    .checked
                    .get_struct(*id)
                    .map(|s| s.fields.iter().map(|f| f.ty.clone()).collect())
                    .unwrap_or_default();
                let mut field_vals = Vec::with_capacity(field_tys.len());
                for fty in field_tys {
                    field_vals.push(self.emit_default_val_non_empty(&fty)?);
                }
                self.func
                    .push_inst(
                        self.cur_bb,
                        Some(sem_ty),
                        SemOp::StructMake {
                            def: *id,
                            fields: field_vals,
                        },
                    )
                    .1
                    .unwrap()
            }
            Type::RefStruct(_) | Type::ArenaStruct(_) | Type::Slice(_) => {
                self.emit_const_null(sem_ty)
            }
            _ => self.emit_const_i64(0),
        };
        Ok(val)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::{FieldInfo, StructInfo};
    use crate::types::{ModuleId, StructKind};
    use lunaria_syntax::Span;

    #[test]
    fn lower_type_maps_self_referential_ref_struct() {
        let id = TypeDefId {
            module: ModuleId(0),
            index: 0,
        };
        let mut checked = CheckedProgram::default();
        checked.structs.push(StructInfo {
            id,
            name: "Node".to_string(),
            kind: StructKind::Ref,
            is_pub: true,
            fields: vec![
                FieldInfo {
                    name: "val".to_string(),
                    is_pub: true,
                    ty: Type::I64,
                    span: Span::default(),
                },
                FieldInfo {
                    name: "next".to_string(),
                    is_pub: true,
                    ty: Type::Optional(Box::new(Type::RefStruct(id))),
                    span: Span::default(),
                },
            ],
            span: Span::default(),
        });
        checked.struct_map.insert(id, 0);
        let table = build_struct_table(&checked);
        let def = table.get(&id).expect("Node in table");
        assert_eq!(def.kind, StructKind::Ref);
        assert_eq!(
            def.fields,
            vec![SemType::I64, SemType::Optional(Box::new(SemType::RefStruct(id)))]
        );
    }
}
