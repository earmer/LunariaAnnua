//! Structural and type-level verifier for [`SemFunc`] and flat [`IrFunc`].

use std::collections::{BTreeSet, HashMap};

use crate::checker::{CheckedProgram, FnId};
use crate::ir::lower::lower_type;
use crate::ir::opt::sem_cfg::SemDomTree;
use crate::ir::sem::{
    SemCastKind, SemFunc, SemInst, SemOp, SemStructTable, SemTerminator, SemType,
};
use crate::ir::{
    BlockId, DEF_PARAM, Inst, InstId, InstOp, IrFunc, IrType, LowerError, Terminator, ValId,
};
use crate::types::{StructKind, TypeDefId};

/// Semantic function signature used to verify `SemOp::Call` and `SemOp::CallHost`.
#[derive(Clone, Debug)]
pub struct SemFnSig {
    pub params: Vec<SemType>,
    pub ret: SemType,
}

/// Module-wide function and host-import signature table for [`verify_ir_with_sigs`].
#[derive(Clone, Debug, Default)]
pub struct SemSigTable {
    pub fns: HashMap<FnId, SemFnSig>,
    pub hosts: HashMap<String, SemFnSig>,
}

impl SemSigTable {
    /// Builds a signature table from all functions in `checked`.
    pub fn from_checked(checked: &CheckedProgram) -> Result<Self, LowerError> {
        let mut table = Self::default();
        for f in &checked.functions {
            let mut params = Vec::with_capacity(f.params.len());
            for p in &f.params {
                let st = lower_type(&p.ty).ok_or_else(|| {
                    LowerError::at(
                        f.module,
                        f.span,
                        format!(
                            "cannot lower parameter `{}` type `{}` of `{}`",
                            p.name, p.ty, f.name
                        ),
                    )
                })?;
                params.push(st);
            }
            let ret = lower_type(&f.ret).ok_or_else(|| {
                LowerError::at(
                    f.module,
                    f.span,
                    format!("cannot lower return type `{}` of `{}`", f.ret, f.name),
                )
            })?;
            let sig = SemFnSig {
                params,
                ret,
            };
            if f.is_host {
                table.hosts.insert(f.name.clone(), sig.clone());
            }
            table.fns.insert(f.id, sig);
        }
        Ok(table)
    }
}

fn expect_no_result(iid: InstId, inst: &SemInst, op_name: &str) -> Result<(), String> {
    if inst.result.is_some() {
        return Err(format!("inst {:?}: {op_name} must not produce a result value", iid));
    }
    Ok(())
}

fn host_ret_slots(ty: &SemType) -> Option<usize> {
    match ty {
        SemType::Unit => Some(0),
        SemType::I64 | SemType::F64 | SemType::Bool => Some(1),
        SemType::Str => Some(2),
        _ => None,
    }
}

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
    matches!(ty, SemType::I64)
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
        SemType::DynArray(elem) => Ok(elem),
        _ => Err(format!("{ctx}: expected DynArray, found `{ty:?}`")),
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

