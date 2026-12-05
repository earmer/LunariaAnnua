//! Structural and type-level verifier for [`SemFunc`].

use std::collections::BTreeSet;

use crate::ir::opt::sem_cfg::SemDomTree;
use crate::ir::sem::{
    SemCastKind, SemFunc, SemInst, SemOp, SemStructTable, SemTerminator, SemType, SliceRange,
};
use crate::ir::{BlockId, DEF_PARAM, InstId, IrFunc, Terminator, ValId};
use crate::types::{StructKind, TypeDefId};

fn check_val_bounds(func: &SemFunc, v: ValId, ctx: &str) -> Result<(), String> {
    if (v.0 as usize) >= func.val_types.len() {
        return Err(format!("{ctx}: ValId({}) out of bounds ({})", v.0, func.val_types.len()));
    }
    Ok(())
}

fn val_ty(func: &SemFunc, v: ValId) -> &SemType {
    &func.val_types[v.0 as usize]
}

fn expect_result<'a>(
    func: &'a SemFunc,
    iid: InstId,
    inst: &SemInst,
) -> Result<(ValId, &'a SemType), String> {
    let r = inst.result.ok_or_else(|| format!("inst {:?}: expected result value", iid))?;
    Ok((r, val_ty(func, r)))
}

fn expect_type(actual: &SemType, expected: &SemType, ctx: &str) -> Result<(), String> {
    if actual != expected {
        return Err(format!("{ctx}: expected `{expected:?}`, found `{actual:?}`"));
    }
    Ok(())
}

fn is_int(ty: &SemType) -> bool {
    matches!(ty, SemType::I64 | SemType::U64)
}

fn verify_block_args(
    func: &SemFunc,
    src_bb: usize,
    target: BlockId,
    args: &[ValId],
) -> Result<(), String> {
    let tb = target.0 as usize;
    if tb >= func.blocks.len() {
        return Err(format!("bb{src_bb}: target BlockId({tb}) out of bounds"));
    }
    let params = &func.blocks[tb].params;
    if args.len() != params.len() {
        return Err(format!(
            "bb{src_bb} -> bb{tb}: expected {} block args, got {}",
            params.len(),
            args.len()
        ));
    }
    for (i, (&arg, &param)) in args.iter().zip(params.iter()).enumerate() {
        check_val_bounds(func, arg, &format!("bb{src_bb} -> bb{tb} arg[{i}]"))?;
        expect_type(
            val_ty(func, arg),
            val_ty(func, param),
            &format!("bb{src_bb} -> bb{tb} arg[{i}]"),
        )?;
    }
    Ok(())
}

fn check_struct_fields(
    func: &SemFunc,
    structs: &SemStructTable,
    def: TypeDefId,
    expected_kind: StructKind,
    fields: &[ValId],
    ctx: &str,
) -> Result<(), String> {
    let s = structs.get(&def).ok_or_else(|| format!("{ctx}: unknown struct {def:?}"))?;
    if s.kind != expected_kind {
        return Err(format!("{ctx}: expected struct kind {expected_kind:?}, got {:?}", s.kind));
    }
    if fields.len() != s.fields.len() {
        return Err(format!("{ctx}: expected {} fields, got {}", s.fields.len(), fields.len()));
    }
    for (i, (&fv, expected_ty)) in fields.iter().zip(s.fields.iter()).enumerate() {
        expect_type(val_ty(func, fv), expected_ty, &format!("{ctx} field[{i}]"))?;
    }
    Ok(())
}

fn resolve_struct_field<'a>(
    structs: &'a SemStructTable,
    def: TypeDefId,
    expected_kind: StructKind,
    field_idx: usize,
    ctx: &str,
) -> Result<&'a SemType, String> {
    let s = structs.get(&def).ok_or_else(|| format!("{ctx}: unknown struct {def:?}"))?;
    if s.kind != expected_kind {
        return Err(format!("{ctx}: expected struct kind {expected_kind:?}, got {:?}", s.kind));
    }
    s.fields
        .get(field_idx)
        .ok_or_else(|| format!("{ctx}: field_idx {field_idx} out of bounds ({})", s.fields.len()))
}