fn verify_inst(
    func: &SemFunc,
    structs: &SemStructTable,
    sigs: Option<&SemSigTable>,
    iid: InstId,
) -> Result<(), String> {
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
        SemOp::ConstF64(_) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::F64, &ctx)?;
        }
        SemOp::ConstBool(_) => {
            let (_, rty) = expect_result(func, iid, inst)?;
            expect_type(rty, &SemType::Bool, &ctx)?;
        }
        SemOp::ConstNull(ty) => {
            if !matches!(
                ty,
                SemType::Unit | SemType::RefStruct(_) | SemType::DynArray(_) | SemType::Map { .. }
            ) {
                return Err(format!("{ctx}: ConstNull has disallowed type `{ty:?}`"));
            }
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
            if !matches!(vty, SemType::I64 | SemType::F64) {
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
                SemCastKind::F64ToI64 => {
                    expect_type(src_ty, &SemType::F64, &ctx)?;
                    expect_type(rty, &SemType::I64, &ctx)?;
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
            expect_no_result(iid, inst, "RefFieldSet")?;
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
            expect_no_result(iid, inst, "ArrPush")?;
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
            expect_no_result(iid, inst, "ArrSet")?;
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
            expect_no_result(iid, inst, "ArrFieldSet")?;
            let elem = array_elem_ty(val_ty(func, *arr), &ctx)?;
            if !is_int(val_ty(func, *idx)) {
                return Err(format!("{ctx}: ArrFieldSet idx must be integer"));
            }
            let fty = resolve_field_path(structs, elem, field_path, &ctx)?;
            expect_type(val_ty(func, *val), fty, &ctx)?;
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
            expect_no_result(iid, inst, "MapSet")?;
            let (kty, vty) = map_key_val_ty(val_ty(func, *map), &ctx)?;
            expect_type(val_ty(func, *key), kty, &ctx)?;
            expect_type(val_ty(func, *val), vty, &ctx)?;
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
            callee,
            args,
        } => {
            if let Some(sigs) = sigs {
                let sig = sigs
                    .fns
                    .get(callee)
                    .ok_or_else(|| format!("{ctx}: Call to unknown FnId({})", callee.0))?;
                if args.len() != sig.params.len() {
                    return Err(format!(
                        "{ctx}: Call to FnId({}) expected {} args, got {}",
                        callee.0,
                        sig.params.len(),
                        args.len()
                    ));
                }
                for (i, (&arg, expected_ty)) in args.iter().zip(sig.params.iter()).enumerate() {
                    expect_type(val_ty(func, arg), expected_ty, &format!("{ctx} arg[{i}]"))?;
                }
                match (&sig.ret, inst.result) {
                    (SemType::Unit, None) => {}
                    (SemType::Unit, Some(r)) => {
                        expect_type(val_ty(func, r), &SemType::Unit, &ctx)?;
                    }
                    (ret_ty, Some(r)) => {
                        expect_type(val_ty(func, r), ret_ty, &ctx)?;
                    }
                    (ret_ty, None) => {
                        return Err(format!(
                            "{ctx}: Call to FnId({}) returns `{ret_ty:?}` but has no result",
                            callee.0
                        ));
                    }
                }
            }
        }
        SemOp::CallHost {
            name,
            args,
        } => {
            if let Some(r) = inst.result {
                let rty = val_ty(func, r);
                let Some(slots) = host_ret_slots(rty) else {
                    return Err(format!(
                        "{ctx}: CallHost `{name}` has unsupported return type `{rty:?}`"
                    ));
                };
                if slots > 2 {
                    return Err(format!(
                        "{ctx}: CallHost `{name}` return type `{rty:?}` exceeds 2 slots"
                    ));
                }
            }
            if let Some(sigs) = sigs {
                let sig = sigs
                    .hosts
                    .get(name)
                    .ok_or_else(|| format!("{ctx}: CallHost to unknown host `{name}`"))?;
                if args.len() != sig.params.len() {
                    return Err(format!(
                        "{ctx}: CallHost `{name}` expected {} args, got {}",
                        sig.params.len(),
                        args.len()
                    ));
                }
                for (i, (&arg, expected_ty)) in args.iter().zip(sig.params.iter()).enumerate() {
                    expect_type(val_ty(func, arg), expected_ty, &format!("{ctx} host arg[{i}]"))?;
                }
                let Some(ret_slots) = host_ret_slots(&sig.ret) else {
                    return Err(format!(
                        "{ctx}: CallHost `{name}` signature return `{:?}` is not host-compatible",
                        sig.ret
                    ));
                };
                if ret_slots > 2 {
                    return Err(format!("{ctx}: CallHost `{name}` return slots > 2"));
                }
                match (&sig.ret, inst.result) {
                    (SemType::Unit, None) => {}
                    (SemType::Unit, Some(r)) => {
                        expect_type(val_ty(func, r), &SemType::Unit, &ctx)?;
                    }
                    (ret_ty, Some(r)) => {
                        expect_type(val_ty(func, r), ret_ty, &ctx)?;
                    }
                    (ret_ty, None) => {
                        return Err(format!(
                            "{ctx}: CallHost `{name}` returns `{ret_ty:?}` but has no result"
                        ));
                    }
                }
            }
        }
        SemOp::Nop => {
            expect_no_result(iid, inst, "Nop")?;
        }
        SemOp::RetainVal(v) | SemOp::DropVal(v) => {
            expect_no_result(iid, inst, "RetainVal/DropVal")?;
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
    verify_ir_with_sigs(func, structs, None)
}

/// Verifies structural, type-level, and call-signature invariants of `func`.
pub fn verify_ir_with_sigs(
    func: &SemFunc,
    structs: &SemStructTable,
    sigs: Option<&SemSigTable>,
) -> Result<(), String> {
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
            verify_inst(func, structs, sigs, iid)?;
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

fn flat_rpo(func: &IrFunc) -> Vec<BlockId> {
    let n = func.blocks.len();
    let mut visited = vec![false; n];
    let mut postorder = Vec::with_capacity(n);
    fn dfs(func: &IrFunc, bb: BlockId, visited: &mut [bool], postorder: &mut Vec<BlockId>) {
        let idx = bb.0 as usize;
        if idx >= func.blocks.len() || visited[idx] {
            return;
        }
        visited[idx] = true;
        for succ in func.blocks[idx].term.successors() {
            dfs(func, succ, visited, postorder);
        }
        postorder.push(bb);
    }
    if n > 0 {
        dfs(func, BlockId(0), &mut visited, &mut postorder);
    }
    postorder.reverse();
    postorder
}

struct FlatDomTree {
    idom: Vec<Option<BlockId>>,
}

impl FlatDomTree {
    fn compute(func: &IrFunc, rpo: &[BlockId]) -> Self {
        let n = func.blocks.len();
        let mut rpo_num = vec![usize::MAX; n];
        for (pos, &bb) in rpo.iter().enumerate() {
            rpo_num[bb.0 as usize] = pos;
        }
        let mut idom: Vec<Option<BlockId>> = vec![None; n];
        if n > 0 {
            idom[0] = Some(BlockId(0));
        }
        let intersect = |mut a: BlockId, mut b: BlockId, idom: &[Option<BlockId>]| -> BlockId {
            while a != b {
                while rpo_num[a.0 as usize] > rpo_num[b.0 as usize] {
                    a = idom[a.0 as usize].expect("processed dominator");
                }
                while rpo_num[b.0 as usize] > rpo_num[a.0 as usize] {
                    b = idom[b.0 as usize].expect("processed dominator");
                }
            }
            a
        };
        let mut changed = true;
        while changed {
            changed = false;
            for &bb in rpo.iter().skip(1) {
                let mut new_idom: Option<BlockId> = None;
                for &pred in &func.blocks[bb.0 as usize].preds {
                    if idom[pred.0 as usize].is_some() {
                        new_idom = Some(match new_idom {
                            None => pred,
                            Some(cur) => intersect(pred, cur, &idom),
                        });
                    }
                }
                if new_idom != idom[bb.0 as usize] {
                    idom[bb.0 as usize] = new_idom;
                    changed = true;
                }
            }
        }
        Self {
            idom,
        }
    }

    fn dominates(&self, a: BlockId, mut b: BlockId) -> bool {
        loop {
            if a == b {
                return true;
            }
            let Some(parent) = self.idom[b.0 as usize] else {
                return false;
            };
            if parent == b {
                return false;
            }
            b = parent;
        }
    }
}

fn for_each_flat_def(inst: &Inst, mut f: impl FnMut(ValId)) {
    if let Some(r) = inst.result {
        f(r);
    }
    match &inst.op {
        InstOp::ArrayLoad {
            extra_dsts,
            ..
        } => {
            for &v in extra_dsts {
                f(v);
            }
        }
        InstOp::LoadStr {
            len_val,
            ..
        } => f(*len_val),
        InstOp::StrConcat {
            hi_val,
            ..
        }
        | InstOp::StrSlice {
            hi_val,
            ..
        } => f(*hi_val),
        InstOp::Call {
            extra_rets,
            ..
        } => {
            for &v in extra_rets {
                f(v);
            }
        }
        InstOp::CallHost {
            extra_ret: Some(v),
            ..
        } => f(*v),
        _ => {}
    }
}

fn flat_expect_ty(func: &IrFunc, v: ValId, expected: IrType, ctx: &str) -> Result<(), String> {
    let actual = func.val_types[v.0 as usize];
    if actual != expected {
        return Err(format!("{ctx}: ValId({}) expected `{expected:?}`, found `{actual:?}`", v.0));
    }
    Ok(())
}

fn flat_expect_result(func: &IrFunc, inst: &Inst, ctx: &str) -> Result<(ValId, IrType), String> {
    let r = inst.result.ok_or_else(|| format!("{ctx}: expected result value"))?;
    Ok((r, func.val_types[r.0 as usize]))
}

fn flat_expect_no_result(inst: &Inst, op_name: &str, ctx: &str) -> Result<(), String> {
    if inst.result.is_some() {
        return Err(format!("{ctx}: {op_name} must not produce a result value"));
    }
    Ok(())
}

fn verify_flat_inst(func: &IrFunc, iid: InstId) -> Result<(), String> {
    let inst = &func.insts[iid.0 as usize];
    let ctx = format!("flat inst {}", iid.0);
    match &inst.op {
        InstOp::ConstI64(v) => {
            let (r, rty) = flat_expect_result(func, inst, &ctx)?;
            if *v != 0 && !matches!(rty, IrType::I64 | IrType::Bool) {
                return Err(format!("{ctx}: ConstI64({v}) expected I64/Bool, found `{rty:?}`"));
            }
            let _ = r;
        }
        InstOp::ConstF64(_) => {
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::F64, &ctx)?;
        }
        InstOp::ConstBool(_) => {
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::Bool, &ctx)?;
        }
        InstOp::Copy(v) => {
            let (r, rty) = flat_expect_result(func, inst, &ctx)?;
            let vty = func.val_types[v.0 as usize];
            let compat = rty == vty
                || matches!((rty, vty), (IrType::I64, IrType::Bool) | (IrType::Bool, IrType::I64));
            if !compat {
                return Err(format!(
                    "{ctx}: Copy result ValId({}) `{rty:?}` != operand `{vty:?}`",
                    r.0
                ));
            }
        }
        InstOp::BinOp {
            lhs,
            rhs,
            is_float,
            ..
        } => {
            if *is_float {
                flat_expect_ty(func, *lhs, IrType::F64, &ctx)?;
                flat_expect_ty(func, *rhs, IrType::F64, &ctx)?;
                let (r, _) = flat_expect_result(func, inst, &ctx)?;
                flat_expect_ty(func, r, IrType::F64, &ctx)?;
            } else {
                let lty = func.val_types[lhs.0 as usize];
                if !matches!(lty, IrType::I64 | IrType::Bool) {
                    return Err(format!("{ctx}: BinOp lhs expected I64/Bool, found `{lty:?}`"));
                }
                flat_expect_ty(func, *rhs, lty, &ctx)?;
                let (r, _) = flat_expect_result(func, inst, &ctx)?;
                flat_expect_ty(func, r, lty, &ctx)?;
            }
        }
        InstOp::Neg {
            val,
            is_float,
        } => {
            let expected = if *is_float {
                IrType::F64
            } else {
                IrType::I64
            };
            flat_expect_ty(func, *val, expected, &ctx)?;
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, expected, &ctx)?;
        }
        InstOp::BitNot(val) => {
            flat_expect_ty(func, *val, IrType::I64, &ctx)?;
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::I64, &ctx)?;
        }
        InstOp::Not(val) => {
            flat_expect_ty(func, *val, IrType::Bool, &ctx)?;
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::Bool, &ctx)?;
        }
        InstOp::Cast {
            val,
            kind,
        } => {
            if *kind > 8 {
                return Err(format!("{ctx}: Cast kind {} out of range", kind));
            }
            let _ = func.val_types[val.0 as usize];
            let _ = flat_expect_result(func, inst, &ctx)?;
        }
        InstOp::Cmp {
            lhs,
            rhs,
            ..
        } => {
            let lty = func.val_types[lhs.0 as usize];
            let rty = func.val_types[rhs.0 as usize];
            let compat = lty == rty
                || matches!(
                    (lty, rty),
                    (IrType::ArcHandle, IrType::I64) | (IrType::I64, IrType::ArcHandle)
                );
            if !compat {
                return Err(format!("{ctx}: Cmp operand types `{lty:?}` vs `{rty:?}`"));
            }
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::Bool, &ctx)?;
        }
        InstOp::StructInit {
            ..
        }
        | InstOp::FieldGet {
            ..
        } => {
            let _ = flat_expect_result(func, inst, &ctx)?;
        }
        InstOp::FieldSet {
            ..
        } => {
            let _ = flat_expect_result(func, inst, &ctx)?;
        }
        InstOp::ArrayNew {
            elem_slots,
            ..
        } => {
            if *elem_slots == 0 {
                return Err(format!("{ctx}: ArrayNew elem_slots must be > 0"));
            }
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::ArcHandle, &ctx)?;
        }
        InstOp::ArrayPush {
            arr,
            vals,
        } => {
            flat_expect_no_result(inst, "ArrayPush", &ctx)?;
            flat_expect_ty(func, *arr, IrType::ArcHandle, &ctx)?;
            if vals.is_empty() {
                return Err(format!("{ctx}: ArrayPush vals must be non-empty"));
            }
        }
        InstOp::ArrayLen {
            arr,
        } => {
            flat_expect_ty(func, *arr, IrType::ArcHandle, &ctx)?;
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::I64, &ctx)?;
        }
        InstOp::ArrayLoad {
            arr,
            idx,
            extra_dsts,
            ..
        } => {
            flat_expect_ty(func, *arr, IrType::ArcHandle, &ctx)?;
            flat_expect_ty(func, *idx, IrType::I64, &ctx)?;
            let _ = flat_expect_result(func, inst, &ctx)?;
            for &v in extra_dsts {
                let _ = func.val_types[v.0 as usize];
            }
        }
        InstOp::ArrayStore {
            arr,
            idx,
            vals,
            ..
        } => {
            flat_expect_no_result(inst, "ArrayStore", &ctx)?;
            flat_expect_ty(func, *arr, IrType::ArcHandle, &ctx)?;
            flat_expect_ty(func, *idx, IrType::I64, &ctx)?;
            if vals.is_empty() {
                return Err(format!("{ctx}: ArrayStore vals must be non-empty"));
            }
        }
        InstOp::MapFind {
            map,
            key_vals,
            is_str,
        } => {
            flat_expect_ty(func, *map, IrType::ArcHandle, &ctx)?;
            let expected_len = if *is_str {
                2
            } else {
                1
            };
            if key_vals.len() != expected_len {
                return Err(format!(
                    "{ctx}: MapFind expected {expected_len} key slots, got {}",
                    key_vals.len()
                ));
            }
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::I64, &ctx)?;
        }
        InstOp::LoadStr {
            len_val,
            ..
        } => {
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::StrLo, &ctx)?;
            flat_expect_ty(func, *len_val, IrType::StrHi, &ctx)?;
        }
        InstOp::CmpEqStr {
            ..
        } => {
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::Bool, &ctx)?;
        }
        InstOp::StrRetain(_) | InstOp::StrRelease(_) => {
            flat_expect_no_result(inst, "StrRetain/StrRelease", &ctx)?;
        }
        InstOp::StrLen {
            ..
        } => {
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::I64, &ctx)?;
        }
        InstOp::StrConcat {
            hi_val,
            ..
        } => {
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::StrLo, &ctx)?;
            flat_expect_ty(func, *hi_val, IrType::StrHi, &ctx)?;
        }
        InstOp::StrSlice {
            start,
            end,
            hi_val,
            ..
        } => {
            flat_expect_ty(func, *start, IrType::I64, &ctx)?;
            flat_expect_ty(func, *end, IrType::I64, &ctx)?;
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::StrLo, &ctx)?;
            flat_expect_ty(func, *hi_val, IrType::StrHi, &ctx)?;
        }
        InstOp::ArcAlloc {
            ..
        } => {
            let (r, _) = flat_expect_result(func, inst, &ctx)?;
            flat_expect_ty(func, r, IrType::ArcHandle, &ctx)?;
        }
        InstOp::LoadField {
            obj,
            ..
        } => {
            flat_expect_ty(func, *obj, IrType::ArcHandle, &ctx)?;
            let _ = flat_expect_result(func, inst, &ctx)?;
        }
        InstOp::StoreField {
            obj,
            ..
        } => {
            flat_expect_no_result(inst, "StoreField", &ctx)?;
            flat_expect_ty(func, *obj, IrType::ArcHandle, &ctx)?;
        }
        InstOp::Call {
            extra_rets,
            ..
        } => {
            if inst.result.is_none() && !extra_rets.is_empty() {
                return Err(format!("{ctx}: Call has extra_rets without primary result"));
            }
        }
        InstOp::CallHost {
            extra_ret,
            ..
        } => {
            if inst.result.is_none() && extra_ret.is_some() {
                return Err(format!("{ctx}: CallHost has extra_ret without primary result"));
            }
        }
        InstOp::Retain(v) | InstOp::Release(v) => {
            flat_expect_no_result(inst, "Retain/Release", &ctx)?;
            flat_expect_ty(func, *v, IrType::ArcHandle, &ctx)?;
        }
        InstOp::Nop => {
            flat_expect_no_result(inst, "Nop", &ctx)?;
        }
    }
    Ok(())
}