fn resolve_field_path<'a>(
    structs: &'a SemStructTable,
    mut ty: &'a SemType,
    path: &[usize],
    ctx: &str,
) -> Result<&'a SemType, String> {
    for &idx in path {
        let SemType::Struct(def) = ty else {
            return Err(format!("{ctx}: field_path traverses non-struct `{ty:?}`"));
        };
        ty = resolve_struct_field(structs, *def, StructKind::Value, idx, ctx)?;
    }
    Ok(ty)
}

fn array_elem_ty<'a>(ty: &'a SemType, ctx: &str) -> Result<&'a SemType, String> {
    match ty {
        SemType::DynArray(elem) | SemType::Slice(elem) => Ok(elem),
        _ => Err(format!("{ctx}: expected DynArray or Slice, found `{ty:?}`")),
    }
}

fn map_key_val_ty<'a>(ty: &'a SemType, ctx: &str) -> Result<(&'a SemType, &'a SemType), String> {
    match ty {
        SemType::Map {
            key,
            val,
        } => Ok((key, val)),
        _ => Err(format!("{ctx}: expected Map, found `{ty:?}`")),
    }
}

fn verify_inst(func: &SemFunc, structs: &SemStructTable, iid: InstId) -> Result<(), String> {
    let inst = &func.insts[iid.0 as usize];
    let ctx = format!("inst {}", iid.0);

    if let Some(r) = inst.result {
        check_val_bounds(func, r, &ctx)?;
        if func.val_defs[r.0 as usize] != iid {
            return Err(format!(
                "{ctx}: val_defs[{}] is {:?}, expected {:?}",
                r.0, func.val_defs[r.0 as usize], iid
            ));
        }
    }

    let mut use_err = None;
    inst.op.for_each_use(|v| {
        if use_err.is_none()
            && let Err(e) = check_val_bounds(func, v, &ctx)
        {
            use_err = Some(e);
        }
    });
    if let Some(e) = use_err {
        return Err(e);
    }

    match &inst.op {
        SemOp::ConstI64(_) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::I64, &ctx)?;
        }
        SemOp::ConstU64(_) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::U64, &ctx)?;
        }
        SemOp::ConstF64(_) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::F64, &ctx)?;
        }
        SemOp::ConstBool(_) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Bool, &ctx)?;
        }
        SemOp::ConstNull(ty) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, ty, &ctx)?;
        }
        SemOp::Copy(v) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, val_ty(func, *v), &ctx)?;
        }
        SemOp::BinOp {
            lhs,
            rhs,
            ..
        } => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(val_ty(func, *rhs), val_ty(func, *lhs), &ctx)?;
            expect_type(rty, val_ty(func, *lhs), &ctx)?;
        }
        SemOp::Neg {
            val,
        } => {
            let vty = val_ty(func, *val);
            if !matches!(vty, SemType::I64 | SemType::U64 | SemType::F64) {
                return Err(format!("{ctx}: Neg operand has non-numeric type `{vty:?}`"));
            }
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, vty, &ctx)?;
        }
        SemOp::BitNot(val) => {
            let vty = val_ty(func, *val);
            if !is_int(vty) {
                return Err(format!("{ctx}: BitNot operand has non-integer type `{vty:?}`"));
            }
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, vty, &ctx)?;
        }
        SemOp::Not(val) => {
            expect_type(val_ty(func, *val), &SemType::Bool, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Bool, &ctx)?;
        }
        SemOp::Cast {
            val,
            kind,
        } => {
            let src_ty = val_ty(func, *val);
            let (_, rty) = expect_result(func, iid, inst)?;
            match kind {
                SemCastKind::I64ToF64 => {
                    expect_type(src_ty, &SemType::I64, &ctx)?;
                    expect_type(rty, &SemType::F64, &ctx)?;
                }
                SemCastKind::U64ToF64 => {
                    expect_type(src_ty, &SemType::U64, &ctx)?;
                    expect_type(rty, &SemType::F64, &ctx)?;
                }
                SemCastKind::F64ToI64 => {
                    expect_type(src_ty, &SemType::F64, &ctx)?;
                    expect_type(rty, &SemType::I64, &ctx)?;
                }
                SemCastKind::F64ToU64 => {
                    expect_type(src_ty, &SemType::F64, &ctx)?;
                    expect_type(rty, &SemType::U64, &ctx)?;
                }
                SemCastKind::TruncI32 => {
                    if !is_int(src_ty) && *src_ty != SemType::Bool {
                        return Err(format!("{ctx}: TruncI32 expects int/bool, got `{src_ty:?}`"));
                    }
                    expect_type(rty, &SemType::I64, &ctx)?;
                }
                SemCastKind::TruncU8 => {
                    if !is_int(src_ty) && *src_ty != SemType::Bool {
                        return Err(format!("{ctx}: TruncU8 expects int/bool, got `{src_ty:?}`"));
                    }
                    expect_type(rty, &SemType::U64, &ctx)?;
                }
                SemCastKind::F64ToF32 => {
                    expect_type(src_ty, &SemType::F64, &ctx)?;
                    expect_type(rty, &SemType::F64, &ctx)?;
                }
                SemCastKind::IntToBool => {
                    if !is_int(src_ty) && *src_ty != SemType::Bool {
                        return Err(format!("{ctx}: IntToBool expects int/bool, got `{src_ty:?}`"));
                    }
                    expect_type(rty, &SemType::Bool, &ctx)?;
                }
                SemCastKind::F64ToBool => {
                    expect_type(src_ty, &SemType::F64, &ctx)?;
                    expect_type(rty, &SemType::Bool, &ctx)?;
                }
                SemCastKind::IntBitcast => {
                    if (!is_int(src_ty) && *src_ty != SemType::Bool) || !is_int(rty) {
                        return Err(format!(
                            "{ctx}: IntBitcast expects int/bool->int, got `{src_ty:?}` -> `{rty:?}`"
                        ));
                    }
                }
            }
        }
        SemOp::Cmp {
            lhs,
            rhs,
            ..
        } => {
            expect_type(val_ty(func, *rhs), val_ty(func, *lhs), &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Bool, &ctx)?;
        }
        SemOp::OptNone => {
            let (_, rty) = expect_result(func, iid, inst)?;
            if !matches!(rty, SemType::Optional(_)) {
                return Err(format!("{ctx}: OptNone must produce Optional, found `{rty:?}`"));
            }
        }
        SemOp::OptSome(v) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            let SemType::Optional(inner) = rty.clone() else {
                return Err(format!("{ctx}: OptSome must produce Optional, found `{rty:?}`"));
            };
            expect_type(val_ty(func, *v), &inner, &ctx)?;
        }
        SemOp::OptIsSome(v) => {
            if !matches!(val_ty(func, *v), SemType::Optional(_)) {
                return Err(format!(
                    "{ctx}: OptIsSome operand must be Optional, found `{:?}`",
                    val_ty(func, *v)
                ));
            }
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Bool, &ctx)?;
        }
        SemOp::OptUnwrap(v) => {
            let SemType::Optional(inner) = val_ty(func, *v) else {
                return Err(format!(
                    "{ctx}: OptUnwrap operand must be Optional, found `{:?}`",
                    val_ty(func, *v)
                ));
            };
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, inner, &ctx)?;
        }
        SemOp::StructMake {
            def,
            fields,
        } => {
            check_struct_fields(func, structs, *def, StructKind::Value, fields, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Struct(*def), &ctx)?;
        }
        SemOp::FieldGet {
            base,
            field_idx,
        } => {
            let SemType::Struct(def) = val_ty(func, *base) else {
                return Err(format!("{ctx}: FieldGet base must be Struct"));
            };
            let fty = resolve_struct_field(structs, *def, StructKind::Value, *field_idx, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, fty, &ctx)?;
        }
        SemOp::FieldSet {
            base,
            field_idx,
            val,
        } => {
            let SemType::Struct(def) = val_ty(func, *base) else {
                return Err(format!("{ctx}: FieldSet base must be Struct"));
            };
            let fty = resolve_struct_field(structs, *def, StructKind::Value, *field_idx, &ctx)?;
            expect_type(val_ty(func, *val), fty, &ctx)?;
            if let Some(r) = inst.result {
                expect_type(val_ty(func, r), &SemType::Struct(*def), &ctx)?;
            }
        }
        SemOp::RefMake {
            def,
            fields,
        } => {
            check_struct_fields(func, structs, *def, StructKind::Ref, fields, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::RefStruct(*def), &ctx)?;
        }
        SemOp::RefFieldGet {
            obj,
            field_idx,
        } => {
            let SemType::RefStruct(def) = val_ty(func, *obj) else {
                return Err(format!("{ctx}: RefFieldGet obj must be RefStruct"));
            };
            let fty = resolve_struct_field(structs, *def, StructKind::Ref, *field_idx, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, fty, &ctx)?;
        }
        SemOp::RefFieldSet {
            obj,
            field_idx,
            val,
        } => {
            let SemType::RefStruct(def) = val_ty(func, *obj) else {
                return Err(format!("{ctx}: RefFieldSet obj must be RefStruct"));
            };
            let fty = resolve_struct_field(structs, *def, StructKind::Ref, *field_idx, &ctx)?;
            expect_type(val_ty(func, *val), fty, &ctx)?;
        }
        SemOp::ArrNew {
            elem_ty,
        } => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::DynArray(Box::new(elem_ty.clone())), &ctx)?;
        }
        SemOp::ArrPush {
            arr,
            val,
        } => {
            let SemType::DynArray(elem) = val_ty(func, *arr) else {
                return Err(format!("{ctx}: ArrPush arr must be DynArray"));
            };
            expect_type(val_ty(func, *val), elem, &ctx)?;
        }
        SemOp::ArrLen {
            arr,
        } => {
            let _ = array_elem_ty(val_ty(func, *arr), &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::I64, &ctx)?;
        }
        SemOp::ArrGet {
            arr,
            idx,
        } => {
            let elem = array_elem_ty(val_ty(func, *arr), &ctx)?;
            if !is_int(val_ty(func, *idx)) {
                return Err(format!("{ctx}: ArrGet idx must be integer"));
            }
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, elem, &ctx)?;
        }
        SemOp::ArrSet {
            arr,
            idx,
            val,
        } => {
            let elem = array_elem_ty(val_ty(func, *arr), &ctx)?;
            if !is_int(val_ty(func, *idx)) {
                return Err(format!("{ctx}: ArrSet idx must be integer"));
            }
            expect_type(val_ty(func, *val), elem, &ctx)?;
        }
        SemOp::ArrFieldGet {
            arr,
            idx,
            field_path,
        } => {
            let elem = array_elem_ty(val_ty(func, *arr), &ctx)?;
            if !is_int(val_ty(func, *idx)) {
                return Err(format!("{ctx}: ArrFieldGet idx must be integer"));
            }
            let fty = resolve_field_path(structs, elem, field_path, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, fty, &ctx)?;
        }
        SemOp::ArrFieldSet {
            arr,
            idx,
            field_path,
            val,
        } => {
            let elem = array_elem_ty(val_ty(func, *arr), &ctx)?;
            if !is_int(val_ty(func, *idx)) {
                return Err(format!("{ctx}: ArrFieldSet idx must be integer"));
            }
            let fty = resolve_field_path(structs, elem, field_path, &ctx)?;
            expect_type(val_ty(func, *val), fty, &ctx)?;
        }
        SemOp::ArrSlice {
            arr,
            from_slice,
            range,
        } => {
            let arr_ty = val_ty(func, *arr);
            let is_slice_src = matches!(arr_ty, SemType::Slice(_));
            if *from_slice != is_slice_src {
                return Err(format!(
                    "{ctx}: ArrSlice from_slice={from_slice} mismatches source `{arr_ty:?}`"
                ));
            }
            let elem = array_elem_ty(arr_ty, &ctx)?;
            match range {
                SliceRange::Full => {}
                SliceRange::Exclusive {
                    lo,
                    hi,
                }
                | SliceRange::Inclusive {
                    lo,
                    hi,
                } => {
                    if !is_int(val_ty(func, *lo)) {
                        return Err(format!("{ctx}: ArrSlice lo must be integer"));
                    }
                    if !is_int(val_ty(func, *hi)) {
                        return Err(format!("{ctx}: ArrSlice hi must be integer"));
                    }
                }
            }
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Slice(Box::new(elem.clone())), &ctx)?;
        }
        SemOp::MapNew {
            key_ty,
            val_ty: vty,
        } => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(
                rty,
                &SemType::Map {
                    key: Box::new(key_ty.clone()),
                    val: Box::new(vty.clone()),
                },
                &ctx,
            )?;
        }
        SemOp::MapLen {
            map,
        } => {
            let _ = map_key_val_ty(val_ty(func, *map), &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::I64, &ctx)?;
        }
        SemOp::MapGet {
            map,
            key,
        } => {
            let (kty, vty) = map_key_val_ty(val_ty(func, *map), &ctx)?;
            expect_type(val_ty(func, *key), kty, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Optional(Box::new(vty.clone())), &ctx)?;
        }
        SemOp::MapIndex {
            map,
            key,
        } => {
            let (kty, vty) = map_key_val_ty(val_ty(func, *map), &ctx)?;
            expect_type(val_ty(func, *key), kty, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, vty, &ctx)?;
        }
        SemOp::MapSet {
            map,
            key,
            val,
        } => {
            let (kty, vty) = map_key_val_ty(val_ty(func, *map), &ctx)?;
            expect_type(val_ty(func, *key), kty, &ctx)?;
            expect_type(val_ty(func, *val), vty, &ctx)?;
        }
        SemOp::MapNext {
            map,
            cursor,
        } => {
            let _ = map_key_val_ty(val_ty(func, *map), &ctx)?;
            expect_type(val_ty(func, *cursor), &SemType::I64, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::I64, &ctx)?;
        }
        SemOp::MapEntryKey {
            map,
            entry_idx,
        } => {
            let (kty, _) = map_key_val_ty(val_ty(func, *map), &ctx)?;
            expect_type(val_ty(func, *entry_idx), &SemType::I64, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, kty, &ctx)?;
        }
        SemOp::MapEntryVal {
            map,
            entry_idx,
        } => {
            let (_, vty) = map_key_val_ty(val_ty(func, *map), &ctx)?;
            expect_type(val_ty(func, *entry_idx), &SemType::I64, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, vty, &ctx)?;
        }
        SemOp::LoadStr {
            ..
        } => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Str, &ctx)?;
        }
        SemOp::CmpEqStr {
            lhs,
            rhs,
        } => {
            expect_type(val_ty(func, *lhs), &SemType::Str, &ctx)?;
            expect_type(val_ty(func, *rhs), &SemType::Str, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Bool, &ctx)?;
        }
        SemOp::StrLen(s) => {
            expect_type(val_ty(func, *s), &SemType::Str, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::I64, &ctx)?;
        }
        SemOp::StrConcat {
            lhs,
            rhs,
        } => {
            expect_type(val_ty(func, *lhs), &SemType::Str, &ctx)?;
            expect_type(val_ty(func, *rhs), &SemType::Str, &ctx)?;
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Str, &ctx)?;
        }
        SemOp::StrSlice {
            src,
            start,
            end,
        } => {
            expect_type(val_ty(func, *src), &SemType::Str, &ctx)?;
            if !is_int(val_ty(func, *start)) || !is_int(val_ty(func, *end)) {
                return Err(format!("{ctx}: StrSlice start/end must be integer"));
            }
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Str, &ctx)?;
        }
        SemOp::Call {
            ..
        }
        | SemOp::CallHost {
            ..
        }
        | SemOp::Nop => {}
        SemOp::RetainVal(v) | SemOp::DropVal(v) => {
            let vty = val_ty(func, *v);
            if !vty.needs_arc(structs) {
                return Err(format!("{ctx}: RetainVal/DropVal on non-ARC type `{vty:?}`"));
            }
        }
    }

    Ok(())
}