/// Verifies structural, SSA dominance, and per-op type invariants of expanded flat [`IrFunc`].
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
    let mut def_block: Vec<Option<BlockId>> = vec![None; n_vals];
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
        def_block[v.0 as usize] = Some(BlockId(0));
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
            def_block[p.0 as usize] = Some(bb);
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
            let mut def_err = None;
            for_each_flat_def(inst, |d| {
                if def_err.is_none() {
                    if let Err(e) = check_val(d, &format!("flat bb{b_idx} inst {:?} def", iid)) {
                        def_err = Some(e);
                    } else if seen_vals[d.0 as usize] {
                        def_err = Some(format!(
                            "flat bb{b_idx} inst {:?}: duplicate ValId({})",
                            iid, d.0
                        ));
                    } else {
                        seen_vals[d.0 as usize] = true;
                        def_block[d.0 as usize] = Some(bb);
                    }
                }
            });
            if let Some(e) = def_err {
                return Err(e);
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
            verify_flat_inst(func, iid)?;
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
                let cty = func.val_types[cond.0 as usize];
                if !matches!(cty, IrType::Bool | IrType::I64) {
                    return Err(format!(
                        "flat bb{b_idx} branch cond: expected Bool/I64, found `{cty:?}`"
                    ));
                }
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

    let rpo = flat_rpo(func);
    if rpo.len() != func.blocks.len() {
        return Err(format!(
            "flat IR CFG has unreachable blocks ({} reachable of {})",
            rpo.len(),
            func.blocks.len()
        ));
    }
    for (b_idx, (block, mut exp)) in func.blocks.iter().zip(expected_preds).enumerate() {
        let mut actual = block.preds.clone();
        actual.sort_by_key(|b| b.0);
        exp.sort_by_key(|b| b.0);
        if actual != exp {
            return Err(format!("flat bb{b_idx}: preds {actual:?} != expected {exp:?}"));
        }
    }

    let dom = FlatDomTree::compute(func, &rpo);
    for (b_idx, block) in func.blocks.iter().enumerate() {
        let bb = BlockId(b_idx as u32);
        let mut defined_in_bb = vec![false; n_vals];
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
                        check_dom(u, &defined_in_bb, &format!("flat bb{b_idx} inst {:?}", iid))
                {
                    err = Some(e);
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
            for_each_flat_def(inst, |d| {
                defined_in_bb[d.0 as usize] = true;
            });
        }
        let mut err = None;
        block.term.for_each_use(|u| {
            if err.is_none()
                && let Err(e) = check_dom(u, &defined_in_bb, &format!("flat bb{b_idx} term"))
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