fn check_acyclic_value_structs(structs: &SemStructTable) -> Result<(), String> {
    fn check_ty(
        ty: &SemType,
        structs: &SemStructTable,
        visiting: &mut BTreeSet<TypeDefId>,
        visited: &mut BTreeSet<TypeDefId>,
    ) -> Result<(), String> {
        match ty {
            SemType::Struct(id) => {
                if visited.contains(id) {
                    return Ok(());
                }
                if !visiting.insert(*id) {
                    return Err(format!("cyclic StructKind::Value definition involving {id:?}"));
                }
                if let Some(def) = structs.get(id)
                    && def.kind == StructKind::Value
                {
                    for f in &def.fields {
                        check_ty(f, structs, visiting, visited)?;
                    }
                }
                visiting.remove(id);
                visited.insert(*id);
            }
            SemType::Optional(inner) => check_ty(inner, structs, visiting, visited)?,
            _ => {}
        }
        Ok(())
    }

    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for (&id, def) in structs {
        if def.kind == StructKind::Value {
            check_ty(&SemType::Struct(id), structs, &mut visiting, &mut visited)?;
        }
    }
    Ok(())
}

/// Verifies structural and type-level invariants of `func`.
pub fn verify_ir(func: &SemFunc, structs: &SemStructTable) -> Result<(), String> {
    if func.blocks.is_empty() {
        return Err("function has no basic blocks".into());
    }
    if !func.blocks[0].params.is_empty() {
        return Err("entry block bb0 must have no block params".into());
    }
    check_acyclic_value_structs(structs)?;
    if func.val_types.len() != func.val_defs.len() {
        return Err(format!(
            "val_types.len() ({}) != val_defs.len() ({})",
            func.val_types.len(),
            func.val_defs.len()
        ));
    }
    if func.insts.len() != func.inst_locs.len() {
        return Err(format!(
            "insts.len() ({}) != inst_locs.len() ({})",
            func.insts.len(),
            func.inst_locs.len()
        ));
    }

    let mut seen_vals = vec![false; func.val_types.len()];
    let mut def_block: Vec<Option<BlockId>> = vec![None; func.val_types.len()];
    let mut seen_insts = vec![false; func.insts.len()];

    for (i, (v, ty, _)) in func.params.iter().enumerate() {
        check_val_bounds(func, *v, &format!("fn param[{i}]"))?;
        if func.val_defs[v.0 as usize] != DEF_PARAM {
            return Err(format!("fn param[{i}] ValId({}) does not have DEF_PARAM", v.0));
        }
        if seen_vals[v.0 as usize] {
            return Err(format!("duplicate ValId({}) in fn param[{i}]", v.0));
        }
        seen_vals[v.0 as usize] = true;
        def_block[v.0 as usize] = Some(BlockId(0));
        expect_type(val_ty(func, *v), ty, &format!("fn param[{i}]"))?;
    }

    let mut expected_preds: Vec<Vec<BlockId>> = vec![Vec::new(); func.blocks.len()];
    for (b_idx, block) in func.blocks.iter().enumerate() {
        let bb = BlockId(b_idx as u32);
        for (p_idx, &p) in block.params.iter().enumerate() {
            check_val_bounds(func, p, &format!("bb{b_idx} param[{p_idx}]"))?;
            if func.val_defs[p.0 as usize] != DEF_PARAM {
                return Err(format!(
                    "bb{b_idx} param[{p_idx}] ValId({}) does not have DEF_PARAM",
                    p.0
                ));
            }
            if seen_vals[p.0 as usize] {
                return Err(format!("duplicate ValId({}) in bb{b_idx} param[{p_idx}]", p.0));
            }
            seen_vals[p.0 as usize] = true;
            def_block[p.0 as usize] = Some(bb);
        }
        for &iid in &block.insts {
            if (iid.0 as usize) >= func.insts.len() {
                return Err(format!("bb{b_idx}: InstId({}) out of bounds", iid.0));
            }
            if seen_insts[iid.0 as usize] {
                return Err(format!("bb{b_idx}: duplicate InstId({})", iid.0));
            }
            seen_insts[iid.0 as usize] = true;
            if let Some(res) = func.insts[iid.0 as usize].result {
                check_val_bounds(func, res, &format!("bb{b_idx} inst {:?}", iid))?;
                if seen_vals[res.0 as usize] {
                    return Err(format!("bb{b_idx} inst {:?}: duplicate ValId({})", iid, res.0));
                }
                seen_vals[res.0 as usize] = true;
                def_block[res.0 as usize] = Some(bb);
            }
            verify_inst(func, structs, iid)?;
        }
        for succ in block.term.successors() {
            let s = succ.0 as usize;
            if s >= func.blocks.len() {
                return Err(format!("bb{b_idx}: successor BlockId({s}) out of bounds"));
            }
            if !expected_preds[s].contains(&bb) {
                expected_preds[s].push(bb);
            }
        }
        match &block.term {
            SemTerminator::Jump {
                target,
                args,
            } => verify_block_args(func, b_idx, *target, args)?,
            SemTerminator::Branch {
                cond,
                then_bb,
                then_args,
                else_bb,
                else_args,
            } => {
                check_val_bounds(func, *cond, &format!("bb{b_idx} branch cond"))?;
                expect_type(
                    val_ty(func, *cond),
                    &SemType::Bool,
                    &format!("bb{b_idx} branch cond"),
                )?;
                verify_block_args(func, b_idx, *then_bb, then_args)?;
                verify_block_args(func, b_idx, *else_bb, else_args)?;
            }
            SemTerminator::Return {
                val,
            } => match (&func.ret_ty, val) {
                (SemType::Unit, None) => {}
                (SemType::Unit, Some(v)) => {
                    check_val_bounds(func, *v, &format!("bb{b_idx} return"))?;
                    expect_type(val_ty(func, *v), &SemType::Unit, &format!("bb{b_idx} return"))?;
                }
                (ret_ty, Some(v)) => {
                    check_val_bounds(func, *v, &format!("bb{b_idx} return"))?;
                    expect_type(val_ty(func, *v), ret_ty, &format!("bb{b_idx} return"))?;
                }
                (ret_ty, None) => {
                    return Err(format!(
                        "bb{b_idx} return: expected value of type `{ret_ty:?}`, found None"
                    ));
                }
            },
            SemTerminator::Unreachable => {}
        }
    }

    let rpo = func.rpo();
    if rpo.len() != func.blocks.len() {
        return Err(format!(
            "CFG has unreachable blocks ({} reachable of {})",
            rpo.len(),
            func.blocks.len()
        ));
    }
    for (b_idx, (block, mut exp)) in func.blocks.iter().zip(expected_preds).enumerate() {
        let mut actual = block.preds.clone();
        actual.sort_by_key(|b| b.0);
        exp.sort_by_key(|b| b.0);
        if actual != exp {
            return Err(format!("bb{b_idx}: preds {actual:?} != expected {exp:?}"));
        }
    }

    let dom = SemDomTree::compute(func);
    for (b_idx, block) in func.blocks.iter().enumerate() {
        let bb = BlockId(b_idx as u32);
        let mut defined_in_bb = vec![false; func.val_types.len()];
        for &p in &block.params {
            defined_in_bb[p.0 as usize] = true;
        }
        if b_idx == 0 {
            for &(p, _, _) in &func.params {
                defined_in_bb[p.0 as usize] = true;
            }
        }
        let check_dom = |u: ValId, defined_here: &[bool], ctx: &str| -> Result<(), String> {
            let db = def_block
                .get(u.0 as usize)
                .and_then(|d| *d)
                .ok_or_else(|| format!("{ctx}: use of undefined ValId({})", u.0))?;
            if db == bb {
                if !defined_here[u.0 as usize] {
                    return Err(format!(
                        "{ctx}: ValId({}) used before definition in bb{b_idx}",
                        u.0
                    ));
                }
            } else if !dom.dominates(db, bb) {
                return Err(format!(
                    "{ctx}: ValId({}) defined in bb{} does not dominate bb{b_idx}",
                    u.0, db.0
                ));
            }
            Ok(())
        };
        for &iid in &block.insts {
            let inst = &func.insts[iid.0 as usize];
            let mut err = None;
            inst.op.for_each_use(|u| {
                if err.is_none()
                    && let Err(e) =
                        check_dom(u, &defined_in_bb, &format!("bb{b_idx} inst {:?}", iid))
                {
                    err = Some(e);
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
            if let Some(res) = inst.result {
                defined_in_bb[res.0 as usize] = true;
            }
        }
        let mut err = None;
        block.term.for_each_use(|u| {
            if err.is_none()
                && let Err(e) = check_dom(u, &defined_in_bb, &format!("bb{b_idx} term"))
            {
                err = Some(e);
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
    }

    Ok(())
}

/// Verifies structural and SSA invariants of expanded flat [`IrFunc`].
pub fn verify_flat_ir(func: &IrFunc) -> Result<(), String> {
    if func.blocks.is_empty() {
        return Err("flat IR has no basic blocks".into());
    }
    if !func.blocks[0].params.is_empty() {
        return Err("flat IR entry block bb0 must have no block params".into());
    }
    if func.val_types.len() != func.val_defs.len() {
        return Err(format!(
            "flat IR val_types.len() ({}) != val_defs.len() ({})",
            func.val_types.len(),
            func.val_defs.len()
        ));
    }
    if func.insts.len() != func.inst_locs.len() {
        return Err(format!(
            "flat IR insts.len() ({}) != inst_locs.len() ({})",
            func.insts.len(),
            func.inst_locs.len()
        ));
    }

    let n_vals = func.val_types.len();
    let mut seen_vals = vec![false; n_vals];
    let mut seen_insts = vec![false; func.insts.len()];

    let check_val = |v: ValId, ctx: &str| -> Result<(), String> {
        if (v.0 as usize) >= n_vals {
            return Err(format!("{ctx}: ValId({}) out of bounds ({n_vals})", v.0));
        }
        Ok(())
    };

    for (i, (v, ty, _)) in func.params.iter().enumerate() {
        check_val(*v, &format!("flat fn param[{i}]"))?;
        if seen_vals[v.0 as usize] {
            return Err(format!("flat fn param[{i}]: duplicate ValId({})", v.0));
        }
        seen_vals[v.0 as usize] = true;
        if &func.val_types[v.0 as usize] != ty {
            return Err(format!("flat fn param[{i}]: type mismatch"));
        }
    }

    let mut expected_preds: Vec<Vec<BlockId>> = vec![Vec::new(); func.blocks.len()];
    for (b_idx, block) in func.blocks.iter().enumerate() {
        let bb = BlockId(b_idx as u32);
        for (p_idx, &p) in block.params.iter().enumerate() {
            check_val(p, &format!("flat bb{b_idx} param[{p_idx}]"))?;
            if seen_vals[p.0 as usize] {
                return Err(format!("flat bb{b_idx} param[{p_idx}]: duplicate ValId({})", p.0));
            }
            seen_vals[p.0 as usize] = true;
        }
        for &iid in &block.insts {
            if (iid.0 as usize) >= func.insts.len() {
                return Err(format!("flat bb{b_idx}: InstId({}) out of bounds", iid.0));
            }
            if seen_insts[iid.0 as usize] {
                return Err(format!("flat bb{b_idx}: duplicate InstId({})", iid.0));
            }
            seen_insts[iid.0 as usize] = true;
            let inst = &func.insts[iid.0 as usize];
            if let Some(res) = inst.result {
                check_val(res, &format!("flat bb{b_idx} inst {:?}", iid))?;
                if seen_vals[res.0 as usize] {
                    return Err(format!(
                        "flat bb{b_idx} inst {:?}: duplicate ValId({})",
                        iid, res.0
                    ));
                }
                seen_vals[res.0 as usize] = true;
            }
            let mut err = None;
            inst.op.for_each_use(|u| {
                if err.is_none()
                    && let Err(e) = check_val(u, &format!("flat bb{b_idx} inst {:?} use", iid))
                {
                    err = Some(e);
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
        }
        let check_target = |target: BlockId, args: &[ValId]| -> Result<(), String> {
            let tb = target.0 as usize;
            if tb >= func.blocks.len() {
                return Err(format!("flat bb{b_idx}: target BlockId({tb}) out of bounds"));
            }
            let params = &func.blocks[tb].params;
            if args.len() != params.len() {
                return Err(format!(
                    "flat bb{b_idx} -> bb{tb}: expected {} args, got {}",
                    params.len(),
                    args.len()
                ));
            }
            for (i, (&a, &p)) in args.iter().zip(params.iter()).enumerate() {
                check_val(a, &format!("flat bb{b_idx} -> bb{tb} arg[{i}]"))?;
                if func.val_types[a.0 as usize] != func.val_types[p.0 as usize] {
                    return Err(format!("flat bb{b_idx} -> bb{tb} arg[{i}]: IrType mismatch"));
                }
            }
            Ok(())
        };
        match &block.term {
            Terminator::Jump {
                target,
                args,
            } => {
                check_target(*target, args)?;
                if !expected_preds[target.0 as usize].contains(&bb) {
                    expected_preds[target.0 as usize].push(bb);
                }
            }
            Terminator::Branch {
                cond,
                then_bb,
                then_args,
                else_bb,
                else_args,
            } => {
                check_val(*cond, &format!("flat bb{b_idx} branch cond"))?;
                check_target(*then_bb, then_args)?;
                check_target(*else_bb, else_args)?;
                if !expected_preds[then_bb.0 as usize].contains(&bb) {
                    expected_preds[then_bb.0 as usize].push(bb);
                }
                if !expected_preds[else_bb.0 as usize].contains(&bb) {
                    expected_preds[else_bb.0 as usize].push(bb);
                }
            }
            Terminator::Return {
                vals,
            } => {
                for &v in vals {
                    check_val(v, &format!("flat bb{b_idx} return"))?;
                }
            }
            Terminator::Unreachable => {}
        }
    }

    for (b_idx, (block, mut exp)) in func.blocks.iter().zip(expected_preds).enumerate() {
        let mut actual = block.preds.clone();
        actual.sort_by_key(|b| b.0);
        exp.sort_by_key(|b| b.0);
        if actual != exp {
            return Err(format!("flat bb{b_idx}: preds {actual:?} != expected {exp:?}"));
        }
    }

    Ok(())
}
